//! The instruction set on fragments of hand-assembled code, run on the processor with nothing
//! around them: no task, no bus, a 1 MB V=R store.  Expected values are the worked examples of
//! SC21-9037-03 where it has one.  The last test is the census: what the processor does with
//! every first byte and every extender of the extended opcodes.

use crate::decode::types::Reg;
use crate::decode::types::ByteReg;
use super::bus::{Access, NoBus};
use crate::decode::types::Cc;
use super::{Fault, SysImpi, VR};
use crate::decode::{decode, ilen, opdef, Status};

const CODE: u16 = 0x1000;
const DATA: u64 = 0x2000;
/// The real address under a V=R virtual address (the low 32 bits; `VR` is bit 47).
const REAL: u64 = 0xFFFF_FFFF;

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len())
        .step_by(2)
        .map(|k| u8::from_str_radix(&s[k..k + 2], 16).unwrap())
        .collect()
}

/// A processor over a 1 MB V=R store: the segment-group header at real 0 (extender 0x1234 at
/// +4, space-locator offset 0 at +0x1D), `code` at +0x1000, data at +0x2000 (B2), B0 = the
/// segment, IAR at the code.  `stop` is the offset past the code.
struct Frag {
    c: SysImpi<NoBus>,
    stop: u16,
}

fn machine(code: &str) -> Frag {
    let mut m = vec![0u8; 1 << 20];
    m[4..6].copy_from_slice(&[0x12, 0x34]);
    let c = hex(code);
    m[CODE as usize..CODE as usize + c.len()].copy_from_slice(&c);
    let mut c = SysImpi::from_image(m, crate::system::test_hlic(0x80000, 0x100, 0x90000), NoBus);
    c.cpu.b[0] = VR;
    c.cpu.b[2] = VR | DATA;
    c.cpu.iar = CODE;
    Frag { c, stop: CODE + hex(code).len() as u16 }
}

