use crate::cpu::flag::*;
use crate::cpu::{Bus, Cpu, Stop};
use crate::decode::{decode, Text};

/// A flat megabyte and a port log.
struct Ram {
    m: Vec<u8>,
    out: Vec<(u16, u16)>,
}

impl Bus for Ram {
    fn read8(&mut self, a: u32) -> u8 {
        self.m[a as usize & 0xFFFFF]
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.m[a as usize & 0xFFFFF] = v;
    }
    fn output(&mut self, port: u16, _w: bool, v: u16) {
        self.out.push((port, v));
    }
}

/// `code` at 1000:0000, SS:SP 2000:0100, DS ES 3000, then `n` instructions.
fn run(code: &[u8], n: usize) -> (Cpu, Ram) {
    let mut ram = Ram { m: vec![0; 0x100000], out: Vec::new() };
    ram.m[0x10000..0x10000 + code.len()].copy_from_slice(code);
    let mut c = Cpu::new();
    c.s = [0x3000, 0x1000, 0x2000, 0x3000];
    c.ip = 0;
    c.r[4] = 0x100;
    for _ in 0..n {
        c.step(&mut ram).unwrap();
    }
    (c, ram)
}

fn dis(code: &[u8]) -> String {
    let i = decode(0x100, |k| code.get(usize::from(k)).copied().unwrap_or(0));
    assert_eq!(usize::from(i.len), code.len(), "{code:02x?}");
    Text { op: &i.op, cs_base: 0 }.to_string()
}

#[test]
fn the_disassembler_prints_the_forms_the_controller_uses() {
    assert_eq!(dis(&[0x2E, 0x0F, 0x01, 0x1F]), "lidt word cs:[bx]");
    assert_eq!(dis(&[0xEA, 0x06, 0xD8, 0x00, 0x70]), "jmp far 7000:d806");
    assert_eq!(dis(&[0x9A, 0x74, 0xF2, 0x00, 0xF0]), "call far f000:f274");
    assert_eq!(dis(&[0x2E, 0xFF, 0x36, 0x3C, 0x9C]), "push word cs:[9c3ch]");
    assert_eq!(dis(&[0x75, 0x0A]), "jnz 0010c");
    assert_eq!(dis(&[0xC7, 0x46, 0x04, 0x00, 0x00]), "mov word [bp+0004h],0000h");
    assert_eq!(dis(&[0x8B, 0x5E, 0xFE]), "mov bx,word [bp-02h]");
    assert_eq!(dis(&[0xF3, 0xA5]), "rep movsw");
    assert_eq!(dis(&[0xC8, 0x10, 0x00, 0x00]), "enter 0010h,0");
    assert_eq!(dis(&[0x6B, 0xC0, 0x0A]), "imul ax,ax,000ah");
    assert_eq!(dis(&[0xD9, 0xC0]), "esc 1   ; (x87)");
    assert_eq!(dis(&[0x0F, 0x0B]), "db 0fh");
}

#[test]
fn alu_flags_follow_the_result() {
    // mov ax,7fff; add ax,1
    let (c, _) = run(&[0xB8, 0xFF, 0x7F, 0x05, 0x01, 0x00], 2);
    assert_eq!(c.r[0], 0x8000);
    assert!(c.flags & OF != 0 && c.flags & SF != 0 && c.flags & CF == 0 && c.flags & AF != 0);
    // mov al,0; sub al,1
    let (c, _) = run(&[0xB0, 0x00, 0x2C, 0x01], 2);
    assert_eq!(c.r[0] & 0xFF, 0xFF);
    assert!(c.flags & CF != 0 && c.flags & OF == 0 && c.flags & PF != 0);
    // stc; mov ax,1; adc ax,ffff -> 1, CF
    let (c, _) = run(&[0xF9, 0xB8, 0x01, 0x00, 0x15, 0xFF, 0xFF], 3);
    assert_eq!(c.r[0], 1);
    assert!(c.flags & CF != 0);
}

#[test]
fn inc_keeps_the_carry_and_8_bit_registers_are_halves() {
    // stc; mov bx,12ff; inc bl; mov bh,al
    let (c, _) = run(&[0xF9, 0xBB, 0xFF, 0x12, 0xFE, 0xC3, 0x88, 0xC7], 4);
    assert_eq!(c.r[3], (c.r[0] & 0xFF) << 8, "BL wrapped to 00, BH took AL");
    assert!(c.flags & CF != 0 && c.flags & ZF != 0);
}

