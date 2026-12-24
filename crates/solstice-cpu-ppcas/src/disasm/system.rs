//! The system registers, the storage-control instructions, the barriers and cache management.
//! Mirrors [`crate::exec::system`].

use super::{fields, Decoded, Form, Operand};
use crate::word::Word;
use Operand::*;

fn gpr(r: usize) -> Operand {
    Gpr(r as u8)
}

/// `mfmsr`.
pub fn move_from_msr(w: Word) -> Decoded {
    Decoded::new(w, Form::X, "mfmsr", &[gpr(w.rt())])
}

/// `mtmsr` and `mtmsrd`.  `mtmsrd` with bit 15 (`L`) set writes only `EE` and `RI`; the
/// PowerPC AS architecture reserves that bit, and the interpreter honours it.
pub fn move_to_msr(w: Word) -> Decoded {
    if w.xo() == 178 {
        if w.l15() {
            Decoded::new(w, Form::X, "mtmsrd", &[gpr(w.rt()), Code(1)])
                .noted("L = 1 is not in the PowerPC AS architecture")
        } else {
            Decoded::new(w, Form::X, "mtmsrd", &[gpr(w.rt())])
        }
    } else {
        Decoded::new(w, Form::X, "mtmsr", &[gpr(w.rt())])
    }
}

/// `mfspr`.  SPR numbers 0, 4, 5 and 6 are illegal; any other the model does not define reads
/// as a no-op in privileged state.
pub fn move_from_spr(w: Word) -> Decoded {
    let n = w.spr();
    Decoded::new(w, Form::XFX, "mfspr", &[gpr(w.rt()), Spr(n)])
        .illegal_if(matches!(n, 0 | 4 | 5 | 6), "SPR 0, 4, 5 and 6 are illegal to read")
}

/// `mtspr`.  SPR number 0 is illegal.
pub fn move_to_spr(w: Word) -> Decoded {
    let n = w.spr();
    Decoded::new(w, Form::XFX, "mtspr", &[Spr(n), gpr(w.rt())]).illegal_if(n == 0, "SPR 0 is illegal to write")
}

/// `mftb`: time-base register 268 or 269; any other is illegal.
pub fn move_from_time_base(w: Word) -> Decoded {
    let n = w.spr();
    Decoded::new(w, Form::XFX, "mftb", &[gpr(w.rt()), Spr(n)])
        .illegal_if(n != 268 && n != 269, "invalid form: TBR other than 268 or 269")
}

/// The cache management instructions and the barriers.  `dcbi`, `dcba` and `vsync` (31/886)
/// are executed as no-ops like the rest; the PowerPC AS architecture no longer defines them.
pub fn cache_or_barrier(w: Word) -> Decoded {
    let (ra, rb) = (GprOrZero(w.ra() as u8), gpr(w.rb()));
    match w.xo() {
        54 => Decoded::new(w, Form::X, "dcbst", &[ra, rb]),
        86 => Decoded::new(w, Form::X, "dcbf", &[ra, rb]),
        246 => Decoded::new(w, Form::X, "dcbtst", &[ra, rb]),
        278 => Decoded::new(w, Form::X, "dcbt", &[ra, rb]),
        982 => Decoded::new(w, Form::X, "icbi", &[ra, rb]),
        470 => Decoded::new(w, Form::X, "dcbi", &[ra, rb]).noted("dropped from the PowerPC AS architecture"),
        758 => Decoded::new(w, Form::X, "dcba", &[ra, rb]).noted("dropped from the PowerPC AS architecture"),
        598 => Decoded::new(w, Form::X, "sync", &[Code(w.l() as u32)]),
        854 => Decoded::new(w, Form::X, "eieio", &[]),
        _ => Decoded::new(w, Form::X, "vsync", &[]).noted("dropped from the PowerPC AS architecture"),
    }
}

/// `tlbie`, `tlbiel`, `tlbsync`.
pub fn tlb_invalidate(w: Word) -> Decoded {
    match w.xo() {
        306 => Decoded::new(w, Form::X, "tlbie", &[gpr(w.rb()), Code(w.l() as u32)]),
        274 => Decoded::new(w, Form::X, "tlbiel", &[gpr(w.rb()), Code(w.l() as u32)])
            .noted("not in the PowerPC AS architecture, which reserves this opcode for implementations"),
        _ => Decoded::new(w, Form::X, "tlbsync", &[]),
    }
}

/// `slbie`, `slbia`.
pub fn slb_invalidate(w: Word) -> Decoded {
    if w.xo() == 434 {
        Decoded::new(w, Form::X, "slbie", &[gpr(w.rb())])
    } else {
        Decoded::new(w, Form::X, "slbia", &[])
    }
}

/// `slbmte`.
pub fn slb_move_to_entry(w: Word) -> Decoded {
    Decoded::new(w, Form::X, "slbmte", &[gpr(w.rt()), gpr(w.rb())])
}

/// `slbmfev`, `slbmfee`, and `slbfee.` (which the PowerPC AS architecture does not define).
pub fn slb_move_from_entry(w: Word) -> Decoded {
    match w.xo() {
        851 => Decoded::new(w, Form::X, "slbmfev", &[gpr(w.rt()), gpr(w.rb())]),
        915 => Decoded::new(w, Form::X, "slbmfee", &[gpr(w.rt()), gpr(w.rb())]),
        _ => fields(w, Form::X).unimplemented("slbfee., not in the PowerPC AS architecture"),
    }
}

/// `mtsr`, `mtsrin`, `mfsr`, `mfsrin`: the segment-register bridge to the SLB.
pub fn segment_register(w: Word) -> Decoded {
    let (rt, rb, sr) = (gpr(w.rt()), gpr(w.rb()), Code(w.sr()));
    match w.xo() {
        210 => Decoded::new(w, Form::X, "mtsr", &[sr, rt]),
        242 => Decoded::new(w, Form::X, "mtsrin", &[rt, rb]),
        595 => Decoded::new(w, Form::X, "mfsr", &[rt, sr]),
        _ => Decoded::new(w, Form::X, "mfsrin", &[rt, rb]),
    }
}

/// Every other extended opcode of primary opcode 31: not implemented.  The instructions the
/// architecture defines there are still named.
pub fn op31_unimplemented(w: Word) -> Decoded {
    let (rt, rb) = (gpr(w.rt()), gpr(w.rb()));
    let named =
        |base, ops: &[Operand]| Decoded::new(w, Form::X, base, ops).unimplemented("not implemented by this model");
    match w.xo() {
        310 => named("eciwx", &[rt, GprOrZero(w.ra() as u8), rb]),
        370 => named("tlbia", &[]),
        438 => named("ecowx", &[rt, GprOrZero(w.ra() as u8), rb]),
        82 => fields(w, Form::X).unimplemented("mtsrd, dropped from the PowerPC AS architecture"),
        114 => fields(w, Form::X).unimplemented("mtsrdin, dropped from the PowerPC AS architecture"),
        131 | 163 | 262 | 308 | 323 | 451 | 454 | 486 | 914 | 946 | 966 | 978 | 998 | 1010 => {
            fields(w, Form::X).unimplemented("reserved for implementations")
        }
        _ => fields(w, Form::X).unimplemented("not in the architecture"),
    }
}