impl Frag {
    fn put(&mut self, at: u64, bytes: &[u8]) {
        let at = at as usize;
        self.c.cpu.mem.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn bytes(&self, at: u64, n: usize) -> Vec<u8> {
        self.c.cpu.mem.bytes[at as usize..at as usize + n].to_vec()
    }

    /// Run from the IAR to `stop` (at most 1,000 instructions), as the processor's own step
    /// does: the IAR past the instruction before it executes, back at it when an exception
    /// nullifies.  A program exception ends the run with its `Access`; anything else is a
    /// test failure.
    fn run(&mut self) -> Result<(), Access> {
        for _ in 0..1000 {
            if self.c.cpu.iar == self.stop {
                return Ok(());
            }
            let r = (self.c.pc() & REAL) as usize;
            let op = self.c.cpu.mem.bytes[r];
            let n = ilen(op);
            let mut raw = [0u8; 6];
            raw[..n].copy_from_slice(&self.c.cpu.mem.bytes[r..r + n]);
            self.c.cpu.iar = self.c.cpu.iar.wrapping_add(n as u16);
            self.c.cpu.ilc = n as u8;
            match self.c.execute(op, &raw[..n]) {
                Ok(()) => {}
                Err(Fault::Prog(x)) => {
                    if x.nullify {
                        self.c.cpu.iar = self.c.cpu.iar.wrapping_sub(n as u16);
                    }
                    return Err(x);
                }
                Err(Fault::NotImpl(what)) => panic!("not implemented: {what}"),
                Err(Fault::Nullify) => panic!("a receive waited"),
                Err(Fault::Suspend) => panic!("a task waited for the bus"),
                Err(Fault::Halt(h)) => panic!("halted: {h}"),
            }
        }
        panic!("1,000 instructions and no stop")
    }

    fn exception(&mut self) -> Access {
        match self.run() {
            Err(x) => x,
            Ok(()) => panic!("no exception (IAR {:04X})", self.c.cpu.iar),
        }
    }
}

#[test]
fn mvc_propagates_left_to_right_and_clc_sets_cc() {
    // MVBI 000(B2),5C; MVC 001(B2),000(B2),L06 (propagate); CLC 000(B2),010(B2),L06
    let mut f = machine("9b5c2000 cb0620012000 c50620002010");
    f.put(DATA + 0x10, &hex("5c5c5c5c5c5c5d"));
    f.run().unwrap();
    assert_eq!(f.bytes(DATA, 7), hex("5c5c5c5c5c5c5c"));
    assert_eq!(f.c.cpu.cc.bits(), 1, "first operand low");
}

#[test]
fn dwr_divides_signed_words_and_raises_22_on_overflow_or_zero() {
    // DWR W1,W2 (17): -17,140,096 / 1,000 = -17,140 (the quotient alone, no remainder)
    let mut f = machine("1712");
    f.c.set_w(Reg::new(1), 0xFEFA_7680);
    f.c.set_w(Reg::new(2), 0x3E8);
    f.run().unwrap();
    assert_eq!(f.c.w(Reg::new(1)), 0xFFFF_BD0C);
    // the most negative word / -1 exceeds the word: binary divide, suppressed (W1 unchanged)
    let mut f = machine("1712");
    f.c.set_w(Reg::new(1), 0x8000_0000);
    f.c.set_w(Reg::new(2), 0xFFFF_FFFF);
    assert_eq!(f.exception().code, 0x22);
    assert_eq!(f.c.w(Reg::new(1)), 0x8000_0000);
    // by zero (W2 is the low word of B2, which the harness points at the data)
    let mut f = machine("1712");
    f.c.set_w(Reg::new(1), 0x28);
    f.c.set_w(Reg::new(2), 0);
    assert_eq!(f.exception().code, 0x22);
    assert_eq!(f.c.w(Reg::new(1)), 0x28);
}

#[test]
fn divide_word_91_7_is_signed_and_raises_22_on_overflow_or_zero() {
    // 91.7 W1,000(B2): -8192 / 512 = -16, the word's sign kept
    let mut f = machine("91172000");
    f.c.set_w(Reg::new(1), 0xFFFF_E000);
    f.put(DATA, &hex("00000200"));
    f.run().unwrap();
    assert_eq!(f.c.w(Reg::new(1)), 0xFFFF_FFF0);
    // -1 / 365 is 0, where an unsigned quotient would be 00B38CF9
    let mut f = machine("91172000");
    f.c.set_w(Reg::new(1), 0xFFFF_FFFF);
    f.put(DATA, &hex("0000016d"));
    f.run().unwrap();
    assert_eq!(f.c.w(Reg::new(1)), 0);
    // the most negative word / -1: binary divide, suppressed (W1 unchanged)
    let mut f = machine("91172000");
    f.c.set_w(Reg::new(1), 0x8000_0000);
    f.put(DATA, &hex("ffffffff"));
    assert_eq!(f.exception().code, 0x22);
    assert_eq!(f.c.w(Reg::new(1)), 0x8000_0000);
    // by zero
    let mut f = machine("91172000");
    f.c.set_w(Reg::new(1), 7);
    assert_eq!(f.exception().code, 0x22);
    assert_eq!(f.c.w(Reg::new(1)), 7);
}

#[test]
fn divide_word_register_79_7_divides_logically_and_raises_22_on_zero() {
    // 79.7 W1,W2 (W2 in the B2 field): 1,000,000 / 1,000 = 1,000
    let mut f = machine("79172000");
    f.c.set_w(Reg::new(1), 1_000_000);
    f.c.set_w(Reg::new(2), 1_000);
    f.run().unwrap();
    assert_eq!(f.c.w(Reg::new(1)), 1_000);
    // the logical reading: a dividend with its high bit on divides as a large positive
    let mut f = machine("79172000");
    f.c.set_w(Reg::new(1), 0x8000_0000);
    f.c.set_w(Reg::new(2), 2);
    f.run().unwrap();
    assert_eq!(f.c.w(Reg::new(1)), 0x4000_0000);
    // by zero: binary divide, suppressed (W1 unchanged)
    let mut f = machine("79172000");
    f.c.set_w(Reg::new(1), 5);
    f.c.set_w(Reg::new(2), 0);
    assert_eq!(f.exception().code, 0x22);
    assert_eq!(f.c.w(Reg::new(1)), 5);
}

#[test]
fn clcr_forms_0_and_1_compare_and_every_other_form_stops() {
    // CLCR 000(B2),010(B2),R5 (E9 50): R5 = 2 -> 3 bytes, equal, CC 0, no register changed
    let mut f = machine("e9502000 2010");
    f.c.set_rb(ByteReg::new(5), 2);
    f.put(DATA, &hex("c1c2c3"));
    f.put(DATA + 0x10, &hex("c1c2c3"));
    f.run().unwrap();
    assert_eq!((f.c.cpu.cc.bits(), f.c.rb(ByteReg::new(5)), f.c.cpu.b[2]), (0, 2, VR | DATA));
    // form 1 (E9 51) on unequal operands: the bases advanced to the differing byte
    let mut f = machine("e9512000 2010");
    f.c.set_rb(ByteReg::new(5), 2);
    f.put(DATA, &hex("c1c2c3"));
    f.put(DATA + 0x10, &hex("c1c2c4"));
    f.run().unwrap();
    assert_eq!((f.c.cpu.cc.bits(), f.c.rb(ByteReg::new(5)), f.c.cpu.b[2]), (1, 0, VR | (DATA + 2)));
    // forms 2 to F are unassigned: the run stops, nothing is compared
    for form in 2..=0xFu8 {
        let mut f = machine("e9502000 2010");
        f.c.set_rb(ByteReg::new(5), 2);
        f.c.cpu.cc = Cc::new(3);
        let b = [0xE9, 0x50 | form, 0x20, 0x00, 0x20, 0x10];
        match f.c.execute(0xE9, &b) {
            Err(Fault::NotImpl(t)) => assert_eq!(t, format!("E9 e{form:X}")),
            r => panic!("form {form:X}: {}", if r.is_ok() { "executed" } else { "stopped otherwise" }),
        }
        assert_eq!(f.c.cpu.cc.bits(), 3, "form {form:X} changed the CC");
    }
}

#[test]
fn packed_arithmetic_follows_the_manual_examples() {
    // AP and SP take the digits as they are (a nibble above 9 counts modulo 10, a sign nibble
    // other than B/D is positive); MP and DP check them: a digit nibble above 9 is a data
    // exception
    let mut f = machine("f3512000 2010");
    f.put(DATA, &hex("00000210261d"));
    f.put(DATA + 0x10, &hex("0a4d"));
    assert_eq!(f.exception().code, 0x1E, "decimal data");
    // a valid AP: 0012345F + 0000100D -> 0012245F, CC 2
    let mut f = machine("f0332000 2010");
    f.put(DATA, &hex("0012345f"));
    f.put(DATA + 0x10, &hex("0000100d"));
    f.run().unwrap();
    assert_eq!(f.bytes(DATA, 4), hex("0012245f"));
    assert_eq!(f.c.cpu.cc.bits(), 2);
    // MP p.10-291: 0000 0210 261D * 004D -> 0000 0841 044F
    let mut f = machine("f3512000 2010");
    f.put(DATA, &hex("00000210261d"));
    f.put(DATA + 0x10, &hex("004d"));
    f.run().unwrap();
    assert_eq!(f.bytes(DATA, 6), hex("00000841044f"));
    // DP: 1256 / 3 in 6 bytes by 2: quotient 418 in 4 bytes, remainder 2 in 2 bytes
    let mut f = machine("f4512000 2010");
    f.put(DATA, &hex("00000001256f"));
    f.put(DATA + 0x10, &hex("003f"));
    f.run().unwrap();
    assert_eq!(f.bytes(DATA, 6), hex("0000418f002f"));
}

#[test]
fn zoned_packed_binary_conversions() {
    // D2 (CVZPX) 000(B2) <- 010(B2) L24 (3 bytes packed <- 5 zoned); CVPZC 020(B2) <- 000(B2) L44
    let mut f = machine("d2242000 2010 e5442020 2000");
    f.put(DATA + 0x10, &hex("f0f1f0f0d0")); // -01000
    f.run().unwrap();
    assert_eq!(f.bytes(DATA, 3), hex("01000d"));
    assert_eq!(f.bytes(DATA + 0x20, 5), hex("f0f1f0f0d0"));
    // CVBP then CVPB round trip of -2 147 483 648
    let mut f = machine("f8002000 2010 f7002020 2000");
    f.put(DATA + 0x10, &hex("80000000"));
    f.run().unwrap();
    assert_eq!(f.bytes(DATA, 8), hex("000002147483648d"));
    assert_eq!(f.bytes(DATA + 0x20, 4), hex("80000000"));
}

#[test]
fn calli_lvt_bi_round_trip_and_tags() {
    // 1000 CALLI 000(B2),@1010 ; 1006 MVBI 040(B2),01 ; 100A BU @1016 ; 100E 0000
    // 1010 LVT 1,4,000(B2) ; 1014 BI 1
    // 1016: MVBI 041(B2),02 ; then an ordinary store into the pointer kills its tag:
    // 101A MVBI 00F(B2),00 ; 101E LVT 1,4,000(B2) -> verify exception
    let mut f =
        machine("ef402000 1010 9b012040 6f001016 0000 64142000 1e10 9b022041 9b00200f 64142000");
    let x = f.exception();
    assert_eq!(f.bytes(DATA + 0x40, 2), hex("0102"));
    assert_eq!(x.code, 0x34, "verify: {x}");
    // the processor leaves the IAR past a suppressed instruction; the ILC in the CRE locates it
    // (only a translation exception is nullified, SC21 p.6-23)
    assert!(!x.nullify);
    assert_eq!(f.c.cpu.iar, CODE + 0x22, "IAR past the LVT");
    assert_eq!(f.c.cpu.ilc, 4);
    assert!(!f.c.cpu.mem.tag(super::real(DATA)));
}

#[test]
fn lvtnu_takes_an_untagged_quadword_as_null_and_verifies_a_pointer() {
    // 1000 LVTNU 1,2,000(B2): the quadword at DATA is untagged zeros (a null pointer) ->
    // B1 = the null address, CC 1, no exception
    let mut f = machine("7c122000");
    f.c.cpu.cc = Cc::new(3);
    f.run().unwrap();
    assert_eq!(f.c.cpu.b[1], super::pointer::NULL_ADDRESS);
    assert_eq!(f.c.cpu.cc, Cc::new(1));
    // an untagged quadword that is not all zeros holds no pointer either
    let mut f = machine("7c122000");
    f.put(DATA, &hex("00000000 00000001 00000001 00000000"));
    f.run().unwrap();
    assert_eq!(f.c.cpu.b[1], super::pointer::NULL_ADDRESS);
    assert_eq!(f.c.cpu.cc, Cc::new(1));
    // 64 LVT on the same untagged quadword is still the verify exception
    let mut f = machine("64122000");
    f.put(DATA, &hex("00000000 00000001 00000001 00000000"));
    let x = f.exception();
    assert_eq!(x.code, 0x34, "verify: {x}");
    // LVTNU on an operand that is not quadword aligned: LVT's specification exception
    let mut f = machine("7c122008");
    let x = f.exception();
    assert_eq!(x.code, 0x18, "specification: {x}");
}

#[test]
fn lsgb_csach_and_cal_limits() {
    // LR 5,2; 0D 5,D (segment-group base); CSACH 1 <- B4 + (idx-1)*size
    let mut f = machine("1552 0d5d af14 2000 2010");
    f.c.cpu.b[4] = VR | (DATA + 0x100);
    f.put(DATA, &hex("00000005 0006"));
    f.put(DATA + 0x10, &hex("0003"));
    f.run().unwrap();
    assert_eq!(f.c.cpu.b[5], VR);
    assert_eq!(f.c.cpu.b[1], VR | (DATA + 0x100 + 12));
    // index beyond the limit -> specification exception, CSACH suppressed
    let mut f = machine("af14 2000 2010");
    f.c.cpu.b[4] = VR | (DATA + 0x100);
    f.put(DATA, &hex("00000005 0006"));
    f.put(DATA + 0x10, &hex("0006"));
    assert_eq!(f.exception().code, 0x18);
    assert_eq!(f.c.cpu.b[1], 0, "suppressed");
    // CAL below the space-locator offset (sg:00001D = 0x002000) -> invalid segment group
    // (CALHI, 5C, is plain address arithmetic on the AS/400: no locator check)
    let mut f = machine("4c12 2020");
    f.put(DATA + 0x20, &hex("fffffff0"));
    f.put(0x1D, &hex("002000"));
    assert_eq!(f.exception().code, 0x40);
    let mut f = machine("5c12 fff0");
    f.put(0x1D, &hex("002000"));
    f.run().unwrap();
    assert_eq!(f.c.cpu.b[1], VR | (DATA - 0x10));
}

#[test]
fn a_system_38_segment_group_has_one_header_at_its_base() {
    // 000150 04 0006: a group whose third byte ends in hex 0, 64 KB index 04.  The AS/400 reads
    // a small segment there, its header (SID extender, space locator) at 000150 04 0000; the
    // System/38 has no small segments, the header is the group's first 32 bytes (SC21-9037-03
    // p.9-47), so a CAL past the first 64 KB is checked against the group's own locator.
    let va = super::VirtualAddress::new(0x0001_5004_0006);
    let mut f = machine("0000");
    assert_eq!(f.c.extender_base(va).bits(), 0x0001_5004_0000);
    assert_eq!(f.c.locator_base(va).bits(), 0x0001_5004_0000);
    f.c.set_arch(super::Arch::S38);
    assert_eq!(f.c.extender_base(va).bits(), 0x0001_5000_0000);
    assert_eq!(f.c.locator_base(va).bits(), 0x0001_5000_0000);
    // a group whose third byte does not end in 0 has its header at the base on both
    let other = super::VirtualAddress::new(0x0001_5104_0006);
    assert_eq!(f.c.extender_base(other).bits(), 0x0001_5100_0000);
}

#[test]
fn edpd_reproduces_the_manual_example() {
    // SC21-9037-03 p.10-190: mask (34 bytes) at D(B4), result at B(E), source at B(F),
    // r(A) = result length - 1 = 0x10, r(B) = 11 source digits.  Source -0000001234567.
    let mut f = machine("6321 4000");
    let mask = hex("b1405bae5bae b2b2b2b2 b06bae b2b2b2 b06bae b2b2b2 b34bae aaaa af4040aec4c2ae");
    assert_eq!(mask.len(), 0x22);
    f.c.cpu.b[4] = VR | (DATA + 0x100);
    f.put(DATA + 0x100, &mask);
    f.put(DATA + 0x200, &hex("00001234567d"));
    f.c.cpu.b[0xE] = VR | (DATA + 0x300);
    f.c.cpu.b[0xF] = VR | (DATA + 0x200);
    f.c.set_rb(ByteReg::new(0xA), 0x10);
    f.c.set_rb(ByteReg::new(0xB), 0x0B);
    f.c.cpu.b[1] = VR | (DATA + 0x400); // a live base (a record pointer): EDPD leaves it alone
    f.run().unwrap();
    assert_eq!(f.c.cpu.b[1], VR | (DATA + 0x400), "B1 is not altered");
    // "$12,345.67DB" right-aligned in 17 bytes
    assert_eq!(
        f.bytes(DATA + 0x300, 17),
        hex("4040404040 5bf1f26bf3f4f54bf6f7 c4c2")
    );
    assert_eq!(
        f.c.cpu.b[0xF],
        VR | (DATA + 0x305),
        "first significant character (B(F), p.10-184): the floating '$'"
    );
}

#[test]
fn scan_finds_a_character_in_single_mode() {
    // controls: mode 00, scan char '$' (5B) in byte 3, string end offset in bytes 5-7
    // SCAN 000(B2),000(B0) with M3 = C (no escape branch, single mode), M4 = 8 (equal)
    let s = DATA + 0x40;
    let mut ctl = vec![0u8, 0, 0, 0x5B, 0];
    ctl.extend_from_slice(&((s + 4) as u32).to_be_bytes()[1..]);
    let mut f = machine("cfc82000 0000");
    f.put(s, &hex("c1c2c35bc4"));
    f.put(DATA, &ctl);
    f.c.cpu.b[0xD] = VR | s;
    f.run().unwrap();
    assert_eq!(f.c.cpu.cc.bits(), 0);
    assert_eq!(f.c.cpu.b[0xD], VR | (s + 3));
    // not found: CC 3, B(D) left at the last byte
    let mut f = machine("cfc82000 0000");
    f.put(s, &hex("c1c2c3c4c5"));
    f.put(DATA, &ctl);
    f.c.cpu.b[0xD] = VR | s;
    f.run().unwrap();
    assert_eq!(f.c.cpu.cc.bits(), 3);
    assert_eq!(f.c.cpu.b[0xD], VR | (s + 4));
}

#[test]
fn csh_compares_and_swaps_a_halfword() {
    // SC21-9037 p.10-53's example: CSH 5,6,330(B3) with R5 = 58F3, R6 = 845F and 58F3 at the
    // second operand: equal, the halfword <- 845F, CC 0
    let mut f = machine("7d563330");
    f.c.cpu.b[3] = VR | DATA;
    f.put(DATA + 0x330, &[0x58, 0xF3]);
    f.c.cpu.b[5] = 0x58F3;
    f.c.cpu.b[6] = 0x845F;
    f.c.cpu.cc = Cc::new(2);
    f.run().unwrap();
    assert_eq!(f.bytes(DATA + 0x330, 2), [0x84, 0x5F]);
    assert_eq!((f.c.r(Reg::new(5)), f.c.r(Reg::new(6)), f.c.cpu.cc.bits()), (0x58F3, 0x845F, 0));
    // unequal: R5 <- the halfword, nothing stored, CC 1
    let mut f = machine("7d563330");
    f.c.cpu.b[3] = VR | DATA;
    f.put(DATA + 0x330, &[0x12, 0x34]);
    f.c.cpu.b[5] = 0x58F3;
    f.c.cpu.b[6] = 0x845F;
    f.run().unwrap();
    assert_eq!(f.bytes(DATA + 0x330, 2), [0x12, 0x34]);
    assert_eq!((f.c.r(Reg::new(5)), f.c.cpu.cc.bits()), (0x1234, 1));
    // off a halfword boundary: specification, suppressed (storage and R5 unchanged)
    let mut f = machine("7d563331");
    f.c.cpu.b[3] = VR | DATA;
    f.put(DATA + 0x330, &[0x58, 0xF3, 0x00]);
    f.c.cpu.b[5] = 0x58F3;
    f.c.cpu.b[6] = 0x845F;
    f.c.cpu.cc = Cc::new(2);
    assert_eq!(f.run().unwrap_err().code, 0x18);
    assert_eq!(f.bytes(DATA + 0x330, 3), [0x58, 0xF3, 0x00]);
    assert_eq!((f.c.r(Reg::new(5)), f.c.cpu.cc.bits()), (0x58F3, 2));
}

#[test]
fn ee_22_routine_hooks_change_nothing() {
    // a routine's entry hook (EE 22 FC1C 4FEA, before its SVLM1 20,001 prologue) and an exit
    // hook (EE 22 F8F8 16CD, before its BRL): no register, CC or storage changes
    let mut f = machine("ee22fc1c4fea ee22f8f816cd");
    f.c.cpu.cc = Cc::new(2);
    let (b, data) = (f.c.cpu.b, f.bytes(DATA, 0x100));
    f.run().unwrap();
    assert_eq!((f.c.cpu.b, f.c.cpu.cc.bits(), f.c.cpu.iar), (b, 2, f.stop));
    assert_eq!(f.bytes(DATA, 0x100), data);
    // an EE 22 of another shape still stops the run
    let mut f = machine("ee2200102020");
    let raw = hex("ee2200102020");
    assert!(matches!(f.c.execute(0xEE, &raw), Err(Fault::NotImpl(_))));
}

/// FNC2 takes the FRAT entry form the system declared (linkage.rs `FratEntry`).  The FRAT at
/// V=R 8000 0003 0000 holds a 10-byte entry 7E at 10 x 7E, and at 8 x 7E bytes that are no
/// entry, which the 8-byte reading refuses (code 18); an 8-byte table's entry 7E is read 8 bytes
/// apart.  The stack entry at B3 = V=R 0x40000 names its next at +100.
#[test]
fn fnc2_takes_ten_byte_frat_entries_where_the_system_declares_them_and_eight_otherwise() {
    use super::FratEntry;
    const FRAT: u64 = 0x30000;
    let build = |entry, stop| {
        let mut f = machine("a87e 2010 2020");
        f.c.cpu.frat_entry = entry;
        f.put(0xA2, &hex("8000 0003 0000"));
        f.put(FRAT + 8 * 0x7E, &hex("bfff c400 0000 0b1e"));
        f.put(FRAT + 10 * 0x7E, &hex("d92e 8000 000b d8f8 dfff"));
        f.put(0x40000, &hex("0100"));
        f.c.cpu.b[3] = VR | 0x40000;
        f.stop = stop;
        f
    };
    // 10 bytes apart
    let mut f = build(FratEntry::Ten, 0xD92E);
    f.run().unwrap();
    assert_eq!((f.c.cpu.iar, f.c.cpu.b[0]), (0xD92E, VR | 0xB_D8F8), "IAR and B0 from entry 7E, 10 bytes per entry");
    assert_eq!((f.c.cpu.b[1], f.c.cpu.b[2]), (VR | (DATA + 0x10), VR | (DATA + 0x20)), "the operands' addresses");
    assert_eq!(f.bytes(0x40078, 8), hex("1006 8000 0000 0000"), "the updated IAR at +78, B0 at +7A");
    // the same table read 8 bytes apart
    let mut f = build(FratEntry::Eight, 0xD92E);
    let x = f.exception();
    assert_eq!(x.code, 0x18, "specification: {x}");
    // an 8-byte table
    let mut f = build(FratEntry::Eight, 0x8A36);
    f.put(FRAT + 8 * 0x7E, &hex("8a36 0000 0400 8a00"));
    f.run().unwrap();
    assert_eq!((f.c.cpu.iar, f.c.cpu.b[0]), (0x8A36, 0x0000_0400_8A00), "IAR and B0 from entry 7E, 8 bytes per entry");
}

/// A machine for SENDMW, the shape of SC21-9037 p.10-342..345's example: the prime TDQ at
/// V=R 3000 (CAT+52) holding the current TDE A (4000, priority 8); TDE B (4400, priority 9)
/// waiting on the SRQ at 5000 (key length 1), its TDQ the prime one (+1E); SRM2 (5200, key 2)
/// on the SRQ; SRM1 at `srm1` (key 1, its TDE field +7A = A), B4 = SRM1, B5 = the SRQ.
fn sendmw_machine(srm1: u64) -> Frag {
    let mut f = machine("694e5000");
    let (tdq, a, b, srq, srm2) = (0x3000u64, 0x4000u64, 0x4400u64, 0x5000u64, 0x5200u64);
    let six = |x: u64| (VR | x).to_be_bytes()[2..].to_vec();
    f.put(0x52, &six(tdq));
    f.put(a + 8, &[0, 0, 0, 8]);
    f.put(b + 8, &[0, 0, 0, 9]);
    f.put(b + 0x1E, &six(tdq));
    f.put(srm2 + 8, &[2]);
    f.put(srm1 + 8, &[1]);
    f.put(srm1 + 0x7A, &six(a));
    let r = super::real;
    f.c.enq_tde(r(tdq), r(a)).unwrap();
    f.c.enq_tde(r(srq), r(b)).unwrap();
    f.c.enq_msg(r(srq), r(srm2), 0).unwrap();
    f.c.cpu.cur = crate::system::test_tde(a);
    f.c.cpu.disp_enabled = true;
    f.c.cpu.b[4] = VR | srm1;
    f.c.cpu.b[5] = VR | srq;
    f.c.cpu.iar = CODE + 4;
    f
}

#[test]
fn sendmw_sends_and_the_sender_waits() {
    // SENDMW 4,E,000(B5) (SC21-9037 p.10-341): SRM1 enqueued first (I = 111x), B moved to the
    // TDQ, A off it with descriptor bit 6 set, SRM1's bit 6 set, B dispatched; A resumes past
    // the SENDMW
    let mut f = sendmw_machine(0x5400);
    f.c.cpu.cc = Cc::new(2);
    f.c.execute(0x69, &hex("694e5000")).unwrap();
    let r = super::real;
    assert_eq!(f.c.lst(r(0x5000), crate::system::view::List::Messages).unwrap(), [r(0x5400), r(0x5200)]);
    assert!(f.c.tde_list(r(0x5000)).unwrap().is_empty(), "the SRQ's wait list is empty");
    assert_eq!(f.c.tde_list(r(0x3000)).unwrap(), [r(0x4400)]);
    assert_eq!(f.bytes(0x5400, 1)[0] & 0x02, 0x02, "SRM1 descriptor bit 6");
    assert_eq!(f.bytes(0x4000, 1)[0] & 0x06, 0x02, "A: bit 6 on, not enqueued");
    assert_eq!(f.bytes(0x4400, 1)[0] & 0x02, 0, "B: bit 6 off");
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x4400));
    assert_eq!(f.bytes(0x4000 + 0x30, 2), (CODE + 4).to_be_bytes(), "A's saved IAR");
    assert_eq!(f.bytes(0x4000 + 0x2C, 4)[3], 8 >> 2, "A's saved CC");
}

