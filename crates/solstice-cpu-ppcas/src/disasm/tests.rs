//! The disassembler against the interpreter (parity), and against encodings built by hand from
//! the architecture's field layouts (golden).

use super::*;
use crate::cpu::Cpu;
use crate::regs::{msr, Regs};
use crate::trap::Trap;

// ------------------------------------------------------------------ parity

/// What `execute` did with the word: the same four classes.  Every trap other than
/// unimplemented, illegal and the escape -- a storage fault, an alignment interrupt, a trap
/// instruction that fired, a system call, a privileged-instruction trap, `attn` -- is execution.
fn outcome(cpu: &mut Cpu, state: &Regs, w: u32) -> Class {
    cpu.regs.clone_from(state);
    match cpu.execute(0x1000, Word(w)) {
        Ok(()) => Class::Executed,
        Err(Trap::Unimplemented { .. }) => Class::Unimplemented,
        Err(Trap::Illegal { .. }) => Class::Illegal,
        Err(Trap::Escape { .. }) => Class::Escape,
        Err(_) => Class::Executed,
    }
}

/// A small deterministic generator for the fields the dispatcher does not switch on.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 16) as u32
    }
}

/// The bits of a word of primary opcode `p` that the dispatcher switches on (below the primary
/// opcode): every value of them is enumerated.
fn key_mask(p: u32) -> u32 {
    match p {
        // the ten-bit extended opcode and Rc
        0 | 19 | 31 | 59 | 63 => 0x7FF,
        // bits 27:31: the MD / MDS extended opcodes, the select test, Rc
        30 => 0x1F,
        // the DS forms' two-bit extended opcode, and sc / scv's bits 30:31
        17 | 58 | 62 => 0x3,
        _ => 0,
    }
}

/// Every word the parity passes compare: every primary opcode, every value of its key bits, each
/// with the other bits all zero, all one, and `fill` pseudo-random fillings; plus every SPR number
/// of `mfspr`, `mtspr` and `mftb`, and the `attn` word.
fn words(fill: usize) -> Vec<u32> {
    let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
    let mut out = vec![ATTN];
    for p in 0..64u32 {
        let km = key_mask(p);
        let free = !(0xFC00_0000 | km);
        for key in 0..=km {
            let base = (p << 26) | key;
            out.push(base);
            out.push(base | free);
            for _ in 0..fill {
                out.push(base | (rng.next() & free));
            }
        }
    }
    for xo in [339u32, 467, 371] {
        for spr in 0..1024u32 {
            let field = ((spr & 0x1F) << 5 | spr >> 5) << 11;
            out.push((31 << 26) | (rng.next() & 0x03E0_0000) | field | (xo << 1));
        }
    }
    out
}

/// The state a parity pass runs in.
fn state(msr_bits: u64, xer: u64) -> Regs {
    let mut r = Regs::new();
    r.msr = msr_bits;
    r.xer = xer;
    r
}

/// One pass: every word's record against `execute` in `regs`.  `excepted` names the words whose
/// outcome in that state is allowed to differ from the record, and must be the only ones that do.
/// Returns the counts by class and the number of excepted differences.
fn pass(name: &str, regs: Regs, fill: usize, excepted: &dyn Fn(&Decoded, Class) -> bool) -> ([usize; 4], usize) {
    let mut cpu = Cpu::new(0x10000);
    let mut counts = [0usize; 4];
    let mut allowed = 0;
    let mut wrong = Vec::new();
    for w in words(fill) {
        let d = decode(Word(w), 0x1000);
        let got = outcome(&mut cpu, &regs, w);
        counts[got as usize] += 1;
        if got != d.class {
            if excepted(&d, got) {
                allowed += 1;
            } else if wrong.len() < 40 {
                wrong.push(format!(
                    "{w:08x}  execute: {:<13} record: {:<13} {}",
                    got.name(),
                    d.class.name(),
                    d.text(Style::Architected)
                ));
            } else {
                wrong.push(String::new());
            }
        }
    }
    println!(
        "parity {name}: {} words -- executed {}, unimplemented {}, illegal {}, escape {}; {} excepted differences",
        counts.iter().sum::<usize>(),
        counts[0],
        counts[1],
        counts[2],
        counts[3],
        allowed
    );
    assert!(wrong.is_empty(), "{} words decode differently from execute ({name}):\n{}", wrong.len(), wrong.join("\n"));
    (counts, allowed)
}

