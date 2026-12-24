use crate::cpu::flag::*;
use crate::cpu::{Bus, BusError, Cpu, Stop};
use crate::decode::{decode, Size, Text};

/// 64 KB of storage; an access above it is a bus error.
struct Ram(Vec<u8>);

impl Bus for Ram {
    fn read(&mut self, a: u32, size: Size) -> Result<u32, BusError> {
        let a = a as usize;
        let b = self.0.get(a..a + size.bytes() as usize).ok_or(BusError)?;
        Ok(b.iter().fold(0, |v, &x| v << 8 | u32::from(x)))
    }
    fn write(&mut self, a: u32, size: Size, v: u32) -> Result<(), BusError> {
        let a = a as usize;
        let n = size.bytes() as usize;
        let b = self.0.get_mut(a..a + n).ok_or(BusError)?;
        b.copy_from_slice(&v.to_be_bytes()[4 - n..]);
        Ok(())
    }
}

const CODE: u32 = 0x1000;
const STACK: u32 = 0x8000;

fn machine(code: &[u16]) -> (Cpu, Ram) {
    let mut ram = Ram(vec![0; 0x10000]);
    for (n, w) in code.iter().enumerate() {
        ram.write(CODE + 2 * n as u32, Size::Word, u32::from(*w))
            .unwrap();
    }
    // Every vector to 0x0400 + 4n, so a test can tell which was taken.
    for n in 2..64u32 {
        ram.write(4 * n, Size::Long, 0x400 + 4 * n).unwrap();
    }
    ram.write(0, Size::Long, STACK).unwrap();
    ram.write(4, Size::Long, CODE).unwrap();
    let mut c = Cpu::new();
    c.reset(&mut ram).unwrap();
    c.set_sr(S);
    (c, ram)
}

/// `code` at 0x1000 in supervisor state, `n` instructions.
fn run(code: &[u16], n: usize) -> (Cpu, Ram) {
    let (mut c, mut ram) = machine(code);
    for _ in 0..n {
        c.step(&mut ram).unwrap();
    }
    (c, ram)
}

fn dis(code: &[u16]) -> String {
    let i = decode(0x1000, |a| {
        code.get((a as usize - 0x1000) / 2).copied().unwrap_or(0)
    });
    assert_eq!(i.len as usize, code.len() * 2, "{code:04x?}");
    Text(&i).to_string()
}

fn ccr(c: &Cpu) -> u16 {
    c.sr & 0x1F
}

#[test]
fn text_of_the_common_forms() {
    assert_eq!(dis(&[0x4EF9, 0x00C0, 0x059C]), "jmp ($c0059c).l");
    assert_eq!(
        dis(&[0x23FC, 0x8C38, 0x0000, 0x00DC, 0x2000]),
        "move.l #$8c380000,($dc2000).l"
    );
    assert_eq!(dis(&[0x48E7, 0xFFFE]), "movem.l d0-d7/a0-a6,-(a7)");
    assert_eq!(dis(&[0x4CDF, 0x0030]), "movem.l (a7)+,d4-d5");
    assert_eq!(dis(&[0x4E56, 0xFFF4]), "link a6,#-$c");
    assert_eq!(dis(&[0x7080]), "moveq #-$80,d0");
    assert_eq!(dis(&[0x6100, 0x0010]), "bsr $1012");
    assert_eq!(dis(&[0x66FE]), "bne $1000");
    assert_eq!(
        dis(&[0x51CE, 0xFFFC]),
        "dbf d6,$0ffe".replace("$0ffe", "$ffe")
    );
    assert_eq!(dis(&[0x0839, 0x0002, 0x0000, 0x1052]), "btst #$2,($1052).l");
    assert_eq!(dis(&[0x2F48, 0x003C]), "move.l a0,$3c(a7)");
    assert_eq!(
        dis(&[0x21FC, 0x0000, 0x8000, 0x105C]),
        "move.l #$8000,($105c).w"
    );
    assert_eq!(dis(&[0x41FA, 0x0010]), "lea $1012(pc),a0");
    assert_eq!(dis(&[0x1230, 0x1804]), "move.b $4(a0,d1.l),d1");
    assert_eq!(dis(&[0xE589]), "lsl.l #2,d1");
    assert_eq!(dis(&[0xE0A8]), "lsr.l d0,d0");
    assert_eq!(dis(&[0x4E4D]), "trap #13");
    assert_eq!(dis(&[0x46FC, 0x2000]), "move.w #$2000,sr");
    assert_eq!(dis(&[0x007C, 0x0700]), "ori.w #$700,sr");
    assert_eq!(dis(&[0x4E68]), "move.l usp,a0");
    assert_eq!(dis(&[0xC141]), "exg d0,d1");
    assert_eq!(dis(&[0xB308]), "cmpm.b (a0)+,(a1)+");
    assert_eq!(dis(&[0x0188, 0x0004]), "movep.w d0,$4(a0)");
}