/// A synchronous bus operation's issuing task waits in the instruction (`bus_wait`): it stays
/// on the prime TDQ and the dispatcher passes over it, the next ready task running; the
/// operation's end (`complete_sync`) writes the block (+0xF = 02) and makes the task
/// dispatchable again, past the instruction -- preempting a lower-priority task, as a send
/// would.  With task dispatching disabled the task cannot wait.
#[test]
fn a_synchronous_bus_operation_lets_the_other_tasks_run_until_its_end() {
    use super::bus::Suspended;
    use crate::address::VirtualAddress;
    let r = super::real;
    // the SENDMW machine's shape: A (4000, priority 8) current, B (4400, priority 9) ready on
    // the prime TDQ; the op block at V=R 6000, its request slot the 0x40 below
    let mut f = sendmw_machine(0x5400);
    f.c.deq_tde(r(0x5000), r(0x4400)).unwrap();
    f.c.enq_tde(r(0x3000), r(0x4400)).unwrap();
    f.put(0x4000 + 0x1E, &(VR | 0x3000).to_be_bytes()[2..]); // A's TDQ: the prime one
    let block = VirtualAddress::new(VR | 0x6000);
    assert_eq!(f.c.bus_wait(block).unwrap(), Suspended::Waiting);
    assert_eq!(f.c.tde_list(r(0x3000)).unwrap(), [r(0x4000), r(0x4400)], "A stays on the prime TDQ");
    f.c.cpu.iar = CODE + 4;
    f.c.save_state(r(0x4000)).unwrap();
    f.c.dispatch("bus wait").unwrap();
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x4400), "B runs meanwhile, A passed over");
    assert_eq!(f.c.cpu.bus_waits.len(), 1);
    f.c.complete_sync(block, 0x1234_5678, [0xAB; 16], 0).unwrap();
    assert!(f.c.cpu.bus_waits.is_empty(), "the wait is over");
    assert_eq!(f.bytes(0x6000 + 0xF, 1), [0x02], "the block's status byte");
    assert_eq!(f.bytes(0x6000 + 0x34, 12), hex("000080021234567800000000"), "the response at +34");
    assert_eq!(f.bytes(0x6000 - 0x40 + 0x18, 16), [0xAB; 16], "the reply blob in the request slot");
    assert_eq!(f.c.tde_list(r(0x3000)).unwrap(), [r(0x4000), r(0x4400)], "A where it was, ahead of B");
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x4000), "and dispatched: B preempted");
    assert_eq!(f.c.cpu.iar, CODE + 4, "past the instruction");
    // task dispatching disabled: the task runs on and the operation completes in place
    let mut f = sendmw_machine(0x5400);
    f.c.cpu.disp_enabled = false;
    assert_eq!(f.c.bus_wait(block).unwrap(), Suspended::Running);
    assert_eq!(f.c.tde_list(r(0x3000)).unwrap(), [r(0x4000)], "A stays on the prime TDQ");
    assert!(f.c.cpu.bus_waits.is_empty());
}

/// The synchronous bus operation enables task dispatching where the system declares it (OS/400
/// V1), as ETD does; undeclared, it leaves dispatching as it finds it.  0D 68 with B6 the block
/// at V=R 6000, on a bus that completes at once (+0xF = 01), issued by task A (4000), the only
/// one on the prime TDQ: it runs on either way.
#[test]
fn a_synchronous_bus_operation_enables_dispatching_where_the_system_declares_it() {
    for declared in [true, false] {
        let mut f = sendmw_machine(0x5400);
        f.c.cpu.io_enables_dispatching = declared;
        f.c.cpu.disp_enabled = false;
        f.c.cpu.b[6] = VR | 0x6000;
        f.c.execute(0x0D, &hex("0d68")).unwrap();
        assert_eq!(f.bytes(0x6000 + 0xF, 1), [0x01], "the operation was issued");
        assert_eq!(f.c.cpu.disp_enabled, declared);
        assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x4000), "A runs on");
    }
}

/// The rest of what ETD does, where the system declares the form: an operation that ends in
/// the instruction is followed by the dispatcher's look at the prime TDQ.  A (4000, priority
/// 8) runs with dispatching disabled while B (4400, priority 7) is ready ahead of it; A's bus
/// operation on the block at V=R 6000 completes at once, dispatching is enabled and B runs, A
/// resuming past the instruction.  Undeclared, A runs on with dispatching disabled.
#[test]
fn a_bus_operation_that_enables_dispatching_dispatches_the_task_made_ready_meanwhile() {
    let r = super::real;
    for declared in [true, false] {
        let mut f = sendmw_machine(0x5400);
        f.c.deq_tde(r(0x5000), r(0x4400)).unwrap();
        f.put(0x4400 + 8, &[0, 0, 0, 7]);
        f.c.enq_tde(r(0x3000), r(0x4400)).unwrap();
        assert_eq!(f.c.tde_list(r(0x3000)).unwrap(), [r(0x4400), r(0x4000)], "B ready ahead of A");
        f.c.cpu.io_enables_dispatching = declared;
        f.c.cpu.disp_enabled = false;
        f.c.cpu.b[6] = VR | 0x6000;
        f.c.execute(0x0D, &hex("0d68")).unwrap();
        assert_eq!(f.bytes(0x6000 + 0xF, 1), [0x01], "the operation was issued");
        assert_eq!(f.c.cpu.disp_enabled, declared);
        assert_eq!(f.c.cpu.cur, crate::system::test_tde(if declared { 0x4400 } else { 0x4000 }));
        if declared {
            assert_eq!(f.bytes(0x4000 + 0x30, 2), (CODE + 4).to_be_bytes(), "A's saved IAR");
        }
    }
}

/// A bus operation whose block is not in main store has not run: the page fault is taken with
/// task dispatching as the instruction found it, declared or not.
#[test]
fn a_bus_operation_that_faults_on_its_block_leaves_dispatching_as_it_was() {
    for declared in [true, false] {
        let mut f = machine("0d68");
        f.c.cpu.io_enables_dispatching = declared;
        f.c.cpu.disp_enabled = false;
        f.c.cpu.b[6] = 0x0052_0B00_7800; // a virtual address no hash chain names
        let x = f.exception();
        assert!(x.nullify, "the page fault nullifies the instruction");
        assert!(!f.c.cpu.disp_enabled, "declared {declared}: dispatching still disabled");
    }
}

/// The licensed internal code moves TDEs itself.  While a task waits in a synchronous bus
/// operation it is still on the prime TDQ, so a DQTDE finds it there, and an ENQTDE puts it on
/// a wait list; the operation's end then leaves it where the code put it.  Before, the wait
/// took it off the TDQ unseen and the end put it back, so a task the code had moved to a wait
/// list was on that list and the TDQ at once, and a later send enqueued it twice (a machine
/// check, "TDE ... already on queue", at V3R2's ENDTCP over the 2617).
#[test]
fn a_task_the_code_moves_during_a_bus_wait_stays_where_it_was_moved() {
    use crate::address::VirtualAddress;
    let r = super::real;
    let mut f = sendmw_machine(0x5400);
    f.c.deq_tde(r(0x5000), r(0x4400)).unwrap();
    f.c.enq_tde(r(0x3000), r(0x4400)).unwrap();
    f.put(0x4000 + 0x1E, &(VR | 0x3000).to_be_bytes()[2..]);
    let block = VirtualAddress::new(VR | 0x6000);
    f.c.bus_wait(block).unwrap();
    f.c.cpu.iar = CODE + 4;
    f.c.save_state(r(0x4000)).unwrap();
    f.c.dispatch("bus wait").unwrap();
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x4400));
    // B, as the licensed internal code does, moves A from the TDQ to the SRQ's wait list
    assert!(f.c.deq_tde(r(0x3000), r(0x4000)).unwrap(), "DQTDE finds the waiting task on the TDQ");
    f.c.enq_tde(r(0x5000), r(0x4000)).unwrap();
    f.c.complete_sync(block, 0x1234_5678, [0xAB; 16], 0).unwrap();
    assert!(f.c.cpu.bus_waits.is_empty(), "the wait is over");
    assert_eq!(f.c.tde_list(r(0x3000)).unwrap(), [r(0x4400)], "A is not put back on the TDQ");
    assert_eq!(f.c.tde_list(r(0x5000)).unwrap(), [r(0x4000)], "A once, on the wait list it was moved to");
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x4400), "B runs on");
    assert_eq!(f.bytes(0x6000 + 0xF, 1), [0x02], "the block is completed all the same");
}

/// A task the licensed internal code takes off the TDQ during the wait and puts back on it
/// (a priority change: DQTDE, the priority, EQTDE) is on the TDQ when the operation ends, so it
/// is dispatched then -- not left, as a task the code took off and kept off is.
#[test]
fn a_task_put_back_on_the_tdq_during_a_bus_wait_is_dispatched_at_its_end() {
    use crate::address::VirtualAddress;
    let r = super::real;
    let mut f = sendmw_machine(0x5400);
    f.c.deq_tde(r(0x5000), r(0x4400)).unwrap();
    f.c.enq_tde(r(0x3000), r(0x4400)).unwrap();
    f.put(0x4000 + 0x1E, &(VR | 0x3000).to_be_bytes()[2..]);
    let block = VirtualAddress::new(VR | 0x6000);
    f.c.bus_wait(block).unwrap();
    f.c.cpu.iar = CODE + 4;
    f.c.save_state(r(0x4000)).unwrap();
    f.c.dispatch("bus wait").unwrap();
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x4400));
    assert!(f.c.deq_tde(r(0x3000), r(0x4000)).unwrap());
    f.c.enq_tde(r(0x3000), r(0x4000)).unwrap();
    f.c.complete_sync(block, 0x1234_5678, [0xAB; 16], 0).unwrap();
    assert_eq!(f.c.tde_list(r(0x3000)).unwrap(), [r(0x4000), r(0x4400)], "A once on the TDQ");
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x4000), "A dispatched at its end: B preempted");
}

/// A task that runs while on no queue (as early in an IPL) and waits in a synchronous bus
/// operation is made ready at the operation's end, as a send would make it: the wait did not
/// take it off a queue, so nothing else would.
#[test]
fn a_task_on_no_queue_is_made_ready_at_its_bus_waits_end() {
    use crate::address::VirtualAddress;
    let r = super::real;
    let mut f = sendmw_machine(0x5400);
    f.put(0x4000 + 0x1E, &(VR | 0x3000).to_be_bytes()[2..]);
    // A runs while on no queue
    f.c.deq_tde(r(0x3000), r(0x4000)).unwrap();
    let block = VirtualAddress::new(VR | 0x6000);
    f.c.bus_wait(block).unwrap();
    f.c.cpu.iar = CODE + 4;
    f.c.save_state(r(0x4000)).unwrap();
    f.c.dispatch("bus wait").unwrap();
    assert_eq!(f.c.cpu.cur, None, "nothing else to run: the wait state");
    f.c.complete_sync(block, 0x1234_5678, [0xAB; 16], 0).unwrap();
    assert_eq!(f.c.tde_list(r(0x3000)).unwrap(), [r(0x4000)], "A ready");
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x4000), "and dispatched");
}

/// A task on no queue when its bus wait begins that the code then enqueues on a wait list (an
/// EQTDE, which no DQTDE preceded) is left on that list at the operation's end: its enqueued
/// bit says the code has placed it.  Made ready there, it would sit on the TDQ and the wait list
/// at once, and the send that later releases it would machine-check ("already on queue").
#[test]
fn a_task_on_no_queue_the_code_enqueues_during_a_bus_wait_stays_on_its_wait_list() {
    use crate::address::VirtualAddress;
    let r = super::real;
    let mut f = sendmw_machine(0x5400);
    f.put(0x4000 + 0x1E, &(VR | 0x3000).to_be_bytes()[2..]);
    // A runs while on no queue
    f.c.deq_tde(r(0x3000), r(0x4000)).unwrap();
    let block = VirtualAddress::new(VR | 0x6000);
    f.c.bus_wait(block).unwrap();
    f.c.cpu.iar = CODE + 4;
    f.c.save_state(r(0x4000)).unwrap();
    f.c.dispatch("bus wait").unwrap();
    assert_eq!(f.c.cpu.cur, None, "nothing else to run: the wait state");
    // the code enqueues A on the SRQ's wait list, ahead of B (priority 8 before 9)
    f.c.enq_tde(r(0x5000), r(0x4000)).unwrap();
    f.c.complete_sync(block, 0x1234_5678, [0xAB; 16], 0).unwrap();
    assert!(f.c.cpu.bus_waits.is_empty(), "the wait is over");
    assert!(f.c.tde_list(r(0x3000)).unwrap().is_empty(), "A not made ready");
    assert_eq!(f.c.tde_list(r(0x5000)).unwrap(), [r(0x4000), r(0x4400)], "A once, on the wait list");
    assert_eq!(f.c.cpu.cur, None, "still the wait state");
    // the send that releases A moves it to its TDQ without a machine check
    assert!(f.c.deq_tde(r(0x5000), r(0x4000)).unwrap());
    f.c.wake(r(0x4000)).unwrap();
    assert_eq!(f.c.tde_list(r(0x3000)).unwrap(), [r(0x4000)], "A once, on the TDQ");
}