/// Random fillings per key: many in a release build, enough to be quick in a debug one.
fn fill() -> usize {
    if cfg!(debug_assertions) {
        24
    } else {
        1024
    }
}

/// The guest's state: privileged, tags active, floating point available, 64-bit, XER clear.  In
/// it the record and `execute` agree on every word, with no exception.
#[test]
fn parity_in_the_guest_state() {
    let (counts, allowed) = pass("guest state", state(msr::SF | msr::TAG | msr::FP, 0), fill(), &|_, _| false);
    assert_eq!(allowed, 0);
    assert!(counts.iter().all(|&n| n > 0), "every class occurs: {counts:?}");
}

/// Tags inactive.  Exception, by design: `lq`, `stq`, `cmpla`, `mcrxrt`, `dsixes` and `dtcs.`
/// are illegal in tags inactive mode and the interpreter enforces it; the record describes the
/// word, whose class in the guest's own mode is executed.  (The selects, `txer` and `settag`
/// are executed in either mode, a model decision; the doubleword multiple and string
/// instructions are executed in either mode.)
#[test]
fn parity_in_tags_inactive_mode() {
    let tags_only = |d: &Decoded, got: Class| {
        got == Class::Illegal
            && d.class == Class::Executed
            && matches!(d.base, "lq" | "stq" | "cmpla" | "mcrxrt" | "dsixes" | "dtcs.")
    };
    let (_, allowed) = pass("tags inactive", state(msr::SF | msr::FP, 0), fill() / 4, &tags_only);
    assert!(allowed > 0, "the exception is exercised");
}

/// Problem state.  Exception, by design: `mfspr` of SPR 0, 4, 5 or 6 and `mtspr` of SPR 0 are
/// privileged-instruction traps in problem state (execution) and illegal in privileged state
/// (the record).  Every other privileged instruction is a privileged-instruction trap, which is
/// execution in both.
#[test]
fn parity_in_problem_state() {
    let spr_zero = |d: &Decoded, got: Class| {
        got == Class::Executed && d.class == Class::Illegal && matches!(d.base, "mfspr" | "mtspr")
    };
    let (_, allowed) = pass("problem state", state(msr::SF | msr::TAG | msr::FP | msr::PR, 0), fill() / 4, &spr_zero);
    assert!(allowed > 0, "the exception is exercised");
}

/// A string count of 127 in the XER.  Exception, by design: `lswx` with `RA` or `RB` among the
/// registers it would load is an invalid form, and whether they are depends on the count, which
/// the word does not carry; the record calls `lswx` executed.
#[test]
fn parity_with_a_string_count() {
    let lswx = |d: &Decoded, got: Class| got == Class::Illegal && d.class == Class::Executed && d.base == "lswx";
    let (_, allowed) = pass("XER count 127", state(msr::SF | msr::TAG | msr::FP, 127), fill() / 4, &lswx);
    assert!(allowed > 0, "the exception is exercised");
}

// ------------------------------------------------------------------ golden

fn simplified(w: u32) -> String {
    text(w, 0x1000, Style::Simplified)
}

fn architected(w: u32) -> String {
    text(w, 0x1000, Style::Architected)
}

/// The fields of an instruction word, placed by their bit positions (bit 0 the most significant: a field
/// ending at bit `e` is shifted left by `31 - e`).
fn f(value: u32, last_bit: u32) -> u32 {
    value << (31 - last_bit)
}