#[test]
fn later_processors_instructions_are_illegal() {
    // EXTB.L, MOVEC, LINK.L, a long multiply, a scaled index, RTD, a bit field.
    for code in [
        [0x49C0, 0],
        [0x4E7B, 0x0801],
        [0x480E, 0],
        [0x4C00, 0x0000],
        [0x2030, 0x0400],
        [0x4E74, 0x0004],
        [0xE9C0, 0x0008],
    ] {
        let i = decode(0, |a| code[(a / 2) as usize % 2]);
        assert_eq!((i.op, i.len), (crate::Op::Illegal, 2), "{code:04x?}");
    }
    assert_eq!(decode(0, |_| 0xA123).op, crate::Op::LineA);
    assert_eq!(decode(0, |_| 0xF200).op, crate::Op::LineF);
}

#[test]
fn add_and_subtract_flags() {
    // move.l #$7fffffff,d0 ; addq.l #1,d0
    let (c, _) = run(&[0x203C, 0x7FFF, 0xFFFF, 0x5280], 2);
    assert_eq!((c.d[0], ccr(&c)), (0x8000_0000, N | V));
    // moveq #-1,d0 ; addq.b #1,d0: the byte wraps, the rest of the register stays
    let (c, _) = run(&[0x70FF, 0x5200], 2);
    assert_eq!((c.d[0], ccr(&c)), (0xFFFF_FF00, Z | C | X));
    // moveq #0,d0 ; subq.w #1,d0
    let (c, _) = run(&[0x7000, 0x5340], 2);
    assert_eq!((c.d[0], ccr(&c)), (0x0000_FFFF, N | C | X));
    // moveq #5,d0 ; cmpi.b #5,d0: X is not touched by a compare
    let (c, _) = run(&[0x7005, 0x003C, 0x0010, 0x0C00, 0x0005], 3);
    assert_eq!(ccr(&c), Z | X);
    // moveq #1,d0 ; cmp.l #2,d0 -> borrow, negative
    let (c, _) = run(&[0x7001, 0xB0BC, 0x0000, 0x0002], 2);
    assert_eq!(ccr(&c), N | C);
    // move.w #$8000,d0 ; neg.w d0 -> overflow
    let (c, _) = run(&[0x303C, 0x8000, 0x4440], 2);
    assert_eq!((c.d[0] & 0xFFFF, ccr(&c)), (0x8000, N | V | C | X));
}

#[test]
fn extended_arithmetic_keeps_zero_only_while_zero() {
    // d0:d1 = 0x00000001_ffffffff plus d2:d3 = 0x00000000_00000001: add.l d3,d1 ; addx.l d2,d0
    let (mut c, mut ram) = machine(&[0xD283, 0xD182]);
    c.d[..4].copy_from_slice(&[1, 0xFFFF_FFFF, 0, 1]);
    c.step(&mut ram).unwrap();
    assert_eq!(ccr(&c), Z | C | X);
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], c.d[1], ccr(&c)), (2, 0, 0));
    // 0 + 0 + X(0) with Z set before stays Z; with Z clear before stays clear.
    let (mut c, mut ram) = machine(&[0xD182, 0xD182]);
    c.sr |= Z;
    c.step(&mut ram).unwrap();
    assert_eq!(ccr(&c), Z);
    c.sr &= !Z;
    c.step(&mut ram).unwrap();
    assert_eq!(ccr(&c), 0);
}

#[test]
fn address_registers_take_no_flags_and_extend_words() {
    // movea.w #$8000,a0 ; adda.w #$ffff,a0 ; subq.w #1,a0 ; cmpa.l #$ffff7ffe,a0
    let (c, _) = run(&[0x307C, 0x8000, 0xD0FC, 0xFFFF, 0x5348], 3);
    assert_eq!((c.a[0], ccr(&c)), (0xFFFF_7FFE, 0));
    let (c, _) = run(&[0x307C, 0x8000, 0xB1FC, 0xFFFF, 0x8000], 2);
    assert_eq!(ccr(&c), Z);
}

