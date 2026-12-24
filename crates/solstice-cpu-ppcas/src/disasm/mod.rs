//! The disassembler: what [`crate::Cpu::execute`] does with a word, as a structured record and as
//! text.
//!
//! It is the interpreter's decoder read aloud.  The dispatch below is [`crate::exec`]'s, arm for
//! arm, and each family module here mirrors the one of the same name there:
//!
//! * [`branch`]     -- branches, condition-register logic, system calls and the returns
//! * [`integer`]    -- fixed-point arithmetic, logic, rotates, shifts, compares and traps
//! * [`loadstore`]  -- fixed-point loads and stores of every form
//! * [`system`]     -- the MSR and SPR moves, the time base, cache, barrier and lookaside buffers
//! * [`tags`]       -- the selects, `txer`, `settag`, `cmpla`, `mcrxrt`, the decimal assists
//! * [`fp`]         -- the floating-point subset
//!
//! An instruction added to the interpreter gets its arm here in the same place, and the parity
//! test (`tests.rs` in this module) fails until it has one: for every primary opcode and every
//! value of every extended-opcode field the interpreter switches on, the [`Class`] decoded here
//! must be the outcome `execute` reaches.
//!
//! Every word decodes to one of four classes, and none is ever a silent data word:
//!
//! * [`Class::Executed`] -- the interpreter executes it (a storage fault, a trap or a privilege
//!   check on the way is still execution): named, with its operands;
//! * [`Class::Unimplemented`] -- the interpreter returns [`crate::Trap::Unimplemented`].  An
//!   instruction the architecture defines is still named, with its operands; anything else is
//!   shown as its form and fields;
//! * [`Class::Illegal`] -- the interpreter returns [`crate::Trap::Illegal`]: a reserved opcode, or
//!   an invalid form of a named instruction (the name is kept and the reason given);
//! * [`Class::Escape`] -- primary opcode 60, which the machine interprets.
//!
//! The class is the outcome in the state the guest runs in: privileged, tags active, floating
//! point available.  Three outcomes depend on more than the word, and the record describes the
//! word: in tags inactive mode the tags-active-only instructions are illegal; `lswx` is an
//! invalid form only for some counts in the XER; and `mfspr` / `mtspr` of an undefined SPR is a
//! privileged-instruction trap in problem state.
//!
//! Mnemonics, operand order and the simplified mnemonics are the PowerPC AS architecture's.  A
//! word the interpreter executes that the architecture does not define carries a note saying so.

pub mod branch;
pub mod fp;
pub mod integer;
pub mod loadstore;
mod render;
pub mod system;
pub mod tags;

#[cfg(test)]
mod tests;

use crate::cpu::ATTN;
use crate::word::Word;

pub use render::{format_operand, Style};

/// What executing a word does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The interpreter executes it.
    Executed,
    /// The interpreter returns `Trap::Unimplemented`.
    Unimplemented,
    /// The interpreter returns `Trap::Illegal`.
    Illegal,
    /// Primary opcode 60: the machine's escape.
    Escape,
}

impl Class {
    /// A stable, machine-readable name.
    pub fn name(self) -> &'static str {
        match self {
            Class::Executed => "executed",
            Class::Unimplemented => "unimplemented",
            Class::Illegal => "illegal",
            Class::Escape => "escape",
        }
    }
}

/// The instruction format, as the architecture names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    I,
    B,
    SC,
    D,
    DS,
    DQ,
    X,
    XL,
    XFX,
    XFL,
    XS,
    XO,
    A,
    M,
    MD,
    MDS,
    TX,
    /// A word no format describes: a reserved or illegal primary opcode, or the escape.
    None,
}

impl Form {
    pub fn name(self) -> &'static str {
        match self {
            Form::I => "I",
            Form::B => "B",
            Form::SC => "SC",
            Form::D => "D",
            Form::DS => "DS",
            Form::DQ => "DQ",
            Form::X => "X",
            Form::XL => "XL",
            Form::XFX => "XFX",
            Form::XFL => "XFL",
            Form::XS => "XS",
            Form::XO => "XO",
            Form::A => "A",
            Form::M => "M",
            Form::MD => "MD",
            Form::MDS => "MDS",
            Form::TX => "TX",
            Form::None => "-",
        }
    }
}