#[test]
fn sendmw_machine_checks() {
    // the SRM's TDE field (+7A..+7F) outside the SRM's page
    let mut f = sendmw_machine(0x55C0);
    assert!(matches!(f.c.execute(0x69, &hex("694e5000")), Err(Fault::Halt(_))));
    // task dispatching disabled: the task cannot wait
    let mut f = sendmw_machine(0x5400);
    f.c.cpu.disp_enabled = false;
    assert!(matches!(f.c.execute(0x69, &hex("694e5000")), Err(Fault::Halt(_))));
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x4000));
}

/// A machine for B6/B3: the SRQ at V=R 5000 holding SRM 5200 (key bytes 2.. = 01) then SRM
/// 5400 (key bytes 2.. = FF FF FF 00), B5 = the SRQ; at DATA the described key, compared from
/// key byte 2 for 40 bytes: `02 27 0000` + FF FF FF 00 and zeros.
fn by_key_machine(code: &str) -> Frag {
    let mut f = machine(code);
    let (srq, srm1, srm2) = (0x5000u64, 0x5200u64, 0x5400u64);
    f.put(srm1 + 8 + 2, &[0x01]);
    f.put(srm2 + 8 + 2, &[0xFF, 0xFF, 0xFF, 0x00]);
    let r = super::real;
    f.c.enq_msg(r(srq), r(srm1), 0).unwrap();
    f.c.enq_msg(r(srq), r(srm2), 0).unwrap();
    f.c.cpu.b[5] = VR | srq;
    f.put(DATA, &hex("02270000 ffffff00"));
    f
}

#[test]
fn b6_search_e_dequeues_the_first_srm_whatever_its_key() {
    // B6 4,E,000(B5),000(B2): DQM's 111x (SC21 p.10-164) -- the first SRM, the described key
    // ignored though it is the second SRM's; CC 0 one left, then CC 1 none left, then CC 3
    let r = super::real;
    let code = "b64e50002000";
    let mut f = by_key_machine(code);
    f.c.execute(0xB6, &hex(code)).unwrap();
    assert_eq!((f.c.cpu.b[4], f.c.cpu.cc), (VR | 0x5200, Cc::new(0)));
    assert_eq!(f.c.lst(r(0x5000), crate::system::view::List::Messages).unwrap(), [r(0x5400)]);
    assert_eq!(f.bytes(0x5200, 1)[0] & 0x0C, 0, "the dequeued SRM's chain bits off");
    f.c.execute(0xB6, &hex(code)).unwrap();
    assert_eq!((f.c.cpu.b[4], f.c.cpu.cc), (VR | 0x5400, Cc::new(1)));
    f.c.cpu.b[4] = 0;
    f.c.execute(0xB6, &hex(code)).unwrap();
    assert_eq!((f.c.cpu.b[4], f.c.cpu.cc), (0, Cc::new(3)), "an empty queue: B4 not altered");
    // B3 4,E: finds the first SRM and leaves both on the queue
    let code = "b34e50002000";
    let mut f = by_key_machine(code);
    f.c.execute(0xB3, &hex(code)).unwrap();
    assert_eq!((f.c.cpu.b[4], f.c.cpu.cc), (VR | 0x5200, Cc::new(0)));
    assert_eq!(f.c.lst(r(0x5000), crate::system::view::List::Messages).unwrap(), [r(0x5200), r(0x5400)]);
    // B6 4,8 (=): the described key's SRM, the second
    let code = "b64850002000";
    let mut f = by_key_machine(code);
    f.c.execute(0xB6, &hex(code)).unwrap();
    assert_eq!((f.c.cpu.b[4], f.c.cpu.cc), (VR | 0x5400, Cc::new(0)));
    // B6 4,0 (000x): no key satisfies it -- specification, suppressed (the queue unchanged)
    let mut f = by_key_machine("b64050002000");
    assert_eq!(f.exception().code, 0x18);
    assert_eq!(f.c.lst(r(0x5000), crate::system::view::List::Messages).unwrap(), [r(0x5200), r(0x5400)]);
}

/// A machine for DQMKM: the SRQ at V=R 5000 with 8-byte keys (+9 = 07) holding SRM 5200 then
/// SRM 5400 with the keys given, BC = the SRQ; the 16-byte key and mask at DATA + 0x3B0, B3 =
/// DATA (the operands `BE DF C000 33B0` names).
fn key_mask_machine(code: &str, keys: [&str; 2], key_mask: &str) -> Frag {
    let mut f = machine(code);
    let r = super::real;
    f.put(0x5009, &[0x07]);
    for (srm, k) in [(0x5200u64, keys[0]), (0x5400, keys[1])] {
        f.put(srm + 8, &hex(k));
        f.c.enq_msg(r(0x5000), r(srm), 0).unwrap();
    }
    f.c.cpu.b[0xC] = VR | 0x5000;
    f.c.cpu.b[3] = VR | DATA;
    f.put(DATA + 0x3B0, &hex(key_mask));
    f
}

const DQMKM: &str = "bedfc00033b0"; // DQMKM BD,000(BC),3B0(B3)

fn messages(f: &mut Frag) -> Vec<crate::address::RealAddress> {
    f.c.lst(super::real(0x5000), crate::system::view::List::Messages)
        .unwrap()
}

#[test]
fn dqmkm_compares_where_the_mask_is_0_and_selects_on_a_bit_in_common_where_it_is_1() {
    let r = super::real;
    // equal on the first six bytes, the last halfword masked (both SRMs have bits in common
    // with FFFF): the second SRM, by its third to sixth bytes; CC 0, one left
    let keys = ["8000000000D1FFFF", "8000000000D6FFFF"];
    let mut f = key_mask_machine(DQMKM, keys, "8000000000D6FFFF 000000000000FFFF");
    f.run().unwrap();
    assert_eq!((f.c.cpu.b[0xD], f.c.cpu.cc), (VR | 0x5400, Cc::new(0)));
    assert_eq!(messages(&mut f), [r(0x5200)]);
    assert_eq!(
        f.bytes(0x5400, 1)[0] & 0x0C,
        0,
        "the dequeued SRM's chain bits off"
    );
    assert_eq!(f.bytes(0x5200, 1)[0] & 0x08, 0, "the SRM left is the last");
    assert_eq!(
        f.bytes(0x5400 + 8, 8),
        hex(keys[1]),
        "the SRM's key is not altered"
    );
    // only the first halfword compared, the rest masked: bit 15 in common with each SRM; the
    // first SRM, CC 0, then the second, CC 1 (the queue empty), then CC 3 with BD unchanged
    let mut f = key_mask_machine(DQMKM, keys, "8000000000000001 0000FFFFFFFFFFFF");
    f.run().unwrap();
    assert_eq!((f.c.cpu.b[0xD], f.c.cpu.cc), (VR | 0x5200, Cc::new(0)));
    f.c.execute(0xBE, &hex(DQMKM)).unwrap();
    assert_eq!((f.c.cpu.b[0xD], f.c.cpu.cc), (VR | 0x5400, Cc::new(1)));
    assert_eq!(f.bytes(0x5000, 1)[0] & 0x08, 0, "the SRQ has no messages");
    f.c.cpu.b[0xD] = 0x1234;
    f.c.execute(0xBE, &hex(DQMKM)).unwrap();
    assert_eq!((f.c.cpu.b[0xD], f.c.cpu.cc), (0x1234, Cc::new(3)));
    // an all-zero mask is an equal compare of the whole key
    let mut f = key_mask_machine(DQMKM, keys, "8000000000D1FFFF 0000000000000000");
    f.run().unwrap();
    assert_eq!((f.c.cpu.b[0xD], f.c.cpu.cc), (VR | 0x5200, Cc::new(0)));
}

#[test]
fn dqmkm_with_no_srm_selected_sets_cc_3_and_leaves_the_queue() {
    let r = super::real;
    // a bit differs where the mask is 0 (the third to sixth bytes): neither SRM
    let keys = ["8000000000D1FFFF", "8000000000D6FFFF"];
    let mut f = key_mask_machine(DQMKM, keys, "8000000000D7FFFF 000000000000FFFF");
    f.c.cpu.b[0xD] = 0x1234;
    f.run().unwrap();
    assert_eq!((f.c.cpu.b[0xD], f.c.cpu.cc), (0x1234, Cc::new(3)));
    assert_eq!(messages(&mut f), [r(0x5200), r(0x5400)]);
    // the first halfword differs, the rest masked
    let mut f = key_mask_machine(DQMKM, keys, "4000000000000001 0000FFFFFFFFFFFF");
    f.run().unwrap();
    assert_eq!(f.c.cpu.cc, Cc::new(3));
    assert_eq!(messages(&mut f), [r(0x5200), r(0x5400)]);
}

#[test]
fn dqmkm_stops_where_the_selection_is_not_known() {
    let r = super::real;
    let stops = |f: &mut Frag| matches!(f.c.execute(0xBE, &hex(DQMKM)), Err(Fault::NotImpl(_)));
    // equal where the mask is 0 and no masked bit in common (0002 against 0001): not known; the
    // first SRM, not selected either way, is passed; the queue is left as it was
    let mut f = key_mask_machine(
        DQMKM,
        ["4000000000000001", "8000000000D10002"],
        "8000000000000001 0000FFFFFFFFFFFF",
    );
    assert!(stops(&mut f));
    assert_eq!(messages(&mut f), [r(0x5200), r(0x5400)]);
    // a monitored SRM (descriptor byte 1 nonzero) selected
    let mut f = key_mask_machine(
        DQMKM,
        ["8000000000D1FFFF", "8000000000D6FFFF"],
        "8000000000000001 0000FFFFFFFFFFFF",
    );
    f.put(0x5201, &[0x40]);
    assert!(stops(&mut f));
    assert_eq!(messages(&mut f), [r(0x5200), r(0x5400)]);
    // a nonempty SRQ whose keys are not 8 bytes
    let mut f = key_mask_machine(
        DQMKM,
        ["8000000000D1FFFF", "8000000000D6FFFF"],
        "8000000000000001 0000FFFFFFFFFFFF",
    );
    f.put(0x5009, &[0x05]);
    assert!(stops(&mut f));
    assert_eq!(messages(&mut f), [r(0x5200), r(0x5400)]);
    // an empty one, whatever its key length: none selected
    let mut f = machine(DQMKM);
    f.c.cpu.b[0xC] = VR | 0x5000;
    f.c.cpu.b[3] = VR | DATA;
    f.run().unwrap();
    assert_eq!(f.c.cpu.cc, Cc::new(3));
}

#[test]
fn dqmkm_takes_the_one_srm_the_key_and_mask_select_then_finds_none() {
    // an SRQ (header 48 00 .. 07, one SRM), the SRM's descriptor
    // 64 00, its key 8000 0000 00D6 FFFF; the operand 8000 0000 0000 0001, mask 0000 FFFF FFFF
    // FFFF.  Taken: B(D) <- the SRM, the queue's message bit off, the SRM 60 (not enqueued),
    // CC 1; executed again (the caller loops), CC 3.
    let mut f = machine(DQMKM);
    let r = super::real;
    f.put(0x5000, &hex("48000000 00000000 0007"));
    f.put(0x5200, &hex("6400 800000005800 8000000000D6FFFF"));
    f.put(0x500A, &(VR | 0x5200).to_be_bytes()[2..]);
    f.c.cpu.b[0xC] = VR | 0x5000;
    f.c.cpu.b[3] = VR | DATA;
    f.put(DATA + 0x3B0, &hex("8000000000000001 0000FFFFFFFFFFFF"));
    f.run().unwrap();
    assert_eq!((f.c.cpu.b[0xD], f.c.cpu.cc), (VR | 0x5200, Cc::new(1)));
    assert_eq!(f.bytes(0x5000, 1), [0x40]);
    assert_eq!(f.bytes(0x5200, 2), [0x60, 0x00]);
    assert!(f
        .c
        .lst(r(0x5000), crate::system::view::List::Messages)
        .unwrap()
        .is_empty());
    f.c.execute(0xBE, &hex(DQMKM)).unwrap();
    assert_eq!((f.c.cpu.b[0xD], f.c.cpu.cc), (VR | 0x5200, Cc::new(3)));
}

#[test]
fn dqmkm_on_a_queue_another_task_has_busy_is_exception_04() {
    // DQM's SRQ access protocol: busy (byte 0 bit 0x04) with another TDE in +12..+17
    let r = super::real;
    let mut f = key_mask_machine(
        DQMKM,
        ["8000000000D1FFFF", "8000000000D6FFFF"],
        "8000000000000001 0000FFFFFFFFFFFF",
    );
    f.c.cpu.cur = crate::system::test_tde(0x40000);
    let b0 = f.bytes(0x5000, 1)[0] | 0x04;
    f.put(0x5000, &[b0]);
    f.put(0x5012, &(VR | 0x44000).to_be_bytes()[2..]);
    let x = f.exception();
    assert_eq!(x.code, 0x04);
    assert_eq!(f.c.cpu.iar, CODE, "nullified");
    f.put(0x5000, &[b0 & !0x04]);
    assert_eq!(messages(&mut f), [r(0x5200), r(0x5400)]);
}

