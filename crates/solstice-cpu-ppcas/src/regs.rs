//! The architected register file and the bit layouts the interpreter relies on.
//!
//! Bit constants are written in LSB numbering (bit 0 is the least significant bit of the
//! 64-bit register) because that is what a Rust shift needs; each carries the IBM bit
//! number (bit 0 the most significant) in its comment, which is how Books I and III name
//! them.  `IBM bit n` of a 64-bit register is `1 << (63 - n)`.

/// Machine State Register bits.
pub mod msr {
    /// IBM 0: sixty-four-bit mode.  Clear, the processor computes addresses and
    /// conditions in 32 bits.
    pub const SF: u64 = 1 << 63;
    /// IBM 1: tags active mode.  Selects the PowerPC AS extensions: tagged quadwords,
    /// the select and `txer` instructions, the extra XER fields, and SLS addressing.
    pub const TAG: u64 = 1 << 62;
    /// IBM 3: hypervisor state.  This model never enters it; the bit is kept clear.
    pub const HV: u64 = 1 << 60;
    /// IBM 38: vector available.  Retained on writes; the model has no vector unit.
    pub const VR: u64 = 1 << 25;
    /// IBM 45: power management enable.  Retained on writes, never acted on.
    pub const POW: u64 = 1 << 18;
    /// IBM 48: external interrupt enable.
    pub const EE: u64 = 1 << 15;
    /// IBM 49: problem state (1) or privileged state (0).
    pub const PR: u64 = 1 << 14;
    /// IBM 50: floating-point available.
    pub const FP: u64 = 1 << 13;
    /// IBM 51: machine check enable.
    pub const ME: u64 = 1 << 12;
    /// IBM 52: floating-point exception mode 0.
    pub const FE0: u64 = 1 << 11;
    /// IBM 53: single-step trace enable.
    pub const SE: u64 = 1 << 10;
    /// IBM 54: branch trace enable.
    pub const BE: u64 = 1 << 9;
    /// IBM 55: floating-point exception mode 1.
    pub const FE1: u64 = 1 << 8;
    /// IBM 56: user state (tags active mode only).  Distinguishes operating-system
    /// code from user code for storage protection.  In tags inactive mode the bit is
    /// reserved and reads as zero; an interrupt leaves it unaltered.
    pub const US: u64 = 1 << 7;
    /// IBM 58: instruction relocate (instruction address translation on).
    pub const IR: u64 = 1 << 5;
    /// IBM 59: data relocate (data address translation on).
    pub const DR: u64 = 1 << 4;
    /// IBM 61: performance monitor mark.
    pub const PMM: u64 = 1 << 2;
    /// IBM 62: recoverable interrupt.
    pub const RI: u64 = 1 << 1;
    /// IBM 63: little-endian mode.  Never set by the guest this model runs.
    pub const LE: u64 = 1;

    /// The bits a write to the MSR (`mtmsr`, `mtmsrd`, `rfid`, `rfscv`) retains.  Every
    /// other position is reserved in the architecture and is written as zero.  `HV` is
    /// excluded on purpose: the model runs the guest with no hypervisor state at all,
    /// so the bit can never become set.
    pub const WRITABLE: u64 =
        SF | TAG | VR | POW | EE | PR | FP | ME | FE0 | SE | BE | FE1 | US | IR | DR | PMM | RI;
}