/// D form: OPCD | RT | RA | D.
fn d_form(op: u32, rt: u32, ra: u32, d: i32) -> u32 {
    f(op, 5) | f(rt, 10) | f(ra, 15) | (d as u32 & 0xFFFF)
}

/// DS form: OPCD | RT | RA | DS | XO.
fn ds_form(op: u32, rt: u32, ra: u32, ds: i32, xo: u32) -> u32 {
    f(op, 5) | f(rt, 10) | f(ra, 15) | (ds as u32 & 0xFFFC) | xo
}

/// X form of primary opcode 31: RT | RA | RB | XO | Rc.
fn x_form(rt: u32, ra: u32, rb: u32, xo: u32, rc: u32) -> u32 {
    f(31, 5) | f(rt, 10) | f(ra, 15) | f(rb, 20) | f(xo, 30) | rc
}

/// MDS-form select: 30 | first | RA | second | XBI | // | XO (12..15) | Rc.
fn select(first: u32, ra: u32, second: u32, xbi: u32, xo: u32, rc: u32) -> u32 {
    f(30, 5) | f(first & 31, 10) | f(ra, 15) | f(second & 31, 20) | f(xbi, 24) | f(xo, 30) | rc
}

#[test]
fn golden_the_multiple_doubleword_pair_is_stmd_and_lmd() {
    // 62/3 and 58/3: Store / Load Multiple Doubleword, DS form, RS (RT) through r31
    let w = ds_form(62, 24, 1, -0x40, 3);
    assert_eq!(w, 0xFB01_FFC3);
    assert_eq!(simplified(w), "stmd      r24, -0x40(r1)");
    let w = ds_form(58, 24, 1, -0x40, 3);
    assert_eq!(w, 0xEB01_FFC3);
    assert_eq!(simplified(w), "lmd       r24, -0x40(r1)");
    assert_eq!(simplified(ds_form(62, 23, 1, -0x48, 0)), "std       r23, -0x48(r1)");
    assert_eq!(simplified(ds_form(62, 1, 1, -0x30, 1)), "stdu      r1, -0x30(r1)");
    assert_eq!(simplified(ds_form(58, 3, 0, 8, 2)), "lwa       r3, 8(0)");
}

#[test]
fn golden_quadword() {
    // lq RT,DQ(RA),PT: 56 | RT | RA | DQ (bits 16:27) | PT (bits 28:31)
    let w = f(56, 5) | f(6, 10) | f(1, 15) | 0x100 | 5;
    assert_eq!(simplified(w), "lq        r6, 0x100(r1), 5");
    assert_eq!(decode(Word(w | f(1, 10)), 0).class, Class::Illegal, "odd RT");
    // stq RS,DS(RA): 62 | RS | RA | DS | 2
    let w = ds_form(62, 4, 1, 0x100, 2);
    assert_eq!(w, 0xF881_0102);
    assert_eq!(simplified(w), "stq       r4, 0x100(r1)");
    assert_eq!(simplified(ds_form(62, 5, 1, 0x100, 2)), "stq       r5, 0x100(r1)  !! illegal: invalid form: odd RS");
}

#[test]
fn golden_selects() {
    // selii RA,IS,IB,XBI: the operand is the XER bit number XBI + 32
    let w = select(1, 3, 0, 6, 12, 0);
    assert_eq!(w, 0x7823_0318);
    assert_eq!(architected(w), "selii     r3, 1, 0, 38");
    assert_eq!(simplified(w), "seleqii   r3, 1, 0");
    // selir RA,IS,RB,XBI with a negative immediate
    let w = select(0x1F, 4, 5, 4, 13, 0);
    assert_eq!(architected(w), "selir     r4, -1, r5, 36");
    assert_eq!(simplified(w), "selltir   r4, -1, r5");
    // selri RA,RS,IB,XBI., record form
    let w = select(6, 7, 2, 2, 14, 1);
    assert_eq!(architected(w), "selri.    r7, r6, 2, 34");
    assert_eq!(simplified(w), "selcari.  r7, r6, 2");
    // selrr RA,RS,RB,XBI on the tag bit
    let w = select(24, 3, 25, 11, 15, 0);
    assert_eq!(architected(w), "selrr     r3, r24, r25, 43");
    assert_eq!(simplified(w), "seltagrr  r3, r24, r25");
    // a reserved XER bit
    let w = select(24, 3, 25, 12, 15, 0);
    assert_eq!(decode(Word(w), 0).class, Class::Illegal);
}