#[test]
fn dqmkm_on_a_monitored_queue_is_exception_0a() {
    // the SRQ's descriptor byte 1 nonzero, the task's exception mask allowing the monitored-SRQ
    // exception: 0A, nullified; the queue left busy for the task and its messages in place
    let r = super::real;
    let mut f = key_mask_machine(
        DQMKM,
        ["8000000000D1FFFF", "8000000000D6FFFF"],
        "8000000000000001 0000FFFFFFFFFFFF",
    );
    f.c.cpu.cur = crate::system::test_tde(0x40000);
    f.put(0x40014, &[0x04]);
    f.put(0x5001, &[0x40]);
    f.c.cpu.b[0xD] = 0x1234;
    let x = f.exception();
    assert_eq!(x.code, 0x0A);
    assert_eq!(f.c.cpu.iar, CODE, "nullified");
    assert_eq!(f.c.cpu.b[0xD], 0x1234, "B(r) unchanged");
    assert_eq!(f.bytes(0x5000, 1)[0] & 0x04, 0x04, "the queue busy for the task");
    assert_eq!(messages(&mut f), [r(0x5200), r(0x5400)]);
}

#[test]
fn eqm_of_a_monitored_srm_is_exception_0c_before_the_enqueue_with_the_queue_busy() {
    // EQM B5,E,000(BC): the SRM's descriptor byte 1 nonzero (60 08, #PMMATQM's dummy), the
    // task's exception mask allowing the monitored-SRM exception (TDE+14 bit 6): 0C taken
    // before the element is enqueued (SC21 p.6-16), nullified; the queue busy for the task
    // (byte 0 bit 5, the TDE at +12..+17), the SRM not on it -- on the S/38 and the AS/400
    // alike (public issue #289).  With the bit masked the SRM is enqueued and no exception is
    // taken.
    let code = "6c5ec000";
    let srm = "6008 000000000000 8000000000D1FFFF";
    let r = super::real;
    // the operands by each architecture's own V=R form (the S/38's: X'0100 0000' + real)
    let vr = |s38: bool, real: u64| if s38 { super::Arch::S38.vr(r(real)).bits() } else { VR | real };
    for s38 in [true, false] {
        let mut f = machine(code);
        if s38 {
            f.c.set_arch(super::Arch::S38);
        }
        f.put(0x5000, &hex("40000000 00000000 0007"));
        f.put(0x5200, &hex(srm));
        f.c.cpu.b[0xC] = vr(s38, 0x5000);
        f.c.cpu.b[5] = vr(s38, 0x5200);
        f.c.cpu.cur = crate::system::test_tde(0x40000);
        f.put(0x40014, &[0x02]);
        let x = f.exception();
        assert_eq!(x.code, 0x0C);
        assert_eq!(f.c.cpu.iar, CODE, "nullified");
        assert_eq!(f.bytes(0x5000, 1)[0] & 0x04, 0x04, "the queue busy for the task");
        assert_eq!(f.bytes(0x5012, 6), vr(s38, 0x40000).to_be_bytes()[2..], "the owner TDE at +12");
        assert!(messages(&mut f).is_empty(), "taken before the enqueue");
    }
    // the same with the exception masked: enqueued
    for (s38, mask) in [(true, 0xF4u8), (false, 0xF4)] {
        let mut f = machine(code);
        if s38 {
            f.c.set_arch(super::Arch::S38);
        }
        f.put(0x5000, &hex("40000000 00000000 0007"));
        f.put(0x5200, &hex(srm));
        f.c.cpu.b[0xC] = vr(s38, 0x5000);
        f.c.cpu.b[5] = vr(s38, 0x5200);
        f.c.cpu.cur = crate::system::test_tde(0x40000);
        f.put(0x40014, &[mask]);
        f.run().unwrap();
        assert_eq!(f.bytes(0x5000, 1)[0] & 0x04, 0, "not busy");
        assert_eq!(messages(&mut f), [r(0x5200)]);
    }
}

#[test]
fn recvkm_is_not_implemented() {
    let mut f = machine("b7d850802000");
    f.c.cpu.b[5] = VR | 0x5000;
    assert!(matches!(
        f.c.execute(0xB7, &hex("b7d850802000")),
        Err(Fault::NotImpl(_))
    ));
}

#[test]
fn ti_is_a_machine_check_and_in_machine_check_mode_a_check_stop() {
    // TI (SC21 p.10-417): out of machine check mode a machine check (p.9-8..9-11): the log at
    // CAT+0x38 (designation 23, the instruction at +F/+10, busy hard at +11, the code at
    // +44), machine check mode, dispatching disabled, the handler at CAT+0x40 started with
    // the task current (B0 its address, IAR its low halfword); in machine check mode the
    // check stop; RMCM (p.10-324) leaves the mode
    use super::{Halt, MachineCheckMode};
    let r = super::real;
    let mut f = machine("0dc4");
    f.c.cpu.cur = crate::system::test_tde(0x40000);
    f.c.cpu.disp_enabled = true;
    f.c.rw6(r(0x3A), VR | 0x6000).unwrap();
    f.c.rw6(r(0x42), VR | 0x7730).unwrap();
    f.c.cpu.b[0xC] = 0xFFFF;
    f.c.execute(0x0D, &hex("0dc4")).unwrap();
    assert_eq!(f.c.cpu.machine_check, MachineCheckMode::Handling);
    assert!(!f.c.cpu.disp_enabled);
    assert_eq!((f.c.cpu.b[0], f.c.cpu.iar), (VR | 0x7730, 0x7730));
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(0x40000), "the task stays current");
    assert_eq!(f.bytes(0x6002, 1), [0x23]);
    assert_eq!(f.bytes(0x600F, 3), [0xC4, 0x0D, 0x40]);
    assert_eq!(f.bytes(0x6044, 2), [0xFF, 0xFF]);
    // the handler's own TI: the check stop
    f.c.cpu.b[1] = 0x0110;
    assert!(matches!(f.c.execute(0x0D, &hex("0d14")), Err(Fault::Halt(Halt::Terminate { reg: 1, code: 0x0110 }))));
    // RMCM: the next TI is reported again
    f.c.execute(0x0D, &hex("0d02")).unwrap();
    assert_eq!(f.c.cpu.machine_check, MachineCheckMode::Normal);
    f.c.execute(0x0D, &hex("0d14")).unwrap();
    assert_eq!(f.bytes(0x6044, 2), [0x01, 0x10]);
    // no handler set up: the check stop
    let mut f = machine("0dc4");
    f.c.cpu.cur = crate::system::test_tde(0x40000);
    assert!(matches!(f.c.execute(0x0D, &hex("0dc4")), Err(Fault::Halt(Halt::Terminate { reg: 0xC, .. }))));
}

/// A fragment machine with a task: TDE at 40000 (exception mask byte +15 = `mask`), one
/// available CRE at 41000, the exception SVL (entry 0 of the SVL table at 50000) to 0800;
/// dispatching enabled.  The SACM operand at DATA+10: character `ch`, compare address `at`.
fn compare_machine(code: &str, mask: u8, ch: u8, at: u64) -> Frag {
    let mut f = machine(code);
    let (t, cre, tab) = (0x40000u64, 0x41000u64, 0x50000u64);
    let r = super::real;
    f.c.cpu.cur = crate::system::test_tde(t);
    f.c.cpu.disp_enabled = true;
    f.put(t + 0xC, &[0x08]);
    f.c.rw6(r(t + 0xE), VR | cre).unwrap();
    f.c.rw6(r(0x62), VR | tab).unwrap();
    f.c.rw6(r(0x6A), VR | 0x42000).unwrap();
    f.put(tab, &[0x00, 0x00, 0x08, 0x00]);
    f.put(t + 0x15, &[mask]);
    let mut op = vec![ch, 0];
    op.extend_from_slice(&at.to_be_bytes()[2..]);
    f.put(DATA + 0x10, &op);
    f
}

impl Frag {
    /// `n` instructions through the processor's own step (fetch, execute, exceptions).
    fn steps(&mut self, n: usize) {
        for _ in 0..n {
            self.c.step().unwrap();
        }
    }
    /// The CRE's IAR (+0C) and exception halfword (+74) after an exception SVL.
    fn cre(&self) -> (u16, u16) {
        let b = self.bytes(0x41000, 0x76);
        (u16::from_be_bytes([b[0xC], b[0xD]]), u16::from_be_bytes([b[0x74], b[0x75]]))
    }
}

#[test]
fn sacm_sets_the_compare_mode() {
    use super::compare::{AccessKind, CompareOn};
    // SC21-9037 p.10-347's example: SACM 024(B3),08 with 0000 12C4 1131 1522 at the operand:
    // address compare on I/O data at 12C411311522, CC 0; the address does not translate here,
    // so the facility keeps it virtual
    let mut f = machine("4b083024");
    f.c.cpu.b[3] = VR | DATA;
    f.put(DATA + 0x24, &hex("0000 12c4 1131 1522"));
    f.c.cpu.cc = Cc::new(2);
    f.run().unwrap();
    assert_eq!(f.c.cpu.cc.bits(), 0);
    let ac = f.c.cpu.compare.unwrap();
    assert_eq!((ac.on, ac.va.bits(), ac.real), (CompareOn::Access(AccessKind::Io), 0x12C4_1131_1522, None));
    // the operand off a fullword boundary: specification, suppressed (the mode unchanged)
    let mut f = machine("4b083026");
    f.c.cpu.b[3] = VR | DATA;
    f.c.cpu.cc = Cc::new(2);
    assert_eq!(f.run().unwrap_err().code, 0x18);
    assert_eq!((f.c.cpu.compare, f.c.cpu.cc.bits()), (None, 2));
    // the compare types of bits 12-15; bit 15 takes the character, bit 14 any store
    assert_eq!(CompareOn::of(0x0, 7), CompareOn::Access(AccessKind::Instruction));
    assert_eq!(CompareOn::of(0x4, 7), CompareOn::Access(AccessKind::Processor));
    assert_eq!(CompareOn::of(0xC, 7), CompareOn::Access(AccessKind::Any));
    assert_eq!(CompareOn::of(0xE, 7), CompareOn::Store);
    assert_eq!(CompareOn::of(0xF, 7), CompareOn::Character(7));
    // RACM resets it, CC 0
    let mut f = machine("4b083024 0d03");
    f.c.cpu.b[3] = VR | DATA;
    f.put(DATA + 0x24, &hex("0000 8000 0000 3000"));
    f.run().unwrap();
    assert_eq!((f.c.cpu.compare, f.c.cpu.cc.bits()), (None, 0));
}

#[test]
fn an_instruction_fetch_compare_is_taken_before_the_instruction() {
    // SACM 010(B2),00 on V=R 1008; LHRI 5,0001; LHRI 6,0002 at 1008.  Allowed (mask bit 9 on):
    // at 1008 the exception SVL, the LHRI not executed, the CRE's IAR at it, ILC 0, +74 = 1000
    let code = "4b002010 54500001 54600002";
    let mut f = compare_machine(code, 0x40, 0, VR | 0x1008);
    f.steps(3);
    assert_eq!((f.c.r(Reg::new(5)), f.c.r(Reg::new(6))), (1, 0));
    assert_eq!(f.c.cpu.iar, 0x0800, "in the exception handler");
    assert_eq!(f.cre(), (0x1008, 0x1000));
    assert_eq!(f.bytes(0x41000 + 0xA, 1)[0] & 0x07, 0, "ILC 0");
    // masked (bit 9 off): the processor sets the bit and the instruction completes
    let mut f = compare_machine(code, 0x00, 0, VR | 0x1008);
    f.steps(3);
    assert_eq!((f.c.r(Reg::new(6)), f.c.cpu.iar), (2, 0x100C));
    assert_eq!(f.bytes(0x40015, 1)[0], 0x40);
}

/// A timed task about to pass zero: `compare_machine`'s, its TDE timed and on the prime TDQ
/// (at 3000), the timer to pass zero in the first instruction.
fn timed_machine() -> Frag {
    use super::TaskTimer;
    let mut f = compare_machine("54500001 54600002 54700003", 0x00, 0, 0);
    let r = super::real;
    f.put(0x52, &(VR | 0x3000).to_be_bytes()[2..]);
    f.put(0x40008, &[0, 0, 0, 8]);
    f.put(0x4000C, &[0x0C]);
    f.c.enq_tde(r(0x3000), r(0x40000)).unwrap();
    f.c.cpu.clock.task = TaskTimer::running(0x10, f.c.cpu.clock.time);
    f.c.cpu.task_timer_above = true;
    f
}

/// The task interval timer passing zero while a timed task runs is the task interval timer
/// exception (SC21 p.5-17, 6-26): taken before the next instruction, which is nullified (the
/// CRE's IAR at it, ILC 0), CRE+74 bit 4 (0800).  LHRI 5,0001; LHRI 6,0002; LHRI 7,0003 with
/// a quantum of one instruction's time and a little more: the first two run, the third is not.
#[test]
fn the_task_interval_timer_passing_zero_is_taken_before_the_next_instruction() {
    use super::TaskTimer;
    let mut f = timed_machine();
    let quantum = super::TOD_US * super::INSN_US + 0x10;
    f.c.cpu.clock.task = TaskTimer::running(quantum, f.c.cpu.clock.time);
    f.steps(3);
    assert_eq!((f.c.r(Reg::new(5)), f.c.r(Reg::new(6)), f.c.r(Reg::new(7))), (1, 2, 0));
    assert_eq!(f.c.cpu.iar, 0x0800, "in the exception handler");
    assert_eq!(f.cre(), (0x1008, 0x0800));
    assert_eq!(f.bytes(0x41000 + 0xA, 1)[0] & 0x07, 0, "ILC 0");
    // once: the timer goes on below zero, and the handler's instructions run
    f.put(0x50800, &hex("54700007"));
    f.steps(1);
    assert_eq!((f.c.r(Reg::new(7)), f.c.cpu.iar), (7, 0x0804));
    assert_eq!(f.bytes(0x40098, 2), [0, 0], "nothing left in the TDE's exception code");
}