/// One operand, in the architecture's operand order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    /// A general-purpose register.
    Gpr(u8),
    /// A general-purpose register read as `(RA|0)`: field value 0 is the value zero, not `r0`.
    GprOrZero(u8),
    /// A floating-point register.
    Fpr(u8),
    /// A condition-register field (`BF`, `BFA`).
    CrField(u8),
    /// A condition-register bit (`BT`, `BA`, `BB`, `BI`).
    CrBit(u8),
    /// A signed immediate.
    Signed(i64),
    /// An unsigned immediate, or a count (a shift, a mask bound, a byte count, a field mask).
    Unsigned(u64),
    /// A field whose value is a code, written in decimal: `BO`, `TO`, `BH`, `L`, `PT`, `LEV`,
    /// `SR`, an FPSCR bit number.
    Code(u32),
    /// `D(RA)`: a displacement from a base register; with `or_zero`, field value 0 is the value
    /// zero.
    Displacement { d: i64, ra: u8, or_zero: bool },
    /// A branch target, as an absolute effective address.
    Target(u64),
    /// A special-purpose (or time-base) register number, halves already swapped.
    Spr(u32),
    /// An XER bit number, 32 through 47: the `XBI` field plus 32, as the assembler writes it.
    XerBit(u8),
}

/// A decoded word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decoded {
    /// The word.
    pub word: u32,
    /// What executing it does.
    pub class: Class,
    /// The instruction format.
    pub form: Form,
    /// The architected mnemonic without its `o`, `.`, `l` or `a` suffix; empty for a word no
    /// instruction describes (its fields are then the operands).
    pub base: &'static str,
    /// `OE = 1`: the `o` suffix.
    pub oe: bool,
    /// `Rc = 1`: the `.` suffix.
    pub rc: bool,
    /// `LK = 1`: the `l` suffix; for a branch, a call.
    pub lk: bool,
    /// `AA = 1`: the `a` suffix.
    pub aa: bool,
    ops: [Operand; 5],
    count: u8,
    /// A branch's target: the effective address it goes to, when the word alone says.
    pub target: Option<u64>,
    /// Why a word is not executed; for an executed word, what the architecture says of it when
    /// that is not simply "defined" (an instruction it does not define, or no longer does).
    pub note: Option<&'static str>,
}

impl Decoded {
    fn new(w: Word, form: Form, base: &'static str, ops: &[Operand]) -> Decoded {
        let mut d = Decoded {
            word: w.bits(),
            class: Class::Executed,
            form,
            base,
            oe: false,
            rc: false,
            lk: false,
            aa: false,
            ops: [Operand::Unsigned(0); 5],
            count: ops.len() as u8,
            target: None,
            note: None,
        };
        d.ops[..ops.len()].copy_from_slice(ops);
        d
    }

    /// The operands, in the architecture's order.
    pub fn operands(&self) -> &[Operand] {
        &self.ops[..self.count as usize]
    }

    /// The architected mnemonic with its suffixes (`addo.`, `bcla`, `bclrl`).
    pub fn mnemonic(&self) -> String {
        let mut m = String::from(self.base);
        if self.oe {
            m.push('o');
        }
        if self.rc {
            m.push('.');
        }
        if self.lk {
            m.push('l');
        }
        if self.aa {
            m.push('a');
        }
        m
    }

    /// A branch that sets the link register: a call.
    pub fn is_call(&self) -> bool {
        self.lk && matches!(self.form, Form::I | Form::B | Form::XL)
    }

    /// The primary opcode and, where the format has one, the extended opcode.
    pub fn key(&self) -> (u32, Option<u32>) {
        let w = Word(self.word);
        let xo = match self.form {
            Form::X | Form::XL | Form::XFX | Form::XFL | Form::XO | Form::XS => Some(w.xo()),
            Form::TX => Some(w.xo6()),
            Form::A => Some(w.xo5()),
            Form::DS => Some(w.ds_xo()),
            Form::MD => Some(w.md_xo()),
            Form::MDS => Some(w.mds_xo()),
            Form::SC => Some(w.bits() & 3),
            _ => None,
        };
        (w.opcd(), xo)
    }

