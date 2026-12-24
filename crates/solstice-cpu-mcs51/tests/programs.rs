//! Programs written for these tests, as bytes, run on the chip against a small board.

use solstice_cpu_mcs51::sfr::*;
use solstice_cpu_mcs51::{Char, Mcs51, Mode, Port, Ports, Stop, Unanswered};

/// 8 KB of program memory, 64 KB of external data, the pins as set, what came out.
struct Board {
    code: Vec<u8>,
    data: Vec<u8>,
    pins: [u8; 4],
    out: Vec<Char>,
    latches: Vec<(Port, u8)>,
}

impl Board {
    /// `program` at 0, more pieces at their addresses.
    fn new(program: &[u8], at: &[(u16, &[u8])]) -> Board {
        let mut code = vec![0u8; 0x2000];
        code[..program.len()].copy_from_slice(program);
        for (a, bytes) in at {
            code[*a as usize..*a as usize + bytes.len()].copy_from_slice(bytes);
        }
        Board { code, data: vec![0; 0x10000], pins: [0xFF; 4], out: Vec::new(), latches: Vec::new() }
    }
}

impl Ports for Board {
    fn code(&mut self, addr: u16) -> Result<u8, Unanswered> {
        self.code.get(usize::from(addr)).copied().ok_or(Unanswered)
    }
    fn read_data(&mut self, addr: u16) -> Result<u8, Unanswered> {
        Ok(self.data[usize::from(addr)])
    }
    fn write_data(&mut self, addr: u16, value: u8) -> Result<(), Unanswered> {
        self.data[usize::from(addr)] = value;
        Ok(())
    }
    fn pins(&mut self, port: Port, latch: u8) -> u8 {
        latch & self.pins[port as usize]
    }
    fn latch_written(&mut self, port: Port, value: u8) {
        self.latches.push((port, value));
    }
    fn serial_out(&mut self, ch: Char) {
        self.out.push(ch);
    }
}

/// Run `n` instructions.
fn run(c: &mut Mcs51, b: &mut Board, n: usize) -> u64 {
    let mut cycles = 0;
    for _ in 0..n {
        cycles += u64::from(c.step(b).unwrap());
    }
    cycles
}

/// Run until the program counter is at `pc`, at most `limit` steps.
fn run_to(c: &mut Mcs51, b: &mut Board, pc: u16, limit: usize) {
    for _ in 0..limit {
        if c.pc() == pc {
            return;
        }
        c.step(b).unwrap();
    }
    panic!("never reached {pc:04x}; at {:04x}", c.pc());
}

const CY: u8 = 0x80;
const AC: u8 = 0x40;
const OV: u8 = 0x04;

#[test]
fn addition_sets_the_carries_and_overflow() {
    // MOV A,#7F; ADD A,#01; ADDC A,#80; CLR C; MOV A,#10; SUBB A,#21
    let mut b = Board::new(&[0x74, 0x7F, 0x24, 0x01, 0x34, 0x80, 0xC3, 0x74, 0x10, 0x94, 0x21], &[]);
    let mut c = Mcs51::new();
    run(&mut c, &mut b, 2);
    assert_eq!(c.sfr(ACC), 0x80);
    assert_eq!(c.sfr(PSW) & (CY | AC | OV), AC | OV);
    assert_eq!(c.sfr(PSW) & 1, 1, "parity of 0x80 is odd");
    run(&mut c, &mut b, 1);
    assert_eq!(c.sfr(ACC), 0x00);
    assert_eq!(c.sfr(PSW) & (CY | AC | OV), CY | OV);
    run(&mut c, &mut b, 3);
    assert_eq!(c.sfr(ACC), 0xEF);
    assert_eq!(c.sfr(PSW) & (CY | AC | OV), CY | AC);
}

#[test]
fn decimal_adjust_makes_a_bcd_sum() {
    // MOV A,#49; ADD A,#38; DA A; MOV A,#99; ADD A,#01; DA A
    let mut b = Board::new(&[0x74, 0x49, 0x24, 0x38, 0xD4, 0x74, 0x99, 0x24, 0x01, 0xD4], &[]);
    let mut c = Mcs51::new();
    run(&mut c, &mut b, 3);
    assert_eq!((c.sfr(ACC), c.sfr(PSW) & CY), (0x87, 0));
    run(&mut c, &mut b, 3);
    assert_eq!((c.sfr(ACC), c.sfr(PSW) & CY), (0x00, CY));
}