/// A quantum loaded below zero (a task that took the exception and was switched away before a
/// new quantum was set) does not pass zero: no exception, the instructions run.
#[test]
fn a_task_interval_timer_loaded_below_zero_raises_nothing() {
    use super::TaskTimer;
    let mut f = timed_machine();
    let now = f.c.cpu.clock.time;
    f.c.cpu.clock.task = TaskTimer::running((-0x1000i64) as u64, now);
    f.c.cpu.task_timer_above = f.c.cpu.clock.task.at_or_above_zero(now);
    f.steps(3);
    assert_eq!((f.c.r(Reg::new(7)), f.c.cpu.iar), (3, 0x100C));
}

/// The timer passes zero in an instruction after which the clock comparator's SENDC switches to
/// a task of higher priority: the exception stays pending in the first task's TDE (+98), through
/// a state saved and restored, and is taken when the task is dispatched again (SC21 p.5-16), once.
#[test]
fn a_task_interval_timer_exception_outlives_a_task_switch() {
    let r = super::real;
    let six = |x: u64| (VR | x).to_be_bytes()[2..].to_vec();
    let mut f = timed_machine();
    let (t, high, src) = (0x40000u64, 0x44000u64, 0x46000u64);
    // a task waiting on the SRC the clock comparator sends to
    f.put(0x82, &six(src));
    f.put(high + 8, &[0, 0, 0, 1]);
    f.put(high, &[0x01]); // to the prime TDQ
    f.put(high + 0x30, &[0x20, 0x00]);
    f.put(high + 0x32, &six(0));
    f.put(0x2000, &hex("54800008"));
    f.c.enq_tde(r(src), r(high)).unwrap();
    f.c.cpu.clock.clkcmp = Some(f.c.cpu.clock.tod() as u128 + 1);
    f.steps(1);
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(high), "the clock comparator's task runs");
    assert!(i64::from_be_bytes(f.bytes(t + 0x24, 8).try_into().unwrap()) < 0, "the residual is below zero");
    assert_eq!(f.bytes(t + 0x98, 2), [0x08, 0x00], "pending in the TDE");
    // the other task runs without it
    f.steps(1);
    assert_eq!((f.c.r(Reg::new(8)), f.c.cpu.iar), (8, 0x2004));
    // the first task again, and a restored state
    f.c.deq_tde(r(0x3000), r(high)).unwrap();
    f.c.dispatch("the other task waits").unwrap();
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(t));
    assert!(f.c.cpu.task_timer_owed, "the dispatcher found it");
    let state = f.c.state();
    f.c.cpu.task_timer_owed = false;
    f.c.restore(state).unwrap();
    f.steps(1);
    assert_eq!((f.c.r(Reg::new(6)), f.c.cpu.iar), (0, 0x0800), "taken before the next instruction");
    assert_eq!(f.cre(), (0x1004, 0x0800));
    assert_eq!(f.bytes(t + 0x98, 2), [0, 0]);
    // switched away and back below zero, the exception taken: not again
    f.c.enq_tde(r(0x3000), r(high)).unwrap();
    f.c.dispatch("preempt").unwrap();
    f.c.deq_tde(r(0x3000), r(high)).unwrap();
    f.c.dispatch("back").unwrap();
    f.put(0x50800, &hex("54700007"));
    f.steps(1);
    assert_eq!((f.c.r(Reg::new(7)), f.c.cpu.iar), (7, 0x0804));
}

/// With no CRE on the task's list and none on the ACQ the task waits on the ACQ, and takes the
/// task interval timer exception when it is dispatched with a CRE to take it with.
#[test]
fn a_task_interval_timer_exception_with_no_cre_comes_again() {
    use super::Halt;
    let r = super::real;
    let mut f = timed_machine();
    let (t, tdq, acq) = (0x40000u64, 0x3000u64, 0x42000u64);
    f.put(t + 0xC, &[0x04]); // no CRE chained
    f.steps(1);
    match f.c.step() {
        Ok(()) | Err(Fault::Halt(Halt::WaitForever)) => {}
        Err(e) => panic!("the exception with the ACQ empty: {e:?}"),
    }
    assert_eq!(f.c.tde_list(r(acq)).unwrap(), [r(t)], "the task waits on the ACQ");
    assert_eq!(f.bytes(t + 0x98, 2), [0x08, 0x00], "still pending");
    f.put(t + 0xC, &[0x0C]);
    f.c.deq_tde(r(acq), r(t)).unwrap();
    f.c.enq_tde(r(tdq), r(t)).unwrap();
    f.c.dispatch("a CRE returned").unwrap();
    f.steps(1);
    assert_eq!((f.c.r(Reg::new(6)), f.c.cpu.iar), (0, 0x0800));
    assert_eq!(f.cre(), (0x1004, 0x0800));
    assert_eq!(f.bytes(t + 0x98, 2), [0, 0]);
}

/// An address translation exception's R(C) is the span of the faulting access, however the
/// exception SVL finds its CRE.  STH 5,1FF(B1) with B1's page not in main store faults with a
/// span of 1 (the halfword ends in the next page).  The task has no CRE of its own,
/// so the SVL takes the ACQ's, a CRE the processor remembers a virtual name for that no longer
/// translates: asking whether the name still holds must not disturb the span.
#[test]
fn the_fault_span_survives_the_exception_svl_taking_a_cre() {
    let page = 0x0012_3400_0000u64;
    let mut f = machine("865011ff");
    let (t, acq, free, tab) = (0x40000u64, 0x42000u64, 0x43000u64, 0x50000u64);
    let r = super::real;
    f.c.cpu.cur = crate::system::test_tde(t);
    f.c.cpu.disp_enabled = true;
    f.c.rw6(r(0x62), VR | tab).unwrap();
    f.c.rw6(r(0x6A), VR | acq).unwrap();
    f.put(acq, &[0x08]);
    f.c.rw6(r(acq + 0xA), VR | free).unwrap();
    f.put(tab, &[0x00, 0x00, 0x08, 0x00]);
    // the ACQ's CRE was last named by a page that is no longer in main store
    f.c.cpu.msg_va.insert(free, 0xB001_2E00_0200);
    f.c.cpu.b[1] = page;
    f.steps(1);
    assert_eq!(f.c.cpu.iar, 0x0800, "the exception SVL was taken");
    assert_eq!(f.c.cpu.b[1], page + 0x1FF, "B(1) = the faulting address");
    assert_eq!(f.c.r(Reg::new(0xC)), 1, "R(C) = the pages past the faulting one");
}

/// An SVL whose implicit receive takes a monitored CRE (byte 1 nonzero) from the ACQ presents
/// the monitored-CRE exception, CRE byte X'74' bit 6 (SC21 p.6-5, 2-19, 6-10), on the AS/400 as
/// on the S/38.  An SVL0 is suspended (its IAR kept): the exception SVL presents the bit in the
/// CRE it received, which stayed on the task's list, and the handler's SVX resumes the SVL,
/// which finds that CRE without a second receive.
#[test]
fn an_svl_receiving_a_monitored_cre_presents_the_monitored_cre_exception() {
    let mut f = machine("3f01"); // SVL0 01
    let (t, acq, free, tab) = (0x40000u64, 0x42000u64, 0x43000u64, 0x50000u64);
    let r = super::real;
    f.c.cpu.cur = crate::system::test_tde(t);
    f.c.cpu.disp_enabled = true;
    f.c.rw6(r(0x62), VR | tab).unwrap();
    f.c.rw6(r(0x6A), VR | acq).unwrap();
    f.put(acq, &[0x08]);
    f.c.rw6(r(acq + 0xA), VR | free).unwrap();
    f.put(free, &[0x64, 0x01]); // the ACQ's low-water CRE: monitored
    f.put(tab, &[0x00, 0x00, 0x08, 0x00]); // entry 0, the exception handler, at 0x0800
    f.put(tab + 4, &[0x00, 0x20, 0x01, 0x00]); // entry 1, the routine, at 0x0100
    f.steps(1);
    assert_eq!(f.c.cpu.iar, 0x0800, "the exception SVL, not the routine");
    let cre = f.bytes(free, 0x76);
    assert_eq!(u16::from_be_bytes([cre[0x74], cre[0x75]]), 0x0200, "CRE+74: monitored CRE, no program exception");
    assert_eq!(u16::from_be_bytes([cre[0xC], cre[0xD]]), CODE, "the saved IAR is the suspended SVL");
    assert!(cre[8] & 0x80 != 0, "the CRE is in use by the exception");
    assert_eq!(f.c.ra6(r(t + 0xE)) & 0xFFFF_FFFF_FFFF, VR | free, "on the task's list");
    assert_eq!(f.bytes(acq, 1)[0] & 0x08, 0, "the ACQ gave its one CRE");
    // the handler clears the mark and returns: the SVL again
    f.put(free + 1, &[0x00]);
    f.c.execute(0x3E, &[0x3E, 0x00]).unwrap();
    assert_eq!(f.c.cpu.iar, CODE, "SVX resumes the suspended SVL");
    f.steps(1);
    assert_eq!(f.c.cpu.iar, 0x0100, "the SVL enters its routine with the CRE it already holds");
    assert_eq!(f.c.cpu.cur, crate::system::test_tde(t), "no wait on the empty ACQ");
}

/// An exception SVL whose implicit receive takes a monitored CRE records the monitored-CRE bit
/// beside its own exception code (SC21 p.6-10: presented concurrently).
#[test]
fn an_exception_svl_receiving_a_monitored_cre_records_the_bit_beside_the_code() {
    let page = 0x0012_3400_0000u64;
    let mut f = machine("865011ff"); // STH 5,1FF(B1), B1's page not in main store
    let (t, acq, free, tab) = (0x40000u64, 0x42000u64, 0x43000u64, 0x50000u64);
    let r = super::real;
    f.c.cpu.cur = crate::system::test_tde(t);
    f.c.cpu.disp_enabled = true;
    f.c.rw6(r(0x62), VR | tab).unwrap();
    f.c.rw6(r(0x6A), VR | acq).unwrap();
    f.put(acq, &[0x08]);
    f.c.rw6(r(acq + 0xA), VR | free).unwrap();
    f.put(free, &[0x64, 0x01]);
    f.put(tab, &[0x00, 0x00, 0x08, 0x00]);
    f.c.cpu.b[1] = page;
    f.steps(1);
    assert_eq!(f.c.cpu.iar, 0x0800, "the exception SVL was taken");
    let cre = f.bytes(free, 0x76);
    assert_eq!(u16::from_be_bytes([cre[0x74], cre[0x75]]), 0x0212, "CRE+74: monitored CRE (byte 0 bit 6) and the translation exception 12");
}

/// An SVL that finds no available CRE on the task's list and none on the ACQ puts the task in
/// a wait on the ACQ (SC21 ch.6; `svl` does so for the SVL instructions).  The exception SVL is
/// one: an instruction fetch from a page not in main store with the ACQ run dry leaves the task
/// waiting on the ACQ, its IAR at the faulting instruction, and the processor dispatches on
/// instead of a machine check.
#[test]
fn an_exception_svl_with_no_cre_waits_on_the_acq() {
    let page = 0x0012_3400_0000u64;
    let mut f = machine("865011ff");
    let (t, tdq, acq, tab) = (0x40000u64, 0x3000u64, 0x42000u64, 0x50000u64);
    let r = super::real;
    let six = |x: u64| (VR | x).to_be_bytes()[2..].to_vec();
    f.put(0x52, &six(tdq));
    f.put(t + 8, &[0, 0, 0, 8]);
    f.c.enq_tde(r(tdq), r(t)).unwrap();
    f.c.cpu.cur = crate::system::test_tde(t);
    f.c.cpu.disp_enabled = true;
    f.c.rw6(r(0x62), VR | tab).unwrap();
    f.c.rw6(r(0x6A), VR | acq).unwrap();
    // the ACQ at `acq`, nothing on it (descriptor bit 0x08 off: no message list)
    f.put(tab, &[0x00, 0x00, 0x08, 0x00]);
    // the next instruction's page is not in main store: an instruction-fetch fault
    f.c.cpu.b[0] = page;
    f.c.cpu.iar = 0x100;
    match f.c.step() {
        Ok(()) | Err(Fault::Halt(super::Halt::WaitForever)) => {}
        Err(e) => panic!("the fetch fault with the ACQ empty: {e:?}"),
    }
    assert_eq!(f.c.tde_list(r(acq)).unwrap(), [r(t)], "the task waits on the ACQ");
    assert!(f.c.tde_list(r(tdq)).unwrap().is_empty(), "and left the prime TDQ");
    assert_eq!(f.c.cpu.cur, None, "nothing else runs");
    let saved = f.bytes(t + 0x30, 2);
    assert_eq!(u16::from_be_bytes([saved[0], saved[1]]), 0x100, "its IAR is the faulting instruction's");
    assert_eq!(f.bytes(t + 0x2D, 1)[0] & 7, 0, "ILC 0");
}

/// In the wait state a look the bus asked for comes at its step at once, as a posted event
/// does: no instruction retires to bring the step, and the I/O it stands for is over long before
/// the next timer.
#[test]
fn the_wait_state_comes_to_the_bus_look_at_once() {
    let mut f = machine("0000");
    f.c.cpu.cur = None;
    f.c.cpu.disp_enabled = true;
    let at = f.c.cpu.steps + 100_000;
    f.c.cpu.bus_look = at;
    f.c.lap_one().unwrap();
    assert_eq!(f.c.cpu.steps, at, "the steps jump to the look");
    assert_eq!(f.c.cpu.bus_look, u64::MAX, "and the look was taken");
}