#[test]
fn near_and_far_calls_return() {
    // call +3; hlt-pad; ... at 6: ret
    let (c, _) = run(&[0xE8, 0x03, 0x00, 0x90, 0x90, 0x90, 0xC3], 2);
    assert_eq!((c.ip, c.r[4]), (3, 0x100));
    // call far 1000:0008; ...; at 8: retf 2  (one word argument pushed first)
    let (c, _) = run(&[0x6A, 0x05, 0x9A, 0x08, 0x00, 0x00, 0x10, 0x90, 0xCA, 0x02, 0x00], 3);
    assert_eq!((c.s[1], c.ip, c.r[4]), (0x1000, 7, 0x100), "the callee popped its argument");
}

#[test]
fn push_sp_pushes_the_value_before_the_push() {
    // push sp; pop ax
    let (c, _) = run(&[0x54, 0x58], 2);
    assert_eq!(c.r[0], 0x100);
}

#[test]
fn lidt_moves_the_vector_table_and_int_goes_through_it() {
    // at 0x20 (data): limit 00ff, base 000400; lidt cs:[0020]; int 3
    let mut code = vec![0x2E, 0x0F, 0x01, 0x1E, 0x20, 0x00, 0xCD, 0x03];
    code.resize(0x20, 0x90);
    code.extend([0xFF, 0x00, 0x00, 0x04, 0x00, 0x00]);
    let mut ram = Ram { m: vec![0; 0x100000], out: Vec::new() };
    ram.m[0x10000..0x10000 + code.len()].copy_from_slice(&code);
    ram.m[0x40C..0x410].copy_from_slice(&[0x34, 0x12, 0x00, 0x50]);
    let mut c = Cpu::new();
    c.s = [0, 0x1000, 0x2000, 0];
    c.ip = 0;
    c.r[4] = 0x100;
    c.flags |= IF;
    c.step(&mut ram).unwrap();
    assert_eq!(c.idt, (0x400, 0xFF));
    c.step(&mut ram).unwrap();
    assert_eq!((c.s[1], c.ip), (0x5000, 0x1234));
    assert_eq!(c.flags & IF, 0);
    let ret = ram.read16(0x200FA);
    assert_eq!(ret, 8, "IP after the INT (FLAGS at FE, CS at FC, IP at FA)");
    // vector 0x40 is beyond limit 0xff
    c.s[1] = 0x1000;
    c.ip = 0x30;
    ram.m[0x10030..0x10032].copy_from_slice(&[0xCD, 0x40]);
    assert_eq!(c.step(&mut ram), Err(Stop::VectorOutsideIdt(0x40)));
}

#[test]
fn rep_movs_and_repne_scas() {
    // si=0, di=10, cx=4: rep movsb ds:0 -> es:10; then mov al,'c'; mov di,10; mov cx,4; repne scasb
    let code = [
        0xBE, 0x00, 0x00, 0xBF, 0x10, 0x00, 0xB9, 0x04, 0x00, 0xF3, 0xA4, 0xB0, b'c', 0xBF, 0x10, 0x00, 0xB9, 0x04, 0x00,
        0xF2, 0xAE,
    ];
    let mut ram = Ram { m: vec![0; 0x100000], out: Vec::new() };
    ram.m[0x10000..0x10000 + code.len()].copy_from_slice(&code);
    ram.m[0x30000..0x30004].copy_from_slice(b"abcd");
    let mut c = Cpu::new();
    c.s = [0x3000, 0x1000, 0x2000, 0x3000];
    c.ip = 0;
    c.r[4] = 0x100;
    for _ in 0..8 {
        c.step(&mut ram).unwrap();
    }
    assert_eq!(&ram.m[0x30010..0x30014], b"abcd");
    assert_eq!(c.r[7], 0x13, "stopped after the match");
    assert_eq!(c.r[1], 1);
    assert!(c.flags & ZF != 0);
}

#[test]
fn mul_div_and_the_divide_error() {
    // mov ax,1234; mov cx,100; mul cx; div cx
    let (c, _) = run(&[0xB8, 0x34, 0x12, 0xB9, 0x00, 0x01, 0xF7, 0xE1, 0xF7, 0xF1], 4);
    assert_eq!((c.r[0], c.r[2]), (0x1234, 0x0000));
    // imul with immediate: mov ax,-3; imul ax,ax,7
    let (c, _) = run(&[0xB8, 0xFD, 0xFF, 0x6B, 0xC0, 0x07], 2);
    assert_eq!(c.r[0] as i16, -21);
    // mov cl,0; div cl -> INT 0 with the return at the DIV
    let mut ram = Ram { m: vec![0; 0x100000], out: Vec::new() };
    ram.m[0x10000..0x10004].copy_from_slice(&[0xB1, 0x00, 0xF6, 0xF1]);
    ram.m[0..4].copy_from_slice(&[0x00, 0x00, 0x00, 0x60]);
    let mut c = Cpu::new();
    c.s = [0, 0x1000, 0x2000, 0];
    c.ip = 0;
    c.r[4] = 0x100;
    c.step(&mut ram).unwrap();
    c.step(&mut ram).unwrap();
    assert_eq!((c.s[1], c.ip), (0x6000, 0));
    assert_eq!(ram.read16(0x200FA), 2, "the faulting DIV's offset");
}

