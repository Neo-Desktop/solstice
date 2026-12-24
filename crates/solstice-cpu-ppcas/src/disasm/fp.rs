//! The floating-point processor.  Mirrors [`crate::exec::fp`].

use super::{fields, Decoded, Form, Operand};
use crate::word::Word;
use Operand::*;

fn fpr(r: usize) -> Operand {
    Fpr(r as u8)
}

/// Primary opcodes 48 through 55: `lfs` `lfsu` `lfd` `lfdu` `stfs` `stfsu` `stfd` `stfdu`.
pub fn dform_float_storage(w: Word) -> Decoded {
    let opcd = w.opcd();
    let update = opcd & 1 == 1;
    let base = match opcd {
        48 => "lfs",
        49 => "lfsu",
        50 => "lfd",
        51 => "lfdu",
        52 => "stfs",
        53 => "stfsu",
        54 => "stfd",
        _ => "stfdu",
    };
    let ea = Displacement { d: w.d() as i64, ra: w.ra() as u8, or_zero: !update };
    Decoded::new(w, Form::D, base, &[fpr(w.rt()), ea]).illegal_if(update && w.ra() == 0, "invalid form: RA = 0")
}

/// The X-form floating-point loads and stores.
pub fn xform_float_storage(w: Word) -> Decoded {
    let (base, update) = match w.xo() {
        535 => ("lfsx", false),
        567 => ("lfsux", true),
        599 => ("lfdx", false),
        631 => ("lfdux", true),
        663 => ("stfsx", false),
        695 => ("stfsux", true),
        727 => ("stfdx", false),
        759 => ("stfdux", true),
        _ => ("stfiwx", false),
    };
    let ra = if update { Gpr(w.ra() as u8) } else { GprOrZero(w.ra() as u8) };
    Decoded::new(w, Form::X, base, &[fpr(w.rt()), ra, Gpr(w.rb() as u8)])
        .illegal_if(update && w.ra() == 0, "invalid form: RA = 0")
}

/// Primary opcodes 59 (single) and 63 (double).  The A form is dispatched on its five-bit
/// extended opcode first, as the interpreter does, then primary opcode 63's X forms.
pub fn float_op(w: Word, single: bool) -> Decoded {
    let (t, a, b, c) = (fpr(w.rt()), fpr(w.ra()), fpr(w.rb()), fpr(w.frc()));
    let arith = |double: &'static str, one: &'static str, ops: &[Operand]| {
        Decoded::new(w, Form::A, if single { one } else { double }, ops).rc(w.rc())
    };
    let not_architected = "not in the PowerPC AS architecture";
    match w.xo5() {
        18 => return arith("fdiv", "fdivs", &[t, a, b]),
        20 => return arith("fsub", "fsubs", &[t, a, b]),
        21 => return arith("fadd", "fadds", &[t, a, b]),
        22 => return arith("fsqrt", "fsqrts", &[t, b]),
        24 => {
            let d = arith("fre", "fres", &[t, b]);
            return if single { d } else { d.noted(not_architected) };
        }
        25 => return arith("fmul", "fmuls", &[t, a, c]),
        26 => {
            let d = arith("frsqrte", "frsqrtes", &[t, b]);
            return if single { d.noted(not_architected) } else { d };
        }
        28 => return arith("fmsub", "fmsubs", &[t, a, c, b]),
        29 => return arith("fmadd", "fmadds", &[t, a, c, b]),
        30 => return arith("fnmsub", "fnmsubs", &[t, a, c, b]),
        31 => return arith("fnmadd", "fnmadds", &[t, a, c, b]),
        // fsel: primary opcode 59 is executed as the same select, which the architecture does
        // not define there
        23 => {
            let d = arith("fsel", "fsels", &[t, a, c, b]);
            return if single { d.noted("not in the PowerPC AS architecture; executed as fsel") } else { d };
        }
        _ => {}
    }
    if single {
        return fields(w, Form::X).unimplemented("not in the architecture");
    }
    let x = |base: &'static str, ops: &[Operand]| Decoded::new(w, Form::X, base, ops).rc(w.rc());
    match w.xo() {
        0 => Decoded::new(w, Form::X, "fcmpu", &[CrField(w.bf() as u8), a, b]),
        32 => Decoded::new(w, Form::X, "fcmpo", &[CrField(w.bf() as u8), a, b]),
        40 => x("fneg", &[t, b]),
        72 => x("fmr", &[t, b]),
        136 => x("fnabs", &[t, b]),
        264 => x("fabs", &[t, b]),
        8 => x("fcpsgn", &[t, a, b]).noted(not_architected),
        12 => x("frsp", &[t, b]),
        14 => x("fctiw", &[t, b]),
        15 => x("fctiwz", &[t, b]),
        814 => x("fctid", &[t, b]),
        815 => x("fctidz", &[t, b]),
        846 => x("fcfid", &[t, b]),
        583 => x("mffs", &[t]),
        711 => Decoded::new(w, Form::XFL, "mtfsf", &[Unsigned(w.flm() as u64), b]).rc(w.rc()).noted_if(
            w.flm_all(),
            "bit 6 set: every field is written, which the PowerPC AS architecture does not define",
        ),
        134 => x("mtfsfi", &[CrField(w.bf() as u8), Unsigned(w.fpscr_imm() as u64)]),
        38 => x("mtfsb1", &[Code(w.rt() as u32)]),
        70 => x("mtfsb0", &[Code(w.rt() as u32)]),
        64 => Decoded::new(w, Form::X, "mcrfs", &[CrField(w.bf() as u8), CrField(w.bfa() as u8)]),
        615 => fields(w, Form::X).unimplemented("mffpspr, dropped from the PowerPC AS architecture"),
        743 => fields(w, Form::X).unimplemented("mtfpspr, dropped from the PowerPC AS architecture"),
        _ => fields(w, Form::X).unimplemented("not in the architecture"),
    }
}