/// Fixed-Point Exception Register bits (tags active layout).
pub mod xer {
    /// IBM 32: summary overflow.
    pub const SO: u64 = 1 << 31;
    /// IBM 33: overflow.
    pub const OV: u64 = 1 << 30;
    /// IBM 34: carry.
    pub const CA: u64 = 1 << 29;
    /// IBM 35: offset carry (tags active).  Set by the add-carrying instructions when the
    /// addition carried out of the offset part of a pointer: out of bit 16 when the high
    /// 16 bits of `RA` are zero, out of bit 40 otherwise.
    pub const OC: u64 = 1 << 28;
    /// IBM 36: the "less than" bit of the fixed-point compare condition code (FXCC).
    pub const LT: u64 = 1 << 27;
    /// IBM 37: FXCC "greater than".
    pub const GT: u64 = 1 << 26;
    /// IBM 38: FXCC "equal".
    pub const EQ: u64 = 1 << 25;
    /// IBM 39: FXCC "incomparable" (`cmpla` operands in different segments).
    pub const IC: u64 = 1 << 24;
    /// IBM 36:39: the fixed-point compare condition code every compare writes.
    pub const FXCC: u64 = LT | GT | EQ | IC;
    /// IBM 16:31: the decimal carries (tags active).  Bit n is the carry out of decimal
    /// digit n (IBM bits 4n..4n+3) of an add-carrying or subtract-from-carrying.
    pub const DC: u64 = 0x0000_FFFF_0000_0000;
    /// IBM 40: decimal summary (tags active): the OR of the sixteen decimal carries.
    pub const DS: u64 = 1 << 23;
    /// IBM 41: the pointer-type decode test `lq` computes from the loaded quadword.
    pub const PT_DECODE: u64 = 1 << 22;
    /// IBM 42: the exact pointer-type test `lq` computes from the loaded quadword.
    pub const PT_EXACT: u64 = 1 << 21;
    /// IBM 43: the tag bit.  Set by `settag`, loaded by `lq`, stored by `stq`.
    pub const TAG: u64 = 1 << 20;
    /// IBM 57:63: the byte count the indexed string instructions read.
    pub const COUNT: u64 = 0x7F;
    /// IBM 44:45: reserved positions a write to the XER drops.
    pub const RESERVED_ON_WRITE: u64 = 3 << 18;
}

/// Special-purpose register numbers the model gives meaning to.
pub mod spr {
    pub const XER: u32 = 1;
    pub const LR: u32 = 8;
    pub const CTR: u32 = 9;
    pub const DSISR: u32 = 18;
    pub const DAR: u32 = 19;
    pub const DEC: u32 = 22;
    pub const SDR1: u32 = 25;
    pub const SRR0: u32 = 26;
    pub const SRR1: u32 = 27;
    pub const ACCR: u32 = 29;
    /// CTRL uses different SPR numbers for reading and writing, but one stored value.
    pub const CTRL_READ: u32 = 136;
    pub const CTRL_WRITE: u32 = 152;
    pub const VRSAVE: u32 = 256;
    /// The time base, low half, as `mfspr` / `mftb` read it.
    pub const TBL_READ: u32 = 268;
    /// The time base, high half, as `mfspr` / `mftbu` read it.
    pub const TBU_READ: u32 = 269;
    pub const SPRG0: u32 = 272;
    pub const SPRG1: u32 = 273;
    pub const SPRG2: u32 = 274;
    pub const SPRG3: u32 = 275;
    pub const ASR: u32 = 280;
    /// The tag register `lmd` accumulates quadword tags into (see `lmd_accumulate_tagr`).
    pub const TAGR: u32 = 281;
    /// The time base, low half, as `mtspr` writes it.
    pub const TBL_WRITE: u32 = 284;
    /// The time base, high half, as `mtspr` writes it.
    pub const TBU_WRITE: u32 = 285;
    pub const PVR: u32 = 287;
    pub const HSPRG0: u32 = 304;
    pub const HSPRG1: u32 = 305;
    pub const HSRR0: u32 = 314;
    pub const HSRR1: u32 = 315;
    pub const HID0: u32 = 1008;
    pub const HID1: u32 = 1009;
    pub const HID4: u32 = 1012;
    pub const DABR: u32 = 1013;
    pub const HID5: u32 = 1014;
    pub const DABRX: u32 = 1015;
    /// The system interval timer: an implementation-specific register (the architecture
    /// reserves 1008-1023 for implementation use) that counts down in time-of-day units.
    pub const SIT: u32 = 1021;
    /// The time of day: an implementation-specific register the guest reads as its
    /// absolute clock.
    pub const TOD: u32 = 1022;
    pub const PIR: u32 = 1023;
}

/// The processor version this model reports through SPR 287.
pub const PVR: u64 = 0x0033_0000;

/// Interrupt vector offsets.  The vector base is 0; an interrupt enters at its offset's E=R
/// form ([`vector::entry`]).
pub mod vector {
    /// The E=R override's prefix, `EA[0:11] = 0x800`: in privileged state the rest of the
    /// address is the real address, whatever `MSR[IR]` says.
    pub const ER: u64 = 0x8000_0000_0000_0000;