#[test]
fn shifts_and_rotates() {
    // move.w #$8001,d0 ; asl.w #1,d0: the sign changed, so V
    let (c, _) = run(&[0x303C, 0x8001, 0xE340], 2);
    assert_eq!((c.d[0] & 0xFFFF, ccr(&c)), (2, V | C | X));
    // asr.w #1 keeps the sign
    let (c, _) = run(&[0x303C, 0x8001, 0xE240], 2);
    assert_eq!((c.d[0] & 0xFFFF, ccr(&c)), (0xC000, N | C | X));
    // lsr.l by a register count of 32 empties the register, C from the last bit out
    let (mut c, mut ram) = machine(&[0xE2A8]);
    c.d[0] = 0x8000_0000;
    c.d[1] = 32;
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], ccr(&c)), (0, Z | C | X));
    // a count of zero: nothing moves, C cleared, X kept
    let (mut c, mut ram) = machine(&[0xE2A8]);
    c.d[0] = 5;
    c.sr |= X | C;
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], ccr(&c)), (5, X));
    // rol.b #1 does not touch X; roxl.b #1 goes through it
    let (mut c, mut ram) = machine(&[0xE318, 0xE310]);
    c.d[0] = 0x80;
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], ccr(&c)), (1, C));
    c.sr |= X;
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], ccr(&c)), (3, 0));
    // the storage form shifts a word by one: lsl.w (a0)
    let (mut c, mut ram) = machine(&[0xE3D0]);
    c.a[0] = 0x2000;
    ram.write(0x2000, Size::Word, 0xC000).unwrap();
    c.step(&mut ram).unwrap();
    assert_eq!(
        (ram.read(0x2000, Size::Word).unwrap(), ccr(&c)),
        (0x8000, N | C | X)
    );
}

#[test]
fn multiply_and_divide() {
    // mulu.w #$ffff,d0 with d0 = $ffff ; muls the same
    let (mut c, mut ram) = machine(&[0xC0FC, 0xFFFF, 0xC3FC, 0xFFFF]);
    c.d[0] = 0xFFFF;
    c.d[1] = 0xFFFF;
    c.step(&mut ram).unwrap();
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], c.d[1]), (0xFFFE_0001, 1));
    // divu.w #10,d0: 12345 = 1234 r 5
    let (mut c, mut ram) = machine(&[0x80FC, 0x000A]);
    c.d[0] = 12345;
    c.step(&mut ram).unwrap();
    assert_eq!(c.d[0], 5 << 16 | 1234);
    // divs.w #-10,d0 with -12345: quotient 1234, remainder -5 (the dividend's sign)
    let (mut c, mut ram) = machine(&[0x81FC, 0xFFF6]);
    c.d[0] = -12345i32 as u32;
    c.step(&mut ram).unwrap();
    assert_eq!(c.d[0], 0xFFFB_0000 | 1234);
    // a quotient that does not fit leaves the register and sets V
    let (mut c, mut ram) = machine(&[0x80FC, 0x0001]);
    c.d[0] = 0x0001_0000;
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], ccr(&c) & V), (0x0001_0000, V));
    // divide by zero: vector 5, the next instruction's address stacked
    let (mut c, mut ram) = machine(&[0x80FC, 0x0000]);
    c.step(&mut ram).unwrap();
    assert_eq!(c.pc, 0x400 + 20);
    assert_eq!(ram.read(c.a[7] + 2, Size::Long).unwrap(), CODE + 4);
}

#[test]
fn packed_decimal() {
    // abcd d1,d0: 19 + 28 = 47; 99 + 01 = 00 carry
    let (mut c, mut ram) = machine(&[0xC101, 0xC101]);
    c.d[0] = 0x19;
    c.d[1] = 0x28;
    c.sr |= Z;
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], ccr(&c)), (0x47, 0));
    c.d[0] = 0x99;
    c.d[1] = 0x01;
    c.sr |= Z;
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], ccr(&c)), (0x00, Z | C | X));
    // sbcd d1,d0: 42 - 17 = 25; nbcd d0: 0 - 25 = 75 borrow
    let (mut c, mut ram) = machine(&[0x8101, 0x4800]);
    c.d[0] = 0x42;
    c.d[1] = 0x17;
    c.step(&mut ram).unwrap();
    assert_eq!(c.d[0], 0x25);
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], ccr(&c) & (C | X)), (0x75, C | X));
}