#[test]
fn golden_txer_settag_cmpla_mcrxrt() {
    // txer TO,UI,XBI: 31 | TO | UI (bits 11:20) | XBI (21:24) | 36 (25:30) | /
    let w = f(31, 5) | f(1, 10) | f(256, 20) | f(6, 24) | f(36, 30);
    assert_eq!(w, 0x7C28_0348);
    assert_eq!(architected(w), "txer      1, 0x100, 38");
    assert_eq!(simplified(w), "txereq    0x100");
    let w = f(31, 5) | f(0, 10) | f(5, 20) | f(11, 24) | f(36, 30);
    assert_eq!(simplified(w), "txerntag  5");
    assert_eq!(decode(Word(w | f(2, 10)), 0).class, Class::Illegal, "TO other than 0 or 1");
    // settag: 31 | /// | XO2 = 32 (bits 11:20) | 499
    let w = f(31, 5) | f(32, 20) | f(499, 30);
    assert_eq!(w, 0x7C01_03E6);
    assert_eq!(simplified(w), "settag");
    assert_eq!(decode(Word(w ^ f(33, 20)), 0).class, Class::Illegal, "XO2 other than 32");
    // cmpla BF,RA,RB: 31 | BF | / | 1 | RA | RB | 64
    let w = f(31, 5) | f(1, 8) | f(1, 10) | f(3, 15) | f(4, 20) | f(64, 30);
    assert_eq!(w, 0x7CA3_2080);
    assert_eq!(simplified(w), "cmpla     cr1, r3, r4");
    // mcrxrt BF: 31 | BF | ... | 544
    let w = f(31, 5) | f(2, 8) | f(544, 30);
    assert_eq!(w, 0x7D00_0440);
    assert_eq!(simplified(w), "mcrxrt    cr2");
}

#[test]
fn golden_decimal_assists() {
    // dsixes RA: 31 | /// | RA | /// | 61
    let w = x_form(0, 5, 0, 61, 0);
    assert_eq!(w, 0x7C05_007A);
    assert_eq!(simplified(w), "dsixes    r5");
    // dtcs. RA,RS: 31 | RS | RA | /// | 93 | 1
    let w = x_form(6, 5, 0, 93, 1);
    assert_eq!(w, 0x7CC5_00BB);
    assert_eq!(simplified(w), "dtcs.     r5, r6");
    assert_eq!(decode(Word(w & !1), 0).class, Class::Illegal, "only the record form exists");
}

#[test]
fn golden_string_doubleword() {
    assert_eq!(simplified(x_form(8, 4, 5, 629, 0)), "lsdi      r8, r4, 5");
    assert_eq!(0x7D04_2CEA, x_form(8, 4, 5, 629, 0));
    assert_eq!(simplified(x_form(8, 0, 0, 757, 0)), "stsdi     r8, 0, 0");
    assert_eq!(simplified(x_form(8, 6, 5, 565, 0)), "lsdx      r8, r6, r5");
    assert_eq!(simplified(x_form(8, 6, 5, 693, 0)), "stsdx     r8, r6, r5");
}

#[test]
fn golden_system_calls() {
    // sc LEV: 17 | ... | LEV (20:26) | 1 | /;  scv LEV: ... | 0 | 1
    assert_eq!(simplified(0x4400_0002), "sc");
    assert_eq!(architected(0x4400_0002), "sc        0");
    let w = f(17, 5) | f(6, 26) | 1;
    assert_eq!(w, 0x4400_00C1);
    assert_eq!(simplified(w), "scv       6");
    assert_eq!(simplified(f(19, 5) | f(82, 30)), "rfscv");
    assert_eq!(simplified(f(19, 5) | f(18, 30)), "rfid");
}