#[test]
fn multiply_and_divide_use_b_and_take_four_cycles() {
    // MOV A,#50; MOV B,#A0; MUL AB; MOV A,#FB; MOV B,#12; DIV AB; MOV B,#0; DIV AB
    let mut b = Board::new(&[0x74, 0x50, 0x75, 0xF0, 0xA0, 0xA4, 0x74, 0xFB, 0x75, 0xF0, 0x12, 0x84, 0x75, 0xF0, 0x00, 0x84], &[]);
    let mut c = Mcs51::new();
    run(&mut c, &mut b, 2);
    assert_eq!(c.step(&mut b), Ok(4));
    assert_eq!((c.sfr(ACC), c.sfr(B), c.sfr(PSW) & (CY | OV)), (0x00, 0x32, OV));
    run(&mut c, &mut b, 3);
    assert_eq!((c.sfr(ACC), c.sfr(B), c.sfr(PSW) & (CY | OV)), (13, 17, 0));
    run(&mut c, &mut b, 2);
    assert_eq!((c.sfr(ACC), c.sfr(PSW) & OV), (13, OV), "a division by zero sets OV and leaves A");
}

#[test]
fn bits_are_set_tested_and_cleared() {
    // SETB 03; MOV C,03; CPL C; ANL C,/03 -> C = 0; ORL C,03 -> C = 1;
    // JBC 03,+2 (taken, clears it); NOP NOP; JB 03,+1 (not taken); INC R0
    let program = [0xD2, 0x03, 0xA2, 0x03, 0xB3, 0xB0, 0x03, 0x72, 0x03, 0x10, 0x03, 0x02, 0x00, 0x00, 0x20, 0x03, 0x01, 0x08];
    let mut b = Board::new(&program, &[]);
    let mut c = Mcs51::new();
    run(&mut c, &mut b, 1);
    assert_eq!(c.iram()[0x20], 0x08);
    run(&mut c, &mut b, 2);
    assert_eq!(c.sfr(PSW) & CY, 0);
    run(&mut c, &mut b, 1);
    assert_eq!(c.sfr(PSW) & CY, 0, "C and not 1 is 0");
    run(&mut c, &mut b, 1);
    assert_eq!(c.sfr(PSW) & CY, CY);
    run(&mut c, &mut b, 1);
    assert_eq!((c.pc(), c.iram()[0x20]), (0x0E, 0), "JBC jumped and cleared the bit");
    run(&mut c, &mut b, 2);
    assert_eq!(c.iram()[0], 1, "JB fell through to INC R0");
}

#[test]
fn calls_jumps_and_loops() {
    // 0000 LCALL 0100; ACALL 0110; MOV R2,#3; DJNZ R2,$ ; CJNE A,#5,+0? -> MOV A,#5; CJNE A,#5,+2; SJMP +1; NOP;
    //      MOV DPTR,#0120; CLR A; JMP @A+DPTR
    // 0100 MOV R0,#11; RET     0110 MOV R1,#22; RET     0120 MOV R3,#33; SJMP $
    let program = [0x12, 0x01, 0x00, 0x31, 0x10, 0x7A, 0x03, 0xDA, 0xFE, 0x74, 0x05, 0xB4, 0x05, 0x02, 0x80, 0x01, 0x00, 0x90, 0x01, 0x20, 0xE4, 0x73];
    let mut b = Board::new(&program, &[(0x100, &[0x78, 0x11, 0x22]), (0x110, &[0x79, 0x22, 0x22]), (0x120, &[0x7B, 0x33, 0x80, 0xFE])]);
    let mut c = Mcs51::new();
    assert_eq!(c.step(&mut b), Ok(2));
    assert_eq!((c.pc(), c.sfr(SP), c.iram()[8], c.iram()[9]), (0x100, 9, 0x03, 0x00));
    run(&mut c, &mut b, 2);
    assert_eq!((c.pc(), c.sfr(SP), c.iram()[0]), (3, 7, 0x11));
    run(&mut c, &mut b, 3);
    assert_eq!(c.iram()[1], 0x22);
    let cycles = run(&mut c, &mut b, 4);
    assert_eq!((c.iram()[2], cycles), (0, 1 + 2 * 3), "MOV R2 and three DJNZs");
    run_to(&mut c, &mut b, 0x122, 20);
    assert_eq!(c.iram()[3], 0x33);
    assert_eq!(c.sfr(PSW) & CY, 0, "CJNE of equal values leaves C clear");
}

