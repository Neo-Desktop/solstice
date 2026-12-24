//! The interpreter: one instruction per call of [`Cpu::execute`].
//!
//! Instructions are decoded by primary opcode here and executed by the family modules:
//!
//! * [`branch`]     -- branches, condition-register logic, system calls and the returns
//! * [`integer`]    -- fixed-point arithmetic, logic, rotates, shifts, compares and traps
//! * [`loadstore`]  -- fixed-point loads and stores of every form, including the string,
//!   multiple, quadword and reservation instructions
//! * [`system`]     -- the MSR and SPR moves, the time base, the condition-register
//!   moves, and the cache, barrier and lookaside-buffer instructions
//! * [`tags`]       -- what tags active mode adds: the selects, `txer`, `settag`,
//!   `cmpla`, `mcrxrt`, the decimal assists and the XER fields they use
//! * [`fp`]         -- the floating-point subset
//!
//! Every instruction is written against the PowerPC AS books.  Where a book leaves a
//! result undefined or implementation-dependent, the doc comment of the instruction says
//! what this model does; the crate documentation collects those choices.
//!
//! An instruction the model does not implement returns [`Trap::Unimplemented`] naming the
//! word.  Nothing is treated as a no-op unless the architecture says it is one.
//!
//! [`crate::disasm`] mirrors this dispatch arm for arm; its parity test fails until an
//! instruction added here has its arm there too.

pub mod branch;
pub mod fp;
pub mod integer;
pub mod loadstore;
pub mod system;
pub mod tags;

use crate::cpu::{Cpu, ATTN};
use crate::regs::xer;
use crate::trap::Trap;
use crate::word::Word;

impl Cpu {
    /// Execute the instruction `w` at `pc`.  `regs.pc` already names the next
    /// sequential instruction; a branch overwrites it.
    pub(crate) fn execute(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        match w.opcd() {
            0 => {
                if w.bits() == 0 {
                    // PowerPC AS Book I, section 1.8.2 (page 13): the all-zero instruction.
                    Err(Trap::Illegal { pc, word: 0 })
                } else if w.bits() == ATTN {
                    Err(Trap::Attn { pc })
                } else if w.xo() == 257 && w.bits() & 1 == 0 {
                    self.branch_conditional_cbr(pc, w)
                } else {
                    Err(Trap::Unimplemented {
                        pc,
                        word: w.bits(),
                        what: "primary opcode 0 instruction",
                    })
                }
            }
            2 | 3 => self.trap_immediate(pc, w),
            7..=15 | 20..=29 => self.dform_integer(pc, w),
            16 => self.branch_conditional(pc, w),
            17 => self.system_call(pc, w),
            18 => self.branch(pc, w),
            19 => self.op19(pc, w),
            30 => {
                if w.bits() & 0x18 == 0x18 {
                    self.select(pc, w)
                } else {
                    self.rotate_doubleword(pc, w)
                }
            }
            31 => self.op31(pc, w),
            32..=47 => self.dform_fixed_storage(pc, w),
            48..=55 => self.dform_float_storage(pc, w),
            56 => self.load_quadword(pc, w),
            57 => Err(Trap::Unimplemented { pc, word: w.bits(), what: "primary opcode 57" }),
            58 => self.ds58(pc, w),
            59 => self.float_op(pc, w, true),
            60 => Err(Trap::Escape { pc, word: w.bits() }),
            61 => Err(Trap::Unimplemented { pc, word: w.bits(), what: "primary opcode 61" }),
            62 => self.ds62(pc, w),
            63 => self.float_op(pc, w, false),
            _ => Err(Trap::Illegal { pc, word: w.bits() }),
        }
    }