#[test]
fn movem_both_ways() {
    // movem.l d0-d1/a0,-(a7) ; movem.l (a7)+,d2-d3/a1 ; movem.w (a2),d4/a3
    let (mut c, mut ram) = machine(&[0x48E7, 0xC080, 0x4CDF, 0x020C, 0x4C92, 0x0810]);
    c.d[0] = 0x1111_1111;
    c.d[1] = 0x2222_2222;
    c.a[0] = 0x3333_3333;
    c.a[2] = 0x2000;
    ram.write(0x2000, Size::Long, 0x8001_7FFF).unwrap();
    c.step(&mut ram).unwrap();
    assert_eq!(c.a[7], STACK - 12);
    assert_eq!(ram.read(STACK - 12, Size::Long).unwrap(), 0x1111_1111);
    assert_eq!(ram.read(STACK - 4, Size::Long).unwrap(), 0x3333_3333);
    c.step(&mut ram).unwrap();
    assert_eq!(
        (c.d[2], c.d[3], c.a[1], c.a[7]),
        (0x1111_1111, 0x2222_2222, 0x3333_3333, STACK)
    );
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[4], c.a[3]), (0xFFFF_8001, 0x7FFF));
    // The stack pointer in its own list is stored as it was before the instruction.
    let (mut c, mut ram) = machine(&[0x48E7, 0x0001]);
    c.step(&mut ram).unwrap();
    assert_eq!(ram.read(STACK - 4, Size::Long).unwrap(), STACK);
}

#[test]
fn stack_frames_calls_and_bytes_on_the_stack() {
    // link a6,#-8 ; unlk a6 ; move.b d0,-(a7) (the stack pointer steps by two)
    let (mut c, mut ram) = machine(&[0x4E56, 0xFFF8, 0x4E5E, 0x1F00]);
    c.a[6] = 0xAAAA_0000;
    c.step(&mut ram).unwrap();
    assert_eq!((c.a[6], c.a[7]), (STACK - 4, STACK - 12));
    c.step(&mut ram).unwrap();
    assert_eq!((c.a[6], c.a[7]), (0xAAAA_0000, STACK));
    c.step(&mut ram).unwrap();
    assert_eq!(c.a[7], STACK - 2);
    // bsr.s +4 ; (skipped) ; rts
    let (c, _) = run(&[0x6102, 0x4E71, 0x4E75], 2);
    assert_eq!((c.pc, c.a[7]), (CODE + 2, STACK));
    // pea (a0) ; jsr 2(a0) with a0 = 0x1000 lands on the jsr's own second word... use lea/jmp
    let (mut c, mut ram) = machine(&[0x4850, 0x4EE8, 0x0010]);
    c.a[0] = 0x3000;
    c.step(&mut ram).unwrap();
    c.step(&mut ram).unwrap();
    assert_eq!(
        (ram.read(STACK - 4, Size::Long).unwrap(), c.pc),
        (0x3000, 0x3010)
    );
}

#[test]
fn loops_conditions_and_bits() {
    // moveq #3,d0 ; addq.l #1,d1 ; dbf d0,-4  -> the body runs four times, d0.w ends -1
    let (c, _) = run(&[0x7003, 0x5281, 0x51C8, 0xFFFC], 9);
    assert_eq!((c.d[1], c.d[0], c.pc), (4, 0xFFFF, CODE + 8));
    // moveq #-1,d0 ; slt d1 ; sge d2
    let (c, _) = run(&[0x70FF, 0x5DC1, 0x5CC2], 3);
    assert_eq!((c.d[1], c.d[2]), (0xFF, 0));
    // bset #35,d0 (a register takes the number modulo 32) ; btst #3,d0 ; bclr d1,(a0) (storage modulo 8)
    let (mut c, mut ram) = machine(&[0x08C0, 0x0023, 0x0800, 0x0003, 0x0390]);
    c.d[1] = 9;
    c.a[0] = 0x2000;
    ram.write(0x2000, Size::Byte, 0xFF).unwrap();
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], ccr(&c) & Z), (8, Z));
    c.step(&mut ram).unwrap();
    assert_eq!(ccr(&c) & Z, 0);
    c.step(&mut ram).unwrap();
    assert_eq!(ram.read(0x2000, Size::Byte).unwrap(), 0xFD);
    // tas (a0): flags from the byte, then bit 7 set
    let (mut c, mut ram) = machine(&[0x4AD0]);
    c.a[0] = 0x2000;
    c.step(&mut ram).unwrap();
    assert_eq!((ram.read(0x2000, Size::Byte).unwrap(), ccr(&c)), (0x80, Z));
}