#[test]
fn external_data_and_the_port_latches() {
    // MOV DPTR,#1234; MOV A,#5A; MOVX @DPTR,A; CLR A; MOV P2,#12; MOV R1,#34; MOVX A,@R1;
    // MOV A,P1; ORL P1,#00; ANL P1,#F0
    let program = [0x90, 0x12, 0x34, 0x74, 0x5A, 0xF0, 0xE4, 0x75, 0xA0, 0x12, 0x79, 0x34, 0xE3, 0xF5, 0x30, 0xE5, 0x90, 0x43, 0x90, 0x00, 0x53, 0x90, 0xF0];
    let mut b = Board::new(&program, &[]);
    b.pins[1] = 0x0F;
    let mut c = Mcs51::new();
    run(&mut c, &mut b, 3);
    assert_eq!(b.data[0x1234], 0x5A);
    run(&mut c, &mut b, 4);
    assert_eq!(c.sfr(ACC), 0x5A, "MOVX @R1 with P2 on the high byte");
    run(&mut c, &mut b, 2);
    assert_eq!(c.sfr(ACC), 0x0F, "a port reads its latch and its pins");
    run(&mut c, &mut b, 1);
    assert_eq!(c.sfr(P1), 0xFF, "ORL reads the latch, not the pins");
    run(&mut c, &mut b, 1);
    assert_eq!(c.sfr(P1), 0xF0);
    assert_eq!(b.latches, vec![(Port::P2, 0x12), (Port::P1, 0xFF), (Port::P1, 0xF0)]);
}

#[test]
fn xch_with_a_port_reads_its_pins() {
    // MOV A,#5A; XCH A,P1
    let mut b = Board::new(&[0x74, 0x5A, 0xC5, 0x90], &[]);
    b.pins[1] = 0x0F;
    let mut c = Mcs51::new();
    run(&mut c, &mut b, 2);
    assert_eq!((c.sfr(ACC), c.sfr(P1)), (0x0F, 0x5A), "the pins into A, A into the latch");
}

/// The interrupt vectors: LJMP 0030 at reset, and handlers that note their vector at @R0.
fn with_handlers(main: &[u8]) -> Board {
    let mut b = Board::new(&[0x02, 0x00, 0x30], &[(0x30, main)]);
    // each handler: MOV @R0,#id; INC R0; RETI
    for (v, id) in [(0x03u16, 1u8), (0x0B, 2), (0x13, 3), (0x1B, 4), (0x23, 5)] {
        b.code[v as usize..v as usize + 4].copy_from_slice(&[0x76, id, 0x08, 0x32]);
    }
    b
}

#[test]
fn a_timer_overflow_interrupts_and_its_flag_is_cleared() {
    // MOV R0,#40; MOV TMOD,#02; MOV TH0,#F0; MOV TL0,#F0; MOV IE,#82; SETB TR0; SJMP $
    let main = [0x78, 0x40, 0x75, 0x89, 0x02, 0x75, 0x8C, 0xF0, 0x75, 0x8A, 0xF0, 0x75, 0xA8, 0x82, 0xD2, 0x8C, 0x80, 0xFE];
    let mut b = with_handlers(&main);
    let mut c = Mcs51::new();
    run_to(&mut c, &mut b, 0x40, 20);
    let start = c.cycles();
    run_to(&mut c, &mut b, 0x0B, 40);
    let taken = c.cycles() - start;
    assert!((16..=20).contains(&taken), "16 counts to the first overflow, then the call: {taken}");
    assert_eq!(c.sfr(TCON) & 0x20, 0, "TF0 cleared by the call");
    run(&mut c, &mut b, 3);
    assert_eq!((c.iram()[0x40], c.pc()), (2, 0x40));
    // the reload makes a period of 16
    run_to(&mut c, &mut b, 0x0B, 40);
    run(&mut c, &mut b, 3);
    assert_eq!(c.iram()[0x41], 2);
}