#[test]
fn a_page_crossing_move_reports_the_pages_past_the_faulting_one() {
    // MVC 000(32,B2),1F0(B1): the source runs from +1F0 over the page boundary, and its first
    // page is not in main store; the exception's span counts the page the move goes on into
    let page = 0x0012_3400_0000u64;
    let mut f = machine("cb1f200011f0");
    let (t, acq, free, tab) = (0x40000u64, 0x42000u64, 0x43000u64, 0x50000u64);
    let r = super::real;
    f.c.cpu.cur = crate::system::test_tde(t);
    f.c.cpu.disp_enabled = true;
    f.c.rw6(r(0x62), VR | tab).unwrap();
    f.c.rw6(r(0x6A), VR | acq).unwrap();
    f.put(acq, &[0x08]);
    f.c.rw6(r(acq + 0xA), VR | free).unwrap();
    f.put(tab, &[0x00, 0x00, 0x08, 0x00]);
    f.c.cpu.b[1] = page;
    f.c.cpu.b[2] = VR | DATA;
    f.steps(1);
    assert_eq!(f.c.cpu.iar, 0x0800, "the exception SVL was taken");
    assert_eq!(f.c.r(Reg::new(0xC)), 1, "R(C) = the pages past the faulting one, as a store of the same bytes gives");
}

#[test]
fn a_data_compare_is_taken_after_the_instruction() {
    // SACM 010(B2),02 (any store) on V=R DATA+42; LH 5,040(B2) (a fetch: no match); STH 5,040(B2)
    // covers the fullword: the store completes, then the exception, the CRE's IAR past the STH
    let code = "4b022010 84502040 86502040 54600002";
    let mut f = compare_machine(code, 0x00, 0, VR | (DATA + 0x42));
    f.put(DATA + 0x40, &[0x12, 0x34]);
    f.steps(2);
    assert_eq!((f.c.r(Reg::new(5)), f.c.cpu.iar), (0x1234, 0x1008), "a fetch does not match a store compare");
    f.c.cpu.b[5] = 0x5678;
    f.steps(1);
    assert_eq!(f.bytes(DATA + 0x40, 2), [0x56, 0x78]);
    assert_eq!(f.c.cpu.iar, 0x0800);
    assert_eq!(f.cre(), (0x100C, 0x1000));
    // a processor-data compare (01) on the fullword: the fetch matches
    let mut f = compare_machine("4b042010 84502040 54600002", 0x00, 0, VR | (DATA + 0x43));
    f.steps(2);
    assert_eq!(f.cre(), (0x1008, 0x1000));
    // an I/O compare (10): the processor's fetch does not match
    let mut f = compare_machine("4b082010 84502040 54600002", 0x00, 0, VR | (DATA + 0x43));
    f.steps(3);
    assert_eq!(f.c.r(Reg::new(6)), 2);
    // dispatching disabled: not recognized, the mask bit set
    let mut f = compare_machine("4b022010 86502040 54600002", 0x00, 0, VR | (DATA + 0x40));
    f.c.cpu.disp_enabled = false;
    f.steps(3);
    assert_eq!(f.c.r(Reg::new(6)), 2);
    assert_eq!(f.bytes(0x40015, 1)[0], 0x40);
    // after RACM the store does not match
    let mut f = compare_machine("4b022010 0d03 86502040 54600002", 0x00, 0, VR | (DATA + 0x40));
    f.steps(4);
    assert_eq!(f.c.r(Reg::new(6)), 2);
}

#[test]
fn a_character_compare_matches_the_character_stored() {
    // SACM 010(B2),01 with character 5A at V=R DATA+40; STH 5,040(B2) with 5A00: a match;
    // with 0000: none
    let code = "4b012010 86502040 54600002";
    let mut f = compare_machine(code, 0x00, 0x5A, VR | (DATA + 0x40));
    f.c.cpu.b[5] = 0x5A00;
    f.steps(2);
    assert_eq!(f.cre(), (0x1008, 0x1000));
    let mut f = compare_machine(code, 0x00, 0x5A, VR | (DATA + 0x40));
    f.steps(3);
    assert_eq!(f.c.r(Reg::new(6)), 2);
}

#[test]
fn a_virtual_compare_address_is_loaded_when_its_page_translates() {
    // the facility keeps an untranslated address and loads its frame at the first translation
    // of its page; IPDE of the frame purges it again
    use crate::address::VirtualAddress;
    let mut f = machine("0000");
    let va = VirtualAddress::new(0x0012_3400_0010);
    f.c.set_address_compare(va, super::compare::CompareOn::Store);
    assert_eq!(f.c.cpu.compare.unwrap().real, None);
    f.c.compare_translated(VirtualAddress::new(0x0012_3400_01F0), crate::address::Frame::new(0x6000 >> 9));
    assert_eq!(f.c.cpu.compare.unwrap().real, Some(super::real(0x6010)));
    f.c.compare_purged(crate::address::Frame::new(0x6000 >> 9));
    assert_eq!(f.c.cpu.compare.unwrap().real, None);
    assert_eq!(f.c.cpu.compare.unwrap().va, va);
}

/// A fragment machine whose current task (TDE 40000) has exception mask byte +15 `mask`.
fn float_machine(code: &str, mask: u8) -> Frag {
    let mut f = machine(code);
    f.c.cpu.cur = crate::system::test_tde(0x40000);
    f.put(0x40015, &[mask]);
    f
}

#[test]
fn sqr_of_a_negative_is_the_invalid_operand_exception() {
    // SQRLFR 1 (0E e0): F1 <- sqrt F1, CC by the result
    let run = |x: f64, mask: u8| {
        let mut f = float_machine("0e10", mask);
        f.c.cpu.f[1] = x.to_bits();
        f.c.cpu.cc = Cc::new(1);
        let r = f.run();
        (r.map_err(|a| a.code), f.c.cpu.f[1], f.c.cpu.cc.bits())
    };
    assert_eq!(run(6.25, 0), (Ok(()), 2.5f64.to_bits(), 2));
    // -0 gives -0; +infinity gives +infinity (SC21-9037 p.10-85)
    assert_eq!(run(-0.0, 0x02), (Ok(()), (-0.0f64).to_bits(), 0));
    assert_eq!(run(f64::INFINITY, 0x02), (Ok(()), f64::INFINITY.to_bits(), 2));
    // a negative, the exception allowed (TDE+15 bit 02): 42, suppressed, F1 and the CC kept
    assert_eq!(run(-4.0, 0x02), (Err(0x42), (-4.0f64).to_bits(), 1));
    assert_eq!(run(f64::NEG_INFINITY, 0x02), (Err(0x42), f64::NEG_INFINITY.to_bits(), 1));
    // masked: the masked not-a-number 7FF8.., completed, CC 3 (p.6-19)
    assert_eq!(run(-4.0, 0x00), (Ok(()), 0x7FF8_0000_0000_0000, 3));
    // an unmasked not-a-number operand: the exception; masked, the operand made masked
    let snan = f64::from_bits(0x7FF0_0000_0000_0001);
    assert_eq!(run(snan, 0x02), (Err(0x42), 0x7FF0_0000_0000_0001, 1));
    assert_eq!(run(snan, 0x00), (Ok(()), 0x7FF8_0000_0000_0001, 3));
    // a masked not-a-number passes through without an exception
    assert_eq!(run(f64::from_bits(0x7FF8_0000_0000_0005), 0x02), (Ok(()), 0x7FF8_0000_0000_0005, 3));
    // SQRSFR (0E e1) the same
    let mut f = float_machine("0e11", 0x02);
    f.c.cpu.f[1] = (-1.0f64).to_bits();
    assert_eq!(f.run().unwrap_err().code, 0x42);
}

#[test]
fn a_bad_packed_operand_of_a_float_conversion_is_the_data_exception() {
    // CVPDLF 040(B2),060(B2) (CE eB) and CVPDSF (AE eB) with R(F) = 0702: 7 digits, 2
    // fractional, 4 bytes
    let run = |code: &str, packed: &str| {
        let mut f = machine(code);
        f.c.cpu.b[0xF] = 0x0702;
        f.put(DATA + 0x40, &[0xEE; 8]);
        f.put(DATA + 0x60, &hex(packed));
        let r = f.run().map_err(|a| a.code);
        (r, f.bytes(DATA + 0x40, 8))
    };
    assert_eq!(run("ce0b20402060", "0000123c"), (Ok(()), 1.23f64.to_bits().to_be_bytes().to_vec()));
    assert_eq!(run("ce0b20402060", "0000123d"), (Ok(()), (-1.23f64).to_bits().to_be_bytes().to_vec()));
    // an invalid sign code, an invalid digit: 1E, suppressed, op1 unchanged (SC21-9037 p.10-136)
    assert_eq!(run("ce0b20402060", "00001237"), (Err(0x1E), vec![0xEE; 8]));
    assert_eq!(run("ce0b20402060", "00a0123c"), (Err(0x1E), vec![0xEE; 8]));
    assert_eq!(run("ae0b20402060", "00a0123c"), (Err(0x1E), vec![0xEE; 8]));
    // the leftmost digit of an even count is not checked: 6 digits, 0B0123 4C
    let mut f = machine("ce0b20402060");
    f.c.cpu.b[0xF] = 0x0600;
    f.put(DATA + 0x60, &hex("b012345c"));
    f.run().unwrap();
    assert_eq!(f.bytes(DATA + 0x40, 8), 12345f64.to_bits().to_be_bytes());
}

#[test]
fn unimplemented_forms_are_reported_and_system_forms_execute() {
    let not_impl = |code: &str| {
        let mut f = machine(code);
        let r = f.c.execute(f.c.cpu.mem.bytes[CODE as usize], &hex(code));
        assert!(matches!(r, Err(Fault::NotImpl(_))), "{code}");
    };
    not_impl("ff1100100020"); // not an instruction
    // STTOD (6D 05) is a system instruction: it executes here
    let mut f = machine("6d052000");
    f.run().unwrap();
}

#[test]
fn word_registers_and_branches() {
    // 1000 51 F,6,0010 (W(F) <- 0x10); 1004 51 F,2,0300 (<< 4); 1008 26 1,F (B1 += W(F));
    // 100A BAL R(E),@1010 ; 100E x'0000' (skipped) ; 1010 LHRI RF,0007 ; 1014 BCT RF,@1014
    let mut f = machine("51f60010 51f20300 261f 4fe01010 0000 54f00007 8ef01014");
    f.c.cpu.b[1] = VR | DATA;
    f.run().unwrap();
    assert_eq!(f.c.cpu.b[1], VR | (DATA + 0x100));
    assert_eq!(f.c.r(Reg::new(0xE)), 0x100E);
    assert_eq!(f.c.r(Reg::new(0xF)), 0);
}

#[test]
fn b1_e4_adds_an_i32_to_b_and_91_e3_ors_a_word() {
    // VLIC code: 1000 B1 44 0000 9000 (B4 += 0x9000); 1006 91 5,8,000(B2) (W5 <- [DATA]);
    // 100A 91 5,3,004(B2) (W5 |= [DATA+4]); 100E 91 5,9,008(B2) ([DATA+8] <- W5)
    // then: 1012 B1 76 0000 8110 (B7 <- B6 + 0x8110); 1018 B1 90 0000 0040 (B9 <- B0 + 0x40,
    // a code label; B9 so that W5, the low word of B5, keeps the OR's result)
    // and: 101E LHRI RE,0004 ; 1022 51 A,C,E000 (W(A) <<= R(E)) with W(A) = 3
    // and: 1026 91 5,F,00C(B2) (W5 -= [DATA+C] = 4, CC kept)
    let mut f = machine("b14400009000 91582000 91532004 91592008 b17600008110 b19000000040 54e00004 51ace000 915f200c");
    f.c.cpu.b[4] = VR | DATA;
    f.c.cpu.b[6] = VR | (DATA + 0x10);
    f.c.cpu.b[0xA] = 3;
    f.put(DATA, &[0x00, 0x00, 0x12, 0x34, 0x80, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 4]);
    f.run().unwrap();
    assert_eq!(f.c.cpu.b[4], VR | (DATA + 0x9000));
    assert_eq!(f.c.cpu.b[7], VR | (DATA + 0x10 + 0x8110));
    assert_eq!(f.c.cpu.b[9], VR | 0x40);
    assert_eq!(f.c.w(Reg::new(0xA)), 0x30);
    assert_eq!(f.c.w(Reg::new(5)), 0x8000_1230);
    assert_eq!(f.c.cpu.cc.bits(), 1);
    assert_eq!(f.bytes(DATA + 8, 4), [0x80, 0x00, 0x12, 0x34]);
}

/// What the processor does with one instruction on a scratch machine whose base registers all
/// point at mapped, zeroed, quadword-aligned storage: executes it (a program exception counts:
/// bad decimal data, a zero index...), waits (a receive on an empty queue), stops the run (a
/// halt, or a panic where the form needs a task around it), or does not implement it.
fn classify(bytes: &[u8]) -> &'static str {
    let mut m = vec![0u8; 1 << 20];
    m[0x1000..0x1000 + bytes.len()].copy_from_slice(bytes);
    m[0x10..0x14].copy_from_slice(&[0x9B, 0x5C, 0x80, 0x00]); // a subject for EX (D2(B0) = +0x10)
    let mut c = SysImpi::from_image(m, crate::system::test_hlic(0x80000, 0x100, 0x90000), NoBus);
    c.cpu.b = [VR | 0x8000; 16];
    c.cpu.b[0] = VR;
    c.cpu.iar = 0x1000 + bytes.len() as u16;
    c.cpu.ilc = bytes.len() as u8;
    c.cpu.cur = crate::system::test_tde(0x3000); // a (zeroed) TDE: the SVL, hold and stack forms need a task
    let op = bytes[0];
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.execute(op, bytes)));
    match r {
        Ok(Ok(())) | Ok(Err(Fault::Prog(_))) => "executes",
        Ok(Err(Fault::Nullify)) | Ok(Err(Fault::Suspend)) => "waits",
        Ok(Err(Fault::Halt(_))) => "halts",
        Ok(Err(Fault::NotImpl(_))) => "unknown",
        Err(_) => "needs a task",
    }
}