    /// The effective address an interrupt enters at: its vector offset in the E=R form, the
    /// real-address window the hypervisor's own code runs in.
    ///
    /// DECLARED: the architecture's vector is a real address, and interrupt entry clears
    /// `MSR[IR]`, so either form reaches the same instruction; they part when the handler turns
    /// relocation back on in place.  V4R1's external vector does: both its arms set IR and DR
    /// with `mtmsrd` at a low address and go on -- the XIRR accept, then a relative `b` to its
    /// model's interrupt handler 0xb000 further into the vector page, or a relative `bl` into
    /// the nucleus -- with no address formed of their own, and no page-table or segment-table
    /// entry maps those low addresses.  The code runs only if it was entered at the E=R form;
    /// entered at the bare offset, the first fetch after the `mtmsrd` is an instruction storage
    /// interrupt, whose handler opens EE to the still-pending external, and the two nest without
    /// end.  V4R3 through V5R2's vectors never fetch with IR set at a low address, so for them
    /// the form makes no difference.
    pub const fn entry(offset: u64) -> u64 {
        ER | offset
    }

    pub const SYSTEM_RESET: u64 = 0x100;
    pub const MACHINE_CHECK: u64 = 0x200;
    pub const DSI: u64 = 0x300;
    pub const ISI: u64 = 0x400;
    pub const EXTERNAL: u64 = 0x500;
    pub const ALIGNMENT: u64 = 0x600;
    pub const PROGRAM: u64 = 0x700;
    pub const FP_UNAVAILABLE: u64 = 0x800;
    pub const DECREMENTER: u64 = 0x900;
    pub const SYSTEM_CALL: u64 = 0xC00;
    pub const TRACE: u64 = 0xD00;
    pub const PERFMON: u64 = 0xF00;
    /// The system-call-vectored entry: real `0x3000 + LEV * 0x20` in the low vector page, reached
    /// through its E=R form (scv turns relocation on and leaves privileged state).  V4R4's and
    /// V4R5's vector page holds `ba 0xffffffffff003000 + LEV * 0x20` there (so the earlier
    /// translated `0xFFFF_FFFF_FF00_3000` answered them one branch sooner); V4R3's holds the
    /// handlers themselves, and its `0xff003000` is an r11-indexed table of another use.
    pub const SCV_BASE: u64 = 0x8000_0000_0000_3000;
}

/// Status bits an interrupt ORs into the saved MSR in SRR1.
pub mod srr1 {
    /// IBM 33:36 and 42:47: the positions interrupt status is written into.
    pub const STATUS: u64 = 0x783F_0000;
    /// IBM 33: instruction storage interrupt, no page-table entry.
    pub const ISI_NOPTE: u64 = 0x4000_0000;
    /// IBM 35: instruction fetch from a no-execute or guarded page.
    pub const ISI_NOEXEC: u64 = 0x1000_0000;
    /// IBM 36: instruction storage interrupt, protection violation.
    pub const ISI_PROT: u64 = 0x0800_0000;
    /// IBM 42: instruction storage interrupt, the segment table search failed (no SLB or
    /// segment-table entry maps the address).
    pub const ISI_SEGMENT: u64 = 0x0020_0000;
    /// IBM 43: program interrupt, floating-point enabled exception.
    pub const PROGRAM_FP: u64 = 0x0010_0000;
    /// IBM 44: program interrupt, illegal instruction.
    pub const PROGRAM_ILLEGAL: u64 = 0x0008_0000;
    /// IBM 45: program interrupt, privileged instruction.
    pub const PROGRAM_PRIV: u64 = 0x0004_0000;
    /// IBM 46: program interrupt, trap.
    pub const PROGRAM_TRAP: u64 = 0x0002_0000;
}

/// Data storage interrupt status bits.
pub mod dsisr {
    /// IBM 33: no page-table entry.
    pub const NOPTE: u64 = 0x4000_0000;
    /// IBM 36: protection violation.
    pub const PROT: u64 = 0x0800_0000;
    /// IBM 38: the access was a store.
    pub const STORE: u64 = 0x0200_0000;
    /// IBM 35: the access was to direct-store space.
    pub const DIRECT_STORE: u64 = 0x1000_0000;
    /// IBM 42: the segment table search failed (no SLB or segment-table entry maps the address).
    pub const SEGMENT: u64 = 0x0020_0000;
}