#[test]
fn a_high_priority_request_goes_first_and_interrupts_a_low_one() {
    // MOV R0,#40; MOV IP,#08 (timer 1 high); MOV TCON,#83 (TF1, IE0 by edge); MOV IE,#89; SJMP $
    let main = [0x78, 0x40, 0x75, 0xB8, 0x08, 0x75, 0x88, 0x83, 0x75, 0xA8, 0x89, 0x80, 0xFE];
    let mut b = with_handlers(&main);
    let mut c = Mcs51::new();
    for _ in 0..30 {
        c.step(&mut b).unwrap();
    }
    assert_eq!(&c.iram()[0x40..0x42], &[4, 1], "timer 1 (high) before INT0 (low)");
    // now: INT0's handler sets TF1 itself; timer 1's handler runs inside it
    // 0003: MOV @R0,#1; INC R0; SETB TF1; MOV @R0,#9; INC R0; RETI
    let main = [0x78, 0x40, 0x75, 0xB8, 0x08, 0x75, 0x88, 0x03, 0x75, 0xA8, 0x89, 0x80, 0xFE];
    let mut b = with_handlers(&main);
    b.code[0x03..0x0B].copy_from_slice(&[0x76, 0x01, 0x08, 0xD2, 0x8F, 0x76, 0x09, 0x08]);
    b.code[0x0B] = 0x32;
    let mut c = Mcs51::new();
    for _ in 0..30 {
        c.step(&mut b).unwrap();
    }
    assert_eq!(&c.iram()[0x40..0x43], &[1, 4, 9]);
}

#[test]
fn after_reti_one_instruction_runs_before_the_next_interrupt() {
    // INT0 by level, held low: the handler runs again and again, one main instruction between
    // MOV R0,#40; MOV IE,#81; INC R7; INC R7; INC R7; ...
    let main = [0x78, 0x40, 0x75, 0xA8, 0x81, 0x0F, 0x0F, 0x0F, 0x0F, 0x0F, 0x0F, 0x80, 0xFE];
    let mut b = with_handlers(&main);
    b.pins[3] = !0x04;
    let mut c = Mcs51::new();
    run_to(&mut c, &mut b, 0x35, 10);
    for _ in 0..12 {
        c.step(&mut b).unwrap();
    }
    assert_eq!(c.iram()[7], 3, "each handler is followed by one main instruction");
    assert_eq!(c.iram()[0], 0x43, "three handlers ran");
}

#[test]
fn the_serial_port_sends_and_receives_nine_bits() {
    // MOV TMOD,#20; MOV TH1,#FF; MOV TL1,#FF; SETB TR1; MOV SCON,#D8 (mode 3, REN, TB8);
    // MOV SBUF,#55; JNB TI,$; SJMP $
    let program = [0x75, 0x89, 0x20, 0x75, 0x8D, 0xFF, 0x75, 0x8B, 0xFF, 0xD2, 0x8E, 0x75, 0x98, 0xD8, 0x75, 0x99, 0x55, 0x30, 0x99, 0xFD, 0x80, 0xFE];
    let mut b = Board::new(&program, &[]);
    let mut c = Mcs51::new();
    run_to(&mut c, &mut b, 0x11, 10);
    assert!(c.transmitting());
    let start = c.cycles();
    run_to(&mut c, &mut b, 0x14, 1000);
    let took = c.cycles() - start;
    assert_eq!(b.out, vec![Char { data: 0x55, ninth: true }]);
    // timer 1 overflows every cycle, 32 overflows a bit, 11 bits
    assert!((11 * 32 - 2..=11 * 32 + 2).contains(&took), "{took} cycles");
    // a character comes in
    c.serial_in(Char { data: 0xA6, ninth: false }).unwrap();
    assert!(c.serial_in(Char { data: 0, ninth: false }).is_err(), "one at a time");
    for _ in 0..200 {
        c.step(&mut b).unwrap();
    }
    assert_eq!(c.sfr(SCON) & 0x07, 0x02 | 0x01, "RI set, RB8 = the ninth bit 0, TI still set");
    assert!(!c.receiving());
    // read it: MOV A,SBUF
    c.set_pc(0x100);
    b.code[0x100..0x104].copy_from_slice(&[0xE5, 0x99, 0x80, 0xFE]);
    c.step(&mut b).unwrap();
    assert_eq!(c.sfr(ACC), 0xA6);
}