#[test]
fn shifts_rotates_and_their_carry() {
    // mov ax,8001; shl ax,1 -> 0002 CF; mov bl,81; rol bl,1 -> 03 CF; mov dx,-4; sar dx,2 -> -1
    let (c, _) = run(&[0xB8, 0x01, 0x80, 0xD1, 0xE0], 2);
    assert_eq!(c.r[0], 2);
    assert!(c.flags & CF != 0 && c.flags & OF != 0);
    let (c, _) = run(&[0xB3, 0x81, 0xD0, 0xC3], 2);
    assert_eq!(c.r[3] & 0xFF, 3);
    let (c, _) = run(&[0xBA, 0xFC, 0xFF, 0xC1, 0xFA, 0x02], 2);
    assert_eq!(c.r[2], 0xFFFF);
}

#[test]
fn enter_leave_pusha_popa_and_bound() {
    // mov bp,1234; enter 4,0; leave
    let (c, _) = run(&[0xBD, 0x34, 0x12, 0xC8, 0x04, 0x00, 0x00], 2);
    assert_eq!((c.r[5], c.r[4]), (0xFE, 0xFA));
    let (c, _) = run(&[0xBD, 0x34, 0x12, 0xC8, 0x04, 0x00, 0x00, 0xC9], 3);
    assert_eq!((c.r[5], c.r[4]), (0x1234, 0x100));
    // mov ax,5; pusha; mov ax,0; popa
    let (c, _) = run(&[0xB8, 0x05, 0x00, 0x60, 0xB8, 0x00, 0x00, 0x61], 4);
    assert_eq!((c.r[0], c.r[4]), (5, 0x100));
}

#[test]
fn flags_bits_12_to_15_read_as_zero() {
    // mov ax,ffff; push ax; popf; pushf; pop bx
    let (c, _) = run(&[0xB8, 0xFF, 0xFF, 0x50, 0x9D, 0x9C, 0x5B], 5);
    assert_eq!(c.r[3], 0x0FD7);
}

#[test]
fn what_is_not_carried_out_is_named() {
    let mut ram = Ram { m: vec![0; 0x100000], out: Vec::new() };
    ram.m[0x10000..0x10003].copy_from_slice(&[0x0F, 0x01, 0x16]);
    let mut c = Cpu::new();
    c.s = [0, 0x1000, 0x2000, 0];
    c.ip = 0;
    match c.step(&mut ram) {
        Err(Stop::Unsupported { cs: 0x1000, ip: 0, what }) => assert_eq!(what, "lgdt"),
        other => panic!("{other:?}"),
    }
    ram.m[0x10000] = 0xD8;
    assert!(matches!(c.step(&mut ram), Err(Stop::Unsupported { .. })));
}

#[test]
fn out_reaches_the_bus() {
    let (_, ram) = run(&[0xBA, 0x34, 0x12, 0xB0, 0x56, 0xEE], 3);
    assert_eq!(ram.out, [(0x1234, 0x56)]);
}

#[test]
fn das_carries_the_low_steps_borrow() {
    // mov al,12; sub al,0f -> 03, AF, no CF; das -> fd, and the borrow out of 03 - 6 is CF
    let (c, _) = run(&[0xB0, 0x12, 0x2C, 0x0F, 0x2F], 3);
    assert_eq!(c.r[0] & 0xFF, 0xFD);
    assert!(c.flags & CF != 0 && c.flags & AF != 0);
    // packed decimal 10 - 07 = 03, no borrow
    let (c, _) = run(&[0xB0, 0x10, 0x2C, 0x07, 0x2F], 3);
    assert_eq!(c.r[0] & 0xFF, 0x03);
    assert!(c.flags & CF == 0 && c.flags & AF != 0);
    // 05 - 07: 98 with a borrow out of the high digit
    let (c, _) = run(&[0xB0, 0x05, 0x2C, 0x07, 0x2F], 3);
    assert_eq!(c.r[0] & 0xFF, 0x98);
    assert!(c.flags & CF != 0);
    // DAA's carry is the high step's: 09 + 09 = 12, no carry
    let (c, _) = run(&[0xB0, 0x09, 0x04, 0x09, 0x27], 3);
    assert_eq!(c.r[0] & 0xFF, 0x18);
    assert!(c.flags & CF == 0);
}