    /// The text of the word: `Style::Simplified` uses the architecture's simplified mnemonics
    /// where one names exactly this word, `Style::Architected` the basic mnemonic and every
    /// operand.
    pub fn text(&self, style: Style) -> String {
        render::text(self, style)
    }

    /// The mnemonic and operands of the chosen style.
    pub fn styled(&self, style: Style) -> (String, Vec<Operand>) {
        render::styled(self, style)
    }

    // ------------------------------------------------------------ builders

    fn rc(mut self, rc: bool) -> Decoded {
        self.rc = rc;
        self
    }

    fn oe(mut self, oe: bool) -> Decoded {
        self.oe = oe;
        self
    }

    fn noted(mut self, note: &'static str) -> Decoded {
        self.note = Some(note);
        self
    }

    fn illegal(mut self, why: &'static str) -> Decoded {
        self.class = Class::Illegal;
        self.note = Some(why);
        self
    }

    fn unimplemented(mut self, why: &'static str) -> Decoded {
        self.class = Class::Unimplemented;
        self.note = Some(why);
        self
    }

    fn noted_if(self, cond: bool, note: &'static str) -> Decoded {
        if cond {
            self.noted(note)
        } else {
            self
        }
    }

    /// Mark the word illegal when `cond` holds.
    fn illegal_if(self, cond: bool, why: &'static str) -> Decoded {
        if cond {
            self.illegal(why)
        } else {
            self
        }
    }
}

/// An unnamed word of form `form`: its fields are the operands.
pub(crate) fn fields(w: Word, form: Form) -> Decoded {
    use Operand::Unsigned as U;
    let b = w.bits();
    let fields = |ops: &[Operand]| Decoded::new(w, form, "", ops);
    match form {
        Form::X | Form::XO | Form::XL | Form::XFX | Form::XFL | Form::XS => {
            fields(&[U(w.rt() as u64), U(w.ra() as u64), U(w.rb() as u64), U((b & 1) as u64)])
        }
        Form::A => fields(&[U(w.rt() as u64), U(w.ra() as u64), U(w.rb() as u64), U(w.frc() as u64), U((b & 1) as u64)]),
        Form::D | Form::DS | Form::DQ => fields(&[U(w.rt() as u64), U(w.ra() as u64), U(w.ui())]),
        _ => fields(&[U((b & 0x03FF_FFFF) as u64)]),
    }
}

/// A word the interpreter does not implement, named when the architecture defines it.
pub(crate) fn unimplemented(w: Word, form: Form, why: &'static str) -> Decoded {
    fields(w, form).unimplemented(why)
}

/// A word the interpreter refuses as illegal, with no instruction to name.
pub(crate) fn illegal(w: Word, form: Form, why: &'static str) -> Decoded {
    fields(w, form).illegal(why)
}

/// Decode the word `w` at effective address `pc` (relative branch targets are computed from it,
/// in 64-bit arithmetic).
pub fn decode(w: Word, pc: u64) -> Decoded {
    match w.opcd() {
        0 => {
            if w.bits() == 0 {
                illegal(w, Form::None, "the all-zero instruction is illegal")
            } else if w.bits() == ATTN {
                // primary opcode 0, extended opcode 256: the service processor attention, which
                // the architecture reserves and this machine stops on
                Decoded::new(w, Form::X, "attn", &[]).noted("reserved instruction: service processor attention")
            } else if w.xo() == 257 && w.bits() & 1 == 0 {
                branch::branch_conditional_cbr(w)
            } else {
                unimplemented(w, Form::None, "primary opcode 0 instruction is not implemented")
            }
        }
        2 | 3 => integer::trap_immediate(w),
        7..=15 | 20..=29 => integer::dform_integer(w),
        16 => branch::branch_conditional(pc, w),
        17 => branch::system_call(w),
        18 => branch::branch(pc, w),
        19 => branch::op19(w),
        30 => {
            if w.bits() & 0x18 == 0x18 {
                tags::select(w)
            } else {
                integer::rotate_doubleword(w)
            }
        }
        31 => op31(w),
        32..=47 => loadstore::dform_fixed_storage(w),
        48..=55 => fp::dform_float_storage(w),
        56 => loadstore::load_quadword(w),
        57 => unimplemented(w, Form::DS, "primary opcode 57 is not a PowerPC AS instruction"),
        58 => loadstore::ds58(w),
        59 => fp::float_op(w, true),
        60 => {
            let mut d = Decoded::new(w, Form::None, "", &[Operand::Unsigned((w.bits() & 0x03FF_FFFF) as u64)]);
            d.class = Class::Escape;
            d.note = Some("primary opcode 60: the machine's escape");
            d
        }
        61 => unimplemented(w, Form::DS, "primary opcode 61 is not a PowerPC AS instruction"),
        62 => loadstore::ds62(w),
        63 => fp::float_op(w, false),
        _ => illegal(w, Form::None, "primary opcodes 1, 4, 5 and 6 are illegal"),
    }
}