    /// Primary opcode 31: the X, XO, XFX and XFL forms, dispatched on the extended opcode.
    fn op31(&mut self, pc: u64, w: Word) -> Result<(), Trap> {
        let xo = w.xo();
        // The TX form (`txer`) has a six-bit extended opcode, 36, in bits 25:30, with the
        // XER bit index above it; no ten-bit extended opcode of the architecture has those
        // low six bits, so the test is exact.
        if w.xo6() == 36 {
            return self.trap_on_xer(pc, w);
        }
        match xo {
            // compares and traps
            0 | 32 => self.compare(w),
            4 | 68 => self.trap_register(pc, w),
            64 => self.compare_logical_addresses(pc, w),
            // tags active arithmetic assists
            61 => self.decimal_sixes(pc, w),
            93 => self.decimal_test_and_clear_sign(pc, w),
            499 => self.set_tag(pc, w),
            // arithmetic
            8 | 520 | 40 | 552 | 136 | 648 | 138 | 650 | 200 | 712 | 202 | 714 | 232 | 744 | 234 | 746 | 266 | 778
            | 10 | 522 => self.add_subtract(w),
            104 | 616 => self.negate(w),
            235 | 747 | 75 | 11 | 233 | 745 | 73 | 9 => self.multiply(w),
            491 | 1003 | 459 | 971 | 489 | 1001 | 457 | 969 => self.divide(w),
            // logic
            28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 => self.logical(w),
            954 | 922 | 986 => self.extend_sign(w),
            26 | 58 => self.count_leading_zeros(w),
            122 | 378 | 506 => self.population_count(w),
            508 => self.compare_bytes(w),
            // shifts
            24 | 536 | 27 | 539 | 792 | 824 | 794 | 826 | 827 => self.shift(w),
            // condition register, MSR and SPR moves
            19 => self.move_from_cr(w),
            144 => self.move_to_cr_fields(w),
            512 => self.move_to_cr_from_xer(w),
            544 => self.move_to_cr_from_xer_tgcc(pc, w),
            83 => self.move_from_msr(pc, w),
            146 | 178 => self.move_to_msr(pc, w),
            339 => self.move_from_spr(pc, w),
            467 => self.move_to_spr(pc, w),
            371 => self.move_from_time_base(pc, w),
            // storage access
            23 | 55 | 87 | 119 | 279 | 311 | 343 | 375 | 21 | 53 | 341 | 373 => self.xform_load(pc, w),
            151 | 183 | 215 | 247 | 407 | 439 | 149 | 181 => self.xform_store(pc, w),
            790 | 534 | 532 => self.load_byte_reversed(pc, w),
            918 | 662 | 660 => self.store_byte_reversed(pc, w),
            20 | 84 => self.load_and_reserve(pc, w),
            150 | 214 => self.store_conditional(pc, w),
            597 | 533 | 725 | 661 => self.string_word(pc, w),
            629 | 565 | 757 | 693 => self.string_doubleword(pc, w),
            1014 => self.data_cache_block_zero(pc, w),
            535 | 567 | 599 | 631 | 663 | 695 | 727 | 759 | 983 => self.xform_float_storage(pc, w),
            // cache management, barriers and lookaside buffers
            54 | 86 | 246 | 278 | 982 | 470 | 758 | 598 | 854 | 886 => self.cache_or_barrier(w),
            306 | 274 | 566 => self.tlb_invalidate(w),
            434 | 498 => self.slb_invalidate(pc, w),
            402 => self.slb_move_to_entry(pc, w),
            851 | 915 => self.slb_move_from_entry(pc, w),
            979 => Err(Trap::Unimplemented { pc, word: w.bits(), what: "slbfee., not in the PowerPC AS architecture" }),
            210 | 242 => self.move_to_segment_register(pc, w),
            595 | 659 => self.move_from_segment_register(pc, w),
            _ => Err(Trap::Unimplemented { pc, word: w.bits(), what: "primary opcode 31 extended opcode" }),
        }
    }

    // ------------------------------------------------------------ shared helpers

    /// Whether arithmetic is in 32-bit mode.
    #[inline(always)]
    pub(crate) fn narrow(&self) -> bool {
        !self.regs.is_64bit()
    }

    /// `(RA)`, or zero when the field is 0 (the architecture's `(RA|0)`).
    #[inline(always)]
    pub(crate) fn ra_or_zero(&self, w: Word) -> u64 {
        let a = w.ra();
        if a == 0 {
            0
        } else {
            self.regs.gpr[a]
        }
    }

    /// The effective address of an X-form storage access: `(RA|0) + (RB)`, truncated to
    /// the mode's width.
    #[inline(always)]
    pub(crate) fn ea_indexed(&self, w: Word) -> u64 {
        self.ra_or_zero(w).wrapping_add(self.regs.gpr[w.rb()]) & self.regs.ea_mask()
    }