#[test]
fn golden_branches() {
    assert_eq!(architected(0x0095_0202), "bccbr     4, 21, 0  ; PowerPC AS reserved instruction");
    // bclr 20,0,0 and friends
    assert_eq!(simplified(0x4E80_0020), "blr");
    assert_eq!(architected(0x4E80_0020), "bclr      20, 0, 0");
    assert_eq!(simplified(0x4E80_0421), "bctrl");
    assert_eq!(simplified(0x4D82_0020), "beqlr");
    assert_eq!(simplified(0x4C9A_0420), "bnectr    cr6");
    // bc 12,2,+0x10 at 0x1000; bc 4,6,... (cr1 eq false)
    assert_eq!(simplified(0x4182_0010), "beq       0x1010");
    assert_eq!(simplified(0x4086_0010), "bne       cr1, 0x1010");
    assert_eq!(architected(0x4086_0010), "bc        4, 6, 0x1010");
    // the CTR forms and the hints: BO 16 bdnz, 25 bdnz+ (at = 11), 24 bdnz- (at = 10), 17 reserved
    assert_eq!(simplified(0x4200_0010), "bdnz      0x1010");
    assert_eq!(simplified(0x4320_0010), "bdnz+     0x1010");
    assert_eq!(simplified(0x4300_0010), "bdnz-     0x1010");
    assert_eq!(simplified(0x4220_0010), "bc        17, lt, 0x1010");
    assert_eq!(simplified(0x4002_0010), "bdnzf     eq, 0x1010");
    // BO 15 = 011at with at = 11; BO 13 has at = 01, reserved
    assert_eq!(simplified(0x41E3_0010), "bso+      0x1010");
    assert_eq!(simplified(0x41A3_0010), "bc        13, so, 0x1010");
    // BO 20 (branch always) has no simplified relative form; BO 28 is branch always too
    assert_eq!(simplified(0x4280_0010), "bc        20, lt, 0x1010");
    assert_eq!(simplified(0x4F82_0020), "bclr      28, eq, 0");
    // the I form: relative, absolute, call
    assert_eq!(simplified(0x4BFF_FFEC), "b         0xfec");
    let d = decode(Word(0x4800_0011), 0x1000);
    assert_eq!((d.target, d.is_call()), (Some(0x1010), true));
    assert_eq!(simplified(0x4800_0011), "bl        0x1010");
    assert_eq!(simplified(0x4800_0013), "bla       0x10");
    // bcctr that would decrement CTR is an invalid form
    assert_eq!(decode(Word(0x4E00_0420), 0).class, Class::Illegal);
}

