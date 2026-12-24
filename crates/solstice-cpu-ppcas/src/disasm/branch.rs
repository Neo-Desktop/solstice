//! The branch processor: branches, the condition-register logical and field instructions, the
//! system calls, and the returns from interrupt.  Mirrors [`crate::exec::branch`].

use super::{fields, Decoded, Form, Operand};
use crate::word::Word;
use Operand::*;

/// `b`, `ba`, `bl`, `bla` (I form).
pub fn branch(pc: u64, w: Word) -> Decoded {
    let target = if w.aa() { w.li() } else { pc.wrapping_add(w.li()) };
    let mut d = Decoded::new(w, Form::I, "b", &[Target(target)]);
    d.lk = w.lk();
    d.aa = w.aa();
    d.target = Some(target);
    d
}

/// `bc`, `bca`, `bcl`, `bcla` (B form).
pub fn branch_conditional(pc: u64, w: Word) -> Decoded {
    let target = if w.aa() { w.bd() } else { pc.wrapping_add(w.bd()) };
    let mut d = Decoded::new(w, Form::B, "bc", &[Code(w.bo()), CrBit(w.bi() as u8), Target(target)]);
    d.lk = w.lk();
    d.aa = w.aa();
    d.target = Some(target);
    d
}

/// `bccbr`, the PowerPC AS reserved branch-to-CTR instruction.
pub fn branch_conditional_cbr(w: Word) -> Decoded {
    Decoded::new(w, Form::XL, "bccbr", &[Code(w.bo()), CrBit(w.bi() as u8), Code(w.bh())])
        .noted("PowerPC AS reserved instruction")
}

/// Primary opcode 19: the XL form.
pub fn op19(w: Word) -> Decoded {
    let xo = w.xo();
    match xo {
        0 => Decoded::new(w, Form::XL, "mcrf", &[CrField(w.bf() as u8), CrField(w.bfa() as u8)]),
        // bclr / bcctr.  bcctr with the decrement-CTR form is invalid.
        16 | 528 => {
            let base = if xo == 16 { "bclr" } else { "bcctr" };
            let mut d = Decoded::new(w, Form::XL, base, &[Code(w.bo()), CrBit(w.bi() as u8), Code(w.bh())]);
            d.lk = w.lk();
            d.illegal_if(xo == 528 && w.bo() & 4 == 0, "invalid form: bcctr cannot decrement CTR")
        }
        18 => Decoded::new(w, Form::XL, "rfid", &[]),
        50 => Decoded::new(w, Form::XL, "rfi", &[]).illegal("rfi was dropped from the PowerPC AS architecture"),
        82 => Decoded::new(w, Form::XL, "rfscv", &[]),
        274 => Decoded::new(w, Form::XL, "hrfid", &[]).noted("not in the PowerPC AS architecture"),
        150 => Decoded::new(w, Form::XL, "isync", &[]),
        33 | 129 | 193 | 225 | 257 | 289 | 417 | 449 => {
            let base = match xo {
                33 => "crnor",
                129 => "crandc",
                193 => "crxor",
                225 => "crnand",
                257 => "crand",
                289 => "creqv",
                417 => "crorc",
                _ => "cror",
            };
            Decoded::new(w, Form::XL, base, &[CrBit(w.rt() as u8), CrBit(w.ra() as u8), CrBit(w.rb() as u8)])
        }
        51 => fields(w, Form::XL).unimplemented("reserved for implementations"),
        _ => fields(w, Form::XL).unimplemented("not in the architecture"),
    }
}

/// `sc` and `scv`.  Bit 31 selects `scv`, as the interpreter decodes it.  The architecture
/// encodes bits 30:31 as `1 /` for `sc` and `0 1` for `scv`: `00` names no instruction and `11`
/// is `sc` with its reserved bit set, and the record says how each is executed.
pub fn system_call(w: Word) -> Decoded {
    let base = if w.bits() & 1 != 0 { "scv" } else { "sc" };
    let d = Decoded::new(w, Form::SC, base, &[Code(w.lev())]);
    let d = match w.bits() & 3 {
        0b00 => d.noted("bits 30:31 = 00 name no instruction in the architecture; executed as sc"),
        0b11 => d.noted("bits 30:31 = 11: sc with its reserved bit 31 set, executed as scv"),
        _ => d,
    };
    d.illegal_if(w.bits() & 0x03FF_F01C != 0, "invalid form: reserved bits set")
}