    /// The effective address of a D-form storage access: `(RA|0) + EXTS(D)`.
    #[inline(always)]
    pub(crate) fn ea_displaced(&self, w: Word, d: u64) -> u64 {
        self.ra_or_zero(w).wrapping_add(d) & self.regs.ea_mask()
    }

    /// `a + b + cin` and the carry out of the mode's width.
    #[inline(always)]
    pub(crate) fn add_carrying(&self, a: u64, b: u64, cin: u64) -> (u64, bool) {
        let res = a.wrapping_add(b).wrapping_add(cin);
        let ca = if self.narrow() {
            ((a & 0xFFFF_FFFF) + (b & 0xFFFF_FFFF) + cin) >> 32 != 0
        } else {
            let (s, c1) = a.overflowing_add(b);
            let (_, c2) = s.overflowing_add(cin);
            c1 | c2
        };
        (res, ca)
    }

    /// `b - a` and the carry the subtract-from instructions define: `CA = (b >=u a)`,
    /// in the mode's width.
    #[inline(always)]
    pub(crate) fn subtract_carrying(&self, b: u64, a: u64) -> (u64, bool) {
        let res = b.wrapping_sub(a);
        let ca = if self.narrow() { (b as u32) >= (a as u32) } else { b >= a };
        (res, ca)
    }

    /// Signed overflow of `res = a + b`: the carry into the sign bit differs from the
    /// carry out of it (the OV description), tested as "the result's sign
    /// differs from both operands' shared sign".
    #[inline(always)]
    pub(crate) fn overflow_add(&self, res: u64, a: u64, b: u64) -> bool {
        let v = (res ^ b) & !(a ^ b);
        if self.narrow() {
            (v >> 31) & 1 != 0
        } else {
            (v >> 63) != 0
        }
    }

    /// Signed overflow of `res = b - a`.
    #[inline(always)]
    pub(crate) fn overflow_sub(&self, res: u64, a: u64, b: u64) -> bool {
        let v = (res ^ b) & (a ^ b);
        if self.narrow() {
            (v >> 31) & 1 != 0
        } else {
            (v >> 63) != 0
        }
    }

    /// Set `XER[OV]`, and `XER[SO]` with it when set.
    #[inline(always)]
    pub(crate) fn set_ov(&mut self, ov: bool) {
        if ov {
            self.regs.xer |= xer::OV | xer::SO;
        } else {
            self.regs.xer &= !xer::OV;
        }
    }

    /// Set or clear `XER[CA]`.
    #[inline(always)]
    pub(crate) fn set_ca(&mut self, ca: bool) {
        if ca {
            self.regs.xer |= xer::CA;
        } else {
            self.regs.xer &= !xer::CA;
        }
    }

    /// Write a compare outcome: CR field `bf` receives `LT || GT || EQ || SO`, and the
    /// fixed-point compare condition code in the XER receives `LT || GT || EQ` with `IC`
    /// clear (tags active).
    #[inline(always)]
    pub(crate) fn compare_result(&mut self, bf: usize, lt: bool, gt: bool, eq: bool) {
        let c = (lt as u32) << 3 | (gt as u32) << 2 | (eq as u32) << 1;
        let so = ((self.regs.xer & xer::SO) != 0) as u32;
        self.regs.set_crf(bf, c | so);
        self.regs.xer = (self.regs.xer & !xer::FXCC) | ((c as u64) << 24);
    }

    #[inline(always)]
    pub(crate) fn compare_signed(&mut self, bf: usize, a: i64, b: i64) {
        self.compare_result(bf, a < b, a > b, a == b);
    }

    #[inline(always)]
    pub(crate) fn compare_unsigned(&mut self, bf: usize, a: u64, b: u64) {
        self.compare_result(bf, a < b, a > b, a == b);
    }

    /// The record form: CR0 from `v` compared with zero, in the mode's width.
    #[inline(always)]
    pub(crate) fn record(&mut self, v: u64) {
        let s = if self.narrow() { v as u32 as i32 as i64 } else { v as i64 };
        self.compare_signed(0, s, 0);
    }

    /// Copy CR0's `LT || GT || EQ` into the fixed-point compare condition code, as the
    /// store-conditional instructions do in tags active mode.
    #[inline(always)]
    pub(crate) fn fxcc_from_cr0(&mut self) {
        let c = (self.regs.crf(0) & 0xE) as u64;
        self.regs.xer = (self.regs.xer & !xer::FXCC) | (c << 24);
    }
}