#[test]
fn golden_simplified_mnemonics() {
    assert_eq!(simplified(0x6000_0000), "nop");
    assert_eq!(simplified(0x3860_FFFF), "li        r3, -1");
    assert_eq!(simplified(0x3C40_F701), "lis       r2, -0x8ff");
    assert_eq!(simplified(0x3863_FFF0), "addi      r3, r3, -0x10");
    assert_eq!(simplified(0x7C20_0B78), "mr        r0, r1");
    assert_eq!(simplified(0x7C63_18F8), "not       r3, r3");
    assert_eq!(simplified(0x7C08_02A6), "mflr      r0");
    assert_eq!(simplified(0x7C69_03A6), "mtctr     r3");
    assert_eq!(simplified(0x7C1A_03A6), "mtsrr0    r0");
    assert_eq!(simplified(0x7C70_43A6), "mtsprg    0, r3");
    assert_eq!(simplified(0x7C6D_42E6), "mftbu     r3");
    assert_eq!(simplified(0x7C7A_0AA6), "mfspr     r3, 0x3a");
    assert_eq!(simplified(0x2C23_0000), "cmpdi     r3, 0");
    assert_eq!(simplified(0x2C83_0005), "cmpwi     cr1, r3, 5");
    assert_eq!(simplified(0x7C23_2840), "cmpld     r3, r5");
    assert_eq!(simplified(0x2C63_0000), "cmpi      cr0, 1, r3, 0", "a reserved bit keeps the basic form");
    assert_eq!(simplified(0x5463_103A), "slwi      r3, r3, 2");
    assert_eq!(simplified(0x5463_F0BE), "srwi      r3, r3, 2");
    assert_eq!(simplified(0x54C7_A57E), "rlwinm    r7, r6, 0x14, 0x15, 0x1f");
    assert_eq!(simplified(0x7863_0020), "clrldi    r3, r3, 0x20");
    assert_eq!(simplified(0x79AD_F806), "sldi      r13, r13, 0x3f");
    assert_eq!(simplified(0x78A3_6502), "srdi      r3, r5, 0x14");
    assert_eq!(architected(0x78A3_6502), "rldicl    r3, r5, 0x2c, 0x14");
    assert_eq!(simplified(0x7FE0_0008), "trap");
    assert_eq!(simplified(0x7C80_0008), "tweq      r0, r0");
    assert_eq!(simplified(0x0800_C8A5), "tdi       0, r0, -0x375b");
    assert_eq!(simplified(0x7C20_04AC), "lwsync");
    assert_eq!(simplified(0x7C00_04AC), "sync");
    assert_eq!(simplified(0x4C42_1242), "crset     eq");
    assert_eq!(simplified(0x4C22_1382), "crmove    gt, eq");
    assert_eq!(architected(0x4C22_1382), "cror      1, 2, 2");
    assert_eq!(simplified(0x7C6F_0120), "mtcrf     0xf0, r3");
    assert_eq!(simplified(0x7C6F_F120), "mtcr      r3");
    assert_eq!(
        simplified(0x7C78_1026),
        "mfcr      r3, 0x81  ; one-field form with other than one field: RT is left unchanged"
    );
    assert_eq!(simplified(0x8060_0010), "lwz       r3, 0x10(0)");
    assert_eq!(simplified(0x7C80_19AD), "stdcx.    r4, 0, r3");
    assert_eq!(simplified(0xC821_0008), "lfd       f1, 8(r1)");
    assert_eq!(simplified(0xFF01_FFFF), "fnmadd.   f24, f1, f31, f31");
}

#[test]
fn golden_the_four_classes_are_loud() {
    // (a) executed, and executed though the architecture no longer defines it
    assert_eq!(simplified(0x7C00_06EC), "vsync  ; dropped from the PowerPC AS architecture");
    // (b) architected, not implemented: named, with its operands and the marker
    assert_eq!(
        simplified(x_form(0, 0, 0, 370, 0)),
        "tlbia  !! unimplemented: not implemented by this model"
    );
    // (b) not in the architecture: its form and fields
    assert_eq!(
        simplified(x_form(3, 0, 4, 1011, 1)),
        "!! unimplemented 31/1011 (X-form 3, 0, 4, 1): not in the architecture"
    );
    // (c) an invalid form of a named instruction, and an illegal opcode
    assert_eq!(simplified(d_form(33, 3, 3, 4)), "lwzu      r3, 4(r3)  !! illegal: invalid form: RA = RT");
    assert_eq!(simplified(0x0400_0300), "!! illegal 1 (0x300): primary opcodes 1, 4, 5 and 6 are illegal");
    // (d) the escape
    assert_eq!(simplified(0xF161_C996), "!! escape 0x161c996");
    assert_eq!(decode(Word(0xF161_C996), 0).class, Class::Escape);
    // attn is executed; an unknown primary-opcode-0 instruction stays diagnostic
    assert_eq!(decode(Word(ATTN), 0).class, Class::Executed);
    assert_eq!(decode(Word(0x0013_0200), 0).class, Class::Unimplemented);
    assert_eq!(decode(Word(0), 0).class, Class::Illegal);
}