#[test]
fn movep_ext_swap_exg() {
    // movep.l d0,0(a0) ; movep.w 0(a0),d1
    let (mut c, mut ram) = machine(&[0x01C8, 0x0000, 0x0308, 0x0000]);
    c.d[0] = 0x1234_5678;
    c.a[0] = 0x2000;
    c.step(&mut ram).unwrap();
    assert_eq!(ram.read(0x2000, Size::Long).unwrap(), 0x1200_3400);
    assert_eq!(ram.read(0x2004, Size::Long).unwrap(), 0x5600_7800);
    c.step(&mut ram).unwrap();
    assert_eq!(c.d[1], 0x1234);
    // ext.w, ext.l, swap, exg d0,a0
    let (mut c, mut ram) = machine(&[0x4880, 0x48C0, 0x4840, 0xC188]);
    c.d[0] = 0x0000_0080;
    c.a[0] = 7;
    c.step(&mut ram).unwrap();
    assert_eq!(c.d[0], 0x0000_FF80);
    c.step(&mut ram).unwrap();
    assert_eq!(c.d[0], 0xFFFF_FF80);
    c.step(&mut ram).unwrap();
    assert_eq!(c.d[0], 0xFF80_FFFF);
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], c.a[0]), (7, 0xFF80_FFFF));
}

#[test]
fn traps_stack_six_bytes_and_rte_returns() {
    // trap #13 at 0x1000; its handler at vector 45 is an rte we plant.
    let (mut c, mut ram) = machine(&[0x4E4D, 0x4E71]);
    let handler = 0x400 + 4 * 45;
    ram.write(handler, Size::Word, 0x4E73).unwrap();
    c.set_sr(0x001F); // user state, every condition code set
    c.a[7] = 0x6000;
    c.step(&mut ram).unwrap();
    assert_eq!((c.pc, c.sr, c.a[7]), (handler, S | 0x1F, STACK - 6));
    assert_eq!(ram.read(STACK - 6, Size::Word).unwrap(), 0x001F);
    assert_eq!(ram.read(STACK - 4, Size::Long).unwrap(), CODE + 2);
    c.step(&mut ram).unwrap();
    assert_eq!(
        (c.pc, c.sr, c.a[7], c.other_sp),
        (CODE + 2, 0x001F, 0x6000, STACK)
    );
}

#[test]
fn privilege_illegal_and_the_line_exceptions_stack_their_own_address() {
    for (code, vector) in [
        (0x46FC, 8),
        (0x4E73, 8),
        (0x4AFC, 4),
        (0xA000, 10),
        (0xF000, 11),
        (0x4E72, 8),
    ] {
        let (mut c, mut ram) = machine(&[code, 0x2000]);
        c.set_sr(0);
        c.a[7] = 0x6000;
        c.step(&mut ram).unwrap();
        assert_eq!(c.pc, 0x400 + 4 * vector, "{code:04x}");
        assert_eq!(
            ram.read(c.a[7] + 2, Size::Long).unwrap(),
            CODE,
            "{code:04x}"
        );
    }
    // In supervisor state they run: move.w #$2700,sr ; move.l a0,usp ; move.l usp,a1
    let (mut c, mut ram) = machine(&[0x46FC, 0x2700, 0x4E60, 0x4E69]);
    c.a[0] = 0x1234;
    for _ in 0..3 {
        c.step(&mut ram).unwrap();
    }
    assert_eq!((c.sr, c.a[1], c.usp()), (0x2700, 0x1234, 0x1234));
}

#[test]
fn chk_and_trapv() {
    // chk.w #10,d0 with 11 and with -1; within bounds nothing
    for (v, taken, n) in [(11u32, true, 0), (0xFFFF, true, N), (10, false, 0)] {
        let (mut c, mut ram) = machine(&[0x41BC, 0x000A]);
        c.d[0] = v;
        c.step(&mut ram).unwrap();
        assert_eq!(c.pc == 0x400 + 24, taken, "{v}");
        if taken {
            assert_eq!(c.sr & N, n);
        }
    }
    // move.w #2,ccr ; trapv
    let (c, _) = run(&[0x44FC, 0x0002, 0x4E76], 2);
    assert_eq!(c.pc, 0x400 + 28);
}