/// Primary opcode 31: the X, XO, XFX and XFL forms, dispatched on the extended opcode.
fn op31(w: Word) -> Decoded {
    let xo = w.xo();
    // the TX form (`txer`), tested first as the interpreter does
    if w.xo6() == 36 {
        return tags::trap_on_xer(w);
    }
    match xo {
        // compares and traps
        0 | 32 => integer::compare(w),
        4 | 68 => integer::trap_register(w),
        64 => tags::compare_logical_addresses(w),
        // tags active arithmetic assists
        61 => tags::decimal_sixes(w),
        93 => tags::decimal_test_and_clear_sign(w),
        499 => tags::set_tag(w),
        // arithmetic
        8 | 520 | 40 | 552 | 136 | 648 | 138 | 650 | 200 | 712 | 202 | 714 | 232 | 744 | 234 | 746 | 266 | 778 | 10
        | 522 => integer::add_subtract(w),
        104 | 616 => integer::negate(w),
        235 | 747 | 75 | 11 | 233 | 745 | 73 | 9 => integer::multiply(w),
        491 | 1003 | 459 | 971 | 489 | 1001 | 457 | 969 => integer::divide(w),
        // logic
        28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 => integer::logical(w),
        954 | 922 | 986 => integer::extend_sign(w),
        26 | 58 => integer::count_leading_zeros(w),
        122 | 378 | 506 => integer::population_count(w),
        508 => integer::compare_bytes(w),
        // shifts
        24 | 536 | 27 | 539 | 792 | 824 | 794 | 826 | 827 => integer::shift(w),
        // condition register, MSR and SPR moves
        19 => integer::move_from_cr(w),
        144 => integer::move_to_cr_fields(w),
        512 => integer::move_to_cr_from_xer(w),
        544 => tags::move_to_cr_from_xer_tgcc(w),
        83 => system::move_from_msr(w),
        146 | 178 => system::move_to_msr(w),
        339 => system::move_from_spr(w),
        467 => system::move_to_spr(w),
        371 => system::move_from_time_base(w),
        // storage access
        23 | 55 | 87 | 119 | 279 | 311 | 343 | 375 | 21 | 53 | 341 | 373 => loadstore::xform_load(w),
        151 | 183 | 215 | 247 | 407 | 439 | 149 | 181 => loadstore::xform_store(w),
        790 | 534 | 532 => loadstore::load_byte_reversed(w),
        918 | 662 | 660 => loadstore::store_byte_reversed(w),
        20 | 84 => loadstore::load_and_reserve(w),
        150 | 214 => loadstore::store_conditional(w),
        597 | 533 | 725 | 661 => loadstore::string_word(w),
        629 | 565 | 757 | 693 => loadstore::string_doubleword(w),
        1014 => loadstore::data_cache_block_zero(w),
        535 | 567 | 599 | 631 | 663 | 695 | 727 | 759 | 983 => fp::xform_float_storage(w),
        // cache management, barriers and lookaside buffers
        54 | 86 | 246 | 278 | 982 | 470 | 758 | 598 | 854 | 886 => system::cache_or_barrier(w),
        306 | 274 | 566 => system::tlb_invalidate(w),
        434 | 498 => system::slb_invalidate(w),
        402 => system::slb_move_to_entry(w),
        851 | 915 | 979 => system::slb_move_from_entry(w),
        210 | 242 | 595 | 659 => system::segment_register(w),
        _ => system::op31_unimplemented(w),
    }
}

/// The text of `word` at effective address `pc`.
pub fn text(word: u32, pc: u64, style: Style) -> String {
    decode(Word(word), pc).text(style)
}