/// A load-and-reserve reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reservation {
    /// The effective address `lwarx` / `ldarx` reserved.
    pub ea: u64,
    /// The value loaded when the reservation was made.
    pub value: u64,
    /// The width of the reservation in bytes (4 or 8).
    pub len: u8,
}

/// The whole architected register state.  The fields are plain so the interpreter and
/// the host read the same thing.
#[derive(Clone)]
pub struct Regs {
    /// General-purpose registers.
    pub gpr: [u64; 32],
    /// Floating-point registers, as raw IEEE doubles.
    pub fpr: [u64; 32],
    /// The address of the next instruction to execute.
    pub pc: u64,
    /// The machine state register.
    pub msr: u64,
    /// The condition register, CR0 in the top nibble.
    pub cr: u32,
    /// The link register.
    pub lr: u64,
    /// The count register.
    pub ctr: u64,
    /// The fixed-point exception register, all 64 bits.
    pub xer: u64,
    /// The floating-point status and control register.
    pub fpscr: u32,
    /// The special-purpose registers, indexed by SPR number.  Only those the model
    /// gives meaning to are read by the interpreter; the rest are plain cells.
    pub spr: Box<[u64; 1024]>,
    /// The outstanding load-and-reserve reservation, if any.
    pub reservation: Option<Reservation>,
    /// The segment lookaside buffer.  Saved by the processor after the rest of its state
    /// (`Cpu::save_state`), so the register record keeps its shape.
    pub slb: crate::slb::Slb,
}

impl Regs {
    /// Reset state: 64-bit mode, tags inactive, translation off, PVR set.
    pub fn new() -> Regs {
        let mut spr = Box::new([0u64; 1024]);
        spr[spr::PVR as usize] = PVR;
        Regs {
            gpr: [0; 32],
            fpr: [0; 32],
            pc: 0,
            msr: msr::SF,
            cr: 0,
            lr: 0,
            ctr: 0,
            xer: 0,
            fpscr: 0,
            spr,
            reservation: None,
            slb: crate::slb::Slb::default(),
        }
    }

    /// `MSR[SF]`: sixty-four-bit mode.
    #[inline(always)]
    pub fn is_64bit(&self) -> bool {
        self.msr & msr::SF != 0
    }

    /// `MSR[TA]`: tags active mode.
    #[inline(always)]
    pub fn tags_active(&self) -> bool {
        self.msr & msr::TAG != 0
    }

    /// `MSR[PR]`: problem state.
    #[inline(always)]
    pub fn problem_state(&self) -> bool {
        self.msr & msr::PR != 0
    }

    /// The mask an effective address is truncated with: all 64 bits in 64-bit mode, the
    /// low 32 in 32-bit mode.
    #[inline(always)]
    pub fn ea_mask(&self) -> u64 {
        if self.is_64bit() {
            u64::MAX
        } else {
            0xFFFF_FFFF
        }
    }

    /// CR field `n` (0 = CR0) as a four-bit value.
    #[inline(always)]
    pub fn crf(&self, n: usize) -> u32 {
        (self.cr >> (28 - 4 * n)) & 0xF
    }

    /// Set CR field `n` to the low four bits of `v`.
    #[inline(always)]
    pub fn set_crf(&mut self, n: usize, v: u32) {
        let sh = 28 - 4 * n;
        self.cr = (self.cr & !(0xF << sh)) | ((v & 0xF) << sh);
    }

    /// One CR bit by its architected number (0 = CR0.LT ... 31).
    #[inline(always)]
    pub fn cr_bit(&self, bi: u32) -> bool {
        (self.cr >> (31 - bi)) & 1 != 0
    }

    /// Set one CR bit by its architected number.
    #[inline(always)]
    pub fn set_cr_bit(&mut self, bi: u32, v: bool) {
        let m = 1u32 << (31 - bi);
        if v {
            self.cr |= m;
        } else {
            self.cr &= !m;
        }
    }

    /// `XER[CA]` as 0 or 1.
    #[inline(always)]
    pub fn ca(&self) -> u64 {
        (self.xer >> 29) & 1
    }
}

impl Default for Regs {
    fn default() -> Self {
        Regs::new()
    }
}

// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Reservation { ea, value, len });
solstice_formats::state_struct!(Regs { gpr, fpr, pc, msr, cr, lr, ctr, xer, fpscr, spr, reservation }
    skip { slb = crate::slb::Slb::default() });