#[test]
fn bus_and_address_errors_stack_fourteen_bytes() {
    // move.w d0,($00ff0000).l: no storage there
    let (mut c, mut ram) = machine(&[0x33C0, 0x00FF, 0x0000]);
    c.step(&mut ram).unwrap();
    assert_eq!((c.pc, c.a[7]), (0x400 + 8, STACK - 14));
    let frame = STACK - 14;
    assert_eq!(
        ram.read(frame, Size::Word).unwrap() & 0x1F,
        0x05,
        "a write of data in supervisor state"
    );
    assert_eq!(ram.read(frame + 2, Size::Long).unwrap(), 0x00FF_0000);
    assert_eq!(ram.read(frame + 6, Size::Word).unwrap(), 0x33C0);
    assert_eq!(
        ram.read(frame + 8, Size::Word).unwrap() & u32::from(S),
        u32::from(S)
    );
    // move.w (a0),d0 with a0 odd: the address error, a read
    let (mut c, mut ram) = machine(&[0x3010]);
    c.a[0] = 0x2001;
    c.step(&mut ram).unwrap();
    assert_eq!((c.pc, c.a[7]), (0x400 + 12, STACK - 14));
    assert_eq!(ram.read(STACK - 14, Size::Word).unwrap() & 0x1F, 0x15);
    assert_eq!(ram.read(STACK - 12, Size::Long).unwrap(), 0x2001);
    // a byte at an odd address is no error
    let (mut c, mut ram) = machine(&[0x1010]);
    c.a[0] = 0x2001;
    c.step(&mut ram).unwrap();
    assert_eq!(c.pc, CODE + 2);
    // a bus error with the stack pointer outside storage halts the processor
    let (mut c, mut ram) = machine(&[0x33C0, 0x00FF, 0x0000]);
    c.a[7] = 0x00FF_0000;
    assert!(matches!(c.step(&mut ram), Err(Stop::Halted { .. })));
    assert!(c.step(&mut ram).is_err());
}

#[test]
fn interrupts_by_level_and_stop() {
    // stop #$2300 ; nop
    let (mut c, mut ram) = machine(&[0x4E72, 0x2300, 0x4E71]);
    c.step(&mut ram).unwrap();
    assert!(c.stopped);
    c.step(&mut ram).unwrap();
    assert_eq!(c.pc, CODE + 4, "a stopped processor waits");
    assert!(
        !c.interrupt(&mut ram, 3).unwrap(),
        "level 3 is masked at mask 3"
    );
    assert!(c.interrupt(&mut ram, 4).unwrap());
    assert_eq!((c.pc, c.mask(), c.stopped), (0x400 + 4 * 28, 4, false));
    assert_eq!(ram.read(c.a[7], Size::Word).unwrap(), 0x2300);
    assert_eq!(ram.read(c.a[7] + 2, Size::Long).unwrap(), CODE + 4);
    // level 7 is taken whatever the mask
    c.set_sr(0x2700);
    assert!(c.interrupt(&mut ram, 7).unwrap());
    assert_eq!(c.pc, 0x400 + 4 * 31);
}

#[test]
fn trace_takes_vector_nine_after_the_instruction() {
    let (mut c, mut ram) = machine(&[0x7001, 0x7002]);
    c.set_sr(S | T);
    c.step(&mut ram).unwrap();
    assert_eq!((c.d[0], c.pc, c.sr & T), (1, 0x400 + 36, 0));
    assert_eq!(ram.read(c.a[7] + 2, Size::Long).unwrap(), CODE + 2);
}

#[test]
fn a_late_bus_error_is_taken_between_instructions() {
    let (mut c, mut ram) = run(&[0x7001, 0x7002], 1);
    c.bus_error(&mut ram, 0x00DC_8800, false).unwrap();
    assert_eq!((c.pc, c.a[7]), (0x400 + 8, STACK - 14));
    assert_eq!(ram.read(STACK - 14, Size::Word).unwrap() & 0x1F, 0x15, "a read of data in supervisor state");
    assert_eq!(ram.read(STACK - 12, Size::Long).unwrap(), 0x00DC_8800);
    assert_eq!(ram.read(STACK - 4, Size::Long).unwrap(), CODE + 2, "the instruction not yet run");
}