/// A page read in by the IOP is not referenced until the processor uses it: the IOP's store at
/// a real address translates nothing (SC21-9037-03 p.8-10: reference recording is done by the
/// processor as part of virtual address translation).  EPDE then takes the frame of a page read
/// in and never used at its first look (CC 1, off its hash chain; SC21 p.10-200); a page the
/// processor fetched from is referenced, so EPDE resets the bit (CC 0) and takes it at the
/// next look.
#[test]
fn a_page_in_leaves_the_frame_unreferenced_and_a_processor_fetch_references_it() {
    use super::bus::BusIo;
    use crate::address::{RealAddress, VirtualAddress};
    const PD: u64 = 0x10000;
    let (fr, page) = (0x2Au64, 0x0052_0B00_7800u64);
    // the frame on its page's hash chain, valid (+0x0D 80); EPDE's operand word at DATA = the
    // frame's real address; B3 = the page
    let chained = |code: &str| {
        let mut f = machine(code);
        f.put(0x1A, &PD.to_be_bytes()[2..]);
        let e = PD + 32 * fr;
        f.put(e + 8, &page.to_be_bytes()[2..]);
        f.put(e + 0x0D, &[0x80]);
        let he = u64::from(f.c.cpu.hlic.hash_entry(f.c.cpu.ht_hash(VirtualAddress::new(page))).bits());
        f.put(he + 1, &((fr << 9) as u32).to_be_bytes()[1..]);
        f.put(DATA, &((fr << 9) as u32).to_be_bytes());
        f.c.cpu.b[3] = page;
        // the page-in: the IOP fills the whole frame
        f.c.dma(RealAddress::new((fr << 9) as u32), &[0x5A; 512]);
        f
    };
    let on_chain = |f: &Frag| f.c.cpu.vat_lookup(VirtualAddress::new(page)).unwrap().1.is_some();
    // EPDE 000(B2): read in, never used -- taken at the first look
    let mut f = chained("83032000");
    f.run().unwrap();
    assert_eq!(f.c.cpu.cc.bits(), 1, "a page read in and not used: removed");
    assert!(!on_chain(&f), "the entry is off its hash chain");
    // MVC 010(B2),000(B3),L00 fetches from the page; then EPDE 000(B2) twice
    let mut f = chained("cb0020103000 83032000");
    f.run().unwrap();
    assert_eq!(f.bytes(DATA + 0x10, 1), [0x5A], "the fetch read the page in its frame");
    assert_eq!(f.c.cpu.cc.bits(), 0, "referenced by the fetch: the reference bit reset");
    assert!(on_chain(&f));
    f.c.execute(0x83, &hex("83032000")).unwrap();
    assert_eq!(f.c.cpu.cc.bits(), 1, "unreferenced at the next look: removed");
    assert!(!on_chain(&f));
}

#[test]
fn every_opcode_has_a_defined_outcome() {
    let groups = [
        0x0Du8, 0x0E, 0x51, 0x5A, 0x6D, 0x71, 0x79, 0x80, 0x83, 0x91, 0x9F, 0xAE, 0xBE, 0xCE,
    ];
    let mut by_class: std::collections::BTreeMap<&str, Vec<String>> = Default::default();
    let mut known = 0;
    for op in 0..=255u8 {
        let n = ilen(op);
        let mut forms: Vec<Vec<u8>> = Vec::new();
        if groups.contains(&op) {
            for e in 0..16u8 {
                let mut b = vec![op, 0x10 | e, 0x00, 0x10, 0x00, 0x20];
                b.truncate(n);
                forms.push(b);
            }
        } else if op == 0xA1 {
            for (r, e) in [(0u8, 0u8), (0, 1), (0, 2), (1, 0xD), (1, 0xF), (0, 3)] {
                forms.push(vec![op, (r << 4) | e, 0x00, 0x10, 0x00, 0x02]);
            }
        } else {
            let mut b = vec![op, 0x11, 0x00, 0x10, 0x00, 0x20];
            b.truncate(n);
            forms.push(b);
        }
        for b in forms {
            let i = decode(&b, 0).unwrap();
            if i.known() {
                known += 1;
            }
            let label = match i.name() {
                Some(nm) => format!(
                    "{:02X}{} {}",
                    op,
                    if groups.contains(&op) || op == 0xA1 {
                        format!("/{:02X}", b[1])
                    } else {
                        String::new()
                    },
                    nm.mnemonic
                ),
                None => b.iter().map(|x| format!("{x:02X}")).collect::<String>(),
            };
            by_class.entry(classify(&b)).or_default().push(label);
        }
    }
    for (c, v) in &by_class {
        eprintln!("{c}: {}", v.len());
        if *c != "unknown" {
            eprintln!("    {}", v.join(", "));
        }
    }
    eprintln!("decoded with an assigned meaning: {known}");
    // every assigned opcode must have a defined outcome; nothing assigned may be 'unknown' --
    // except the AS/400 forms implemented only in the shape the licensed internal code uses,
    // which the probe's operands do not take: A9 SCANR (a zero second operand; the probe's is
    // 0020), 70 CALWR (a zero displacement), 82 CAA, EE (the trace hooks' shapes).  Each stops
    // a run that meets it as UNIMPLEMENTED, which is the place to implement it.
    let unimplemented = ["70 CALWR", "82 CAA", "A9 SCANR", "EE EE"];
    let mut bad = Vec::new();
    for op in 0..=255u8 {
        let d = opdef(op);
        if matches!(d.status, Status::Documented | Status::Undocumented)
            && !d.extended
        {
            let mut b = vec![op, 0x11, 0x00, 0x10, 0x00, 0x20];
            b.truncate(ilen(op));
            if classify(&b) == "unknown" {
                bad.push(format!("{op:02X} {}", d.name));
            }
        }
    }
    assert_eq!(bad, unimplemented, "assigned but not implemented");
}

/// A test-only GHRF (hold 0) that meets another task's hold: exception 36, nullified, and B1
/// loaded with the conflicting record as on any conflict (SC21-9037-03 p.10-233, Conflicts) --
/// the VMC's handler reads the saved B1 to tell a seize conflict (the record's +B low bits 03)
/// from a lock conflict.  The AS/400 layout: B(D) the hold hash table, B(E) the AHR field.
#[test]
fn a_test_only_ghrf_conflict_loads_b1_with_the_conflicting_record() {
    use crate::system::HoldLayout;
    let obj: u64 = 0x0002_0700_0000;
    let (hht, ahrf, hr, ahr, hrb) = (0x10000u64, 0x20000u64, 0x40000u64, 0x40100u64, 0x50000u64);
    let mut m = vec![0u8; 1 << 20];
    // the HHT entry (4 bytes, the first record's offset in bytes 1..3)
    let entry = HoldLayout::V3.slot_entry(crate::address::VirtualAddress::new(VR | hht), obj).bits() & REAL;
    m[entry as usize + 1..entry as usize + 4].copy_from_slice(&[0x04, 0x00, 0x00]);
    // the AHR field (+2..7 the first available record), that record not a V2 chain
    m[ahrf as usize + 2..ahrf as usize + 8].copy_from_slice(&(VR | ahr).to_be_bytes()[2..]);
    m[ahr as usize + 8..ahr as usize + 11].copy_from_slice(&[0x04, 0x02, 0x02]);
    // the record: QSYS, TDE id 0999, end of chain, hold 0x0B (an exclusive seize's)
    let r = hr as usize;
    m[r..r + 6].copy_from_slice(&obj.to_be_bytes()[2..]);
    m[r + 6..r + 8].copy_from_slice(&[0x09, 0x99]);
    m[r + 0xA] = 0x02;
    m[r + 0xB] = 0x0B;
    // the request: test 0058 (LSUP's), hold 0
    m[hrb as usize..hrb as usize + 4].copy_from_slice(&[0x00, 0x58, 0x00, 0x00]);
    let code = hex("46BC9000"); // GHRF B,C,000(B9)
    m[0x1000..0x1004].copy_from_slice(&code);
    let mut c = SysImpi::from_image(m, crate::system::test_hlic(0x80000, 0x100, 0x90000), NoBus);
    c.cpu.b = [VR | 0x8000; 16];
    c.cpu.b[0] = VR;
    c.cpu.b[0xB] = VR | 0x1234; // whatever B1 held before
    c.cpu.b[0xC] = obj;
    c.cpu.b[0x9] = VR | hrb;
    c.cpu.b[0xD] = VR | hht;
    c.cpu.b[0xE] = VR | ahrf;
    c.cpu.iar = 0x1004;
    c.cpu.ilc = 4;
    c.cpu.cur = crate::system::test_tde(0x3000); // TDE id 0000: another task than 0999
    match c.execute(0x46, &code) {
        Err(Fault::Prog(Access { code: 0x36, .. })) => {}
        other => panic!("a chain conflict (36) expected, got {other:?}"),
    }
    assert_eq!(c.cpu.b[0xB], VR | hr, "B1 = the conflicting record, the request's hold 0 notwithstanding");
}

/// A send that empties an SRC's wait list leaves its first-TDE address (+2..+7) zeros, and so does
/// a dequeue that empties a TDQ.  The licensed internal code releases a lock by copying that
/// address into an SRC of its own and sending to it when the address is not zeros; a stale
/// address woke the TDE it named, a task that had ended (opcode 00 past #PMDPROF's ETD).
#[test]
fn an_emptied_wait_list_names_no_tde() {
    let r = super::real;
    // the SENDMW machine's shape: A (4000) current on the prime TDQ (3000), B (4400) waiting on
    // the SRC at 5000 (count 0, limit 1); SENDC 000(B5),00 makes B ready
    let mut f = sendmw_machine(0x5400);
    f.c.deq_tde(r(0x5000), r(0x4400)).unwrap();
    f.put(0x5000, &[0x80, 0x00]);
    f.put(0x5008, &[0, 0, 0, 1]);
    f.c.enq_tde(r(0x5000), r(0x4400)).unwrap();
    assert_eq!(f.bytes(0x5002, 6), (VR | 0x4400).to_be_bytes()[2..], "B is the SRC's first TDE");
    f.c.execute(0x66, &hex("66005000")).unwrap();
    assert_eq!(f.c.tde_list(r(0x3000)).unwrap(), [r(0x4000), r(0x4400)], "B is ready");
    assert_eq!(f.bytes(0x5000, 1)[0] & 0x10, 0, "no TDE waits (descriptor bit 3)");
    assert_eq!(f.bytes(0x5002, 6), [0; 6], "and the first-TDE address says so");
    // a TDQ emptied by a dequeue
    f.c.deq_tde(r(0x3000), r(0x4000)).unwrap();
    f.c.deq_tde(r(0x3000), r(0x4400)).unwrap();
    assert_eq!(f.bytes(0x3002, 6), [0; 6], "an empty TDQ names no TDE");
}

/// Issue 198, the mechanism in a fragment: a task whose only CRE (P, in use) is first on its
/// chain runs SVL0 9F (a routine that is a bare SVX) and then SVX, the return P was saved for.
/// The ACQ holds a monitored CRE M and a CRE Y.  SVL0 9F receives M, chains it and presents the
/// monitored-CRE exception; the exception SVL saves into the available CRE before the first in
/// use; the handler (SVX) resumes the SVL, which saves into an available CRE, and its routine's
/// SVX returns.  The final SVX must restore P whatever status M carried on the ACQ.
fn monitored_cre_machine(m_status: u32) -> Frag {
    let mut f = machine("3f9f 3e00");
    let (t, p, acq, m, y, tab) = (0x40000u64, 0x41000u64, 0x42000u64, 0x43000u64, 0x43080u64, 0x50000u64);
    let r = super::real;
    f.c.cpu.cur = crate::system::test_tde(t);
    f.c.cpu.disp_enabled = true;
    f.put(t + 0xC, &[0x08]);
    f.put(t + 0xD, &[0x04]); // keep up to 4 available CREs: nothing goes back to the ACQ
    f.c.rw6(r(t + 0xE), VR | p).unwrap();
    // P: in use, saved B0 only (first 0, count 1), IAR 1111, the last CRE on the chain
    f.put(p, &[0x64, 0x00]);
    f.put(p + 8, &[0x80, 0x00, 0x00, 0x02, 0x11, 0x11]);
    f.c.rw6(r(p + 0xE), VR).unwrap();
    // the ACQ: M (monitored), then Y
    f.c.rw6(r(0x62), VR | tab).unwrap();
    f.c.rw6(r(0x6A), VR | acq).unwrap();
    f.put(acq, &[0x08]);
    f.c.rw6(r(acq + 0xA), VR | m).unwrap();
    f.put(m, &[0x6C, 0x01]);
    f.c.rw6(r(m + 2), VR | y).unwrap();
    f.put(m + 8, &m_status.to_be_bytes());
    f.put(m + 0xC, &[0x6A, 0x5C]); // a stale save: IAR 6A5C, B0 a segment that is not there
    f.c.rw6(r(m + 0xE), 0xA005_6400_0000).unwrap();
    f.put(y, &[0x64, 0x00]);
    // the SVL table: entry 0 (exception) -> 0800, entry 9F (saves E, F, 0) -> 0900
    f.put(tab, &[0x00, 0x00, 0x08, 0x00]);
    f.put(tab + 4 * 0x9F, &[0xE2, 0x20, 0x09, 0x00]);
    // the routines run in the table's segment (B0 <- its SID | the entry's offset)
    f.put(tab + 0x0800, &hex("3e00")); // the exception handler: SVX (resume the SVL)
    f.put(tab + 0x0900, &hex("3e00")); // SVL 9F's routine: SVX
    f
}

#[test]
fn the_return_after_a_monitored_cre_exception_restores_the_callers_cre() {
    for m_status in [0x0000_0000u32, 0x00E2_0208, 0x80E2_0208, 0x8800_0000] {
        let mut f = monitored_cre_machine(m_status);
        // SVL0 9F (exception), handler SVX, SVL0 9F again, its SVX, the return SVX
        f.steps(5);
        assert_eq!(
            (f.c.cpu.iar, f.c.cpu.b[0]),
            (0x1111, VR),
            "M's status on the ACQ {m_status:08X}: the return must restore P (IAR 1111, B0 {VR:012X})"
        );
    }
}