#[test]
fn with_sm2_a_character_with_its_ninth_bit_clear_is_not_taken() {
    // MOV TMOD,#20; MOV TH1,#FF; SETB TR1; MOV SCON,#F0 (mode 3, SM2, REN); SJMP $
    let program = [0x75, 0x89, 0x20, 0x75, 0x8D, 0xFF, 0xD2, 0x8E, 0x75, 0x98, 0xF0, 0x80, 0xFE];
    let mut b = Board::new(&program, &[]);
    let mut c = Mcs51::new();
    run_to(&mut c, &mut b, 0x0B, 10);
    c.serial_in(Char { data: 0x11, ninth: false }).unwrap();
    run(&mut c, &mut b, 400);
    assert_eq!(c.sfr(SCON) & 1, 0, "not taken");
    c.serial_in(Char { data: 0x22, ninth: true }).unwrap();
    run(&mut c, &mut b, 400);
    assert_eq!(c.sfr(SCON) & 0x05, 0x05, "taken: RI and RB8");
}

#[test]
fn idle_ends_with_an_interrupt() {
    // MOV R0,#40; MOV TMOD,#02; MOV TH0,#00; MOV IE,#82; SETB TR0; ORL PCON,#01; INC R7; SJMP $
    let main = [0x78, 0x40, 0x75, 0x89, 0x02, 0x75, 0x8C, 0x00, 0x75, 0xA8, 0x82, 0xD2, 0x8C, 0x43, 0x87, 0x01, 0x0F, 0x80, 0xFE];
    let mut b = with_handlers(&main);
    let mut c = Mcs51::new();
    run_to(&mut c, &mut b, 0x40, 20);
    assert_eq!(c.mode(), Mode::Idle);
    let mut steps = 0;
    while c.mode() == Mode::Idle {
        c.step(&mut b).unwrap();
        steps += 1;
    }
    assert!(steps > 200, "256 counts of the timer: {steps}");
    run(&mut c, &mut b, 4);
    assert_eq!((c.iram()[0x40], c.iram()[7]), (2, 1), "the handler, then the instruction after the ORL");
    assert_eq!(c.sfr(PCON) & 1, 0, "the interrupt cleared IDL");
    // power down: nothing more runs
    c.set_pc(0x100);
    b.code[0x100..0x104].copy_from_slice(&[0x75, 0x87, 0x02, 0x0F]);
    c.step(&mut b).unwrap();
    run(&mut c, &mut b, 1000);
    assert_eq!((c.mode(), c.iram()[7]), (Mode::PowerDown, 1));
}

#[test]
fn a_counter_counts_falling_edges_on_its_pin() {
    // MOV TMOD,#05 (timer 0 counter, mode 1); SETB TR0; NOP...
    let mut b = Board::new(&[0x75, 0x89, 0x05, 0xD2, 0x8C, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[]);
    let mut c = Mcs51::new();
    run(&mut c, &mut b, 2);
    for k in 0..6 {
        b.pins[3] = if k % 2 == 0 { !0x10 } else { 0xFF };
        c.step(&mut b).unwrap();
    }
    assert_eq!(c.sfr(TL0), 3);
}

#[test]
fn what_the_chip_does_not_have_stops_it() {
    let mut b = Board::new(&[0xA5], &[]);
    let mut c = Mcs51::new();
    assert_eq!(c.step(&mut b), Err(Stop::Undefined { pc: 0 }));
    assert_eq!(c.pc(), 0);
    // MOV R0,#90; MOV A,@R0
    let mut b = Board::new(&[0x78, 0x90, 0xE6], &[]);
    let mut c = Mcs51::new();
    c.step(&mut b).unwrap();
    assert_eq!(c.step(&mut b), Err(Stop::NoRam { pc: 2, addr: 0x90, write: false }));
    // MOV A,C0 (no register there)
    let mut b = Board::new(&[0xE5, 0xC0], &[]);
    assert_eq!(Mcs51::new().step(&mut b), Err(Stop::NoRegister { pc: 0, addr: 0xC0, write: false }));
}

#[test]
fn the_chips_state_is_read_back_whole() {
    let program = [0x75, 0x89, 0x20, 0x75, 0x8D, 0xFF, 0xD2, 0x8E, 0x75, 0x98, 0xD8, 0x75, 0x99, 0x55, 0x80, 0xFE];
    let mut b = Board::new(&program, &[]);
    let mut c = Mcs51::new();
    run(&mut c, &mut b, 6);
    assert!(c.transmitting());
    let mut w = solstice_formats::state::Writer::new();
    solstice_formats::state::State::put(&c, &mut w);
    let bytes = w.into_bytes();
    let mut r = solstice_formats::state::Reader::new(&bytes, "the chip");
    let d: Mcs51 = solstice_formats::state::State::get(&mut r).unwrap();
    r.finish().unwrap();
    assert_eq!(c, d);
}
