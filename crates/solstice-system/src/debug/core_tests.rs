//! The core's reads and steps beyond the harness's loop: SPR aliases, branches, interrupts
//! during a step, effective reads across pages.

use solstice_machine_ppcas::machine::Register;
use solstice_machine_ppcas::PowerPcMachine;

use super::tests::*;
use super::*;
use crate::run::{Ea, Step};

/// `lis r3,0x2000; mtxer r3; li r3,0x123; mtlr r3; li r3,0x456; mtctr r3; b .`
const SPRS: [u32; 7] = [0x3C60_2000, 0x7C61_03A6, 0x3860_0123, 0x7C68_03A6, 0x3860_0456, 0x7C69_03A6, 0x4800_0000];

/// spr1, spr8 and spr9 read as XER, LR and CTR, in a read and in a stop record.
#[test]
fn the_spr_numbers_of_xer_lr_and_ctr_read_those_registers() {
    let (mut ipl, _dir) = harness_with("sprs", Some(waiting()), &[(START, &SPRS)]);
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        c.send(Command::SetStopRegisters(vec![Register::Spr(1), Register::Spr(8), Register::Spr(9)])).unwrap();
        let rec = stopped(c.send(Command::Step { count: 6 }));
        assert_eq!(rec.pc, START + 24);
        let regs = [Register::Spr(1), Register::Xer, Register::Spr(8), Register::Lr, Register::Spr(9), Register::Ctr];
        assert_eq!(registers(&c, &regs), [0x2000_0000, 0x2000_0000, 0x123, 0x123, 0x456, 0x456]);
        assert_eq!(rec.registers, vec![(Register::Spr(1), 0x2000_0000), (Register::Spr(8), 0x123), (Register::Spr(9), 0x456)]);
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(100_000));
    client.join().unwrap();
    assert_eq!(ipl.machine.read(Register::Lr), 0x123);
}

/// A step over a taken branch lands on its target; a counted loop's branch is taken, then
/// falls through; a call and its return.
#[test]
fn a_step_over_a_taken_branch_lands_on_its_target() {
    // b +8; li r3,0xbad (skipped); li r4,2; mtctr r4; loop: addi r5,r5,1; bdnz loop; bl +8; b .; blr
    const BRANCHES: [u32; 9] = [0x4800_0008, 0x3860_0BAD, 0x3880_0002, 0x7C89_03A6, 0x38A5_0001, 0x4200_FFFC, 0x4800_0009, 0x4800_0000, 0x4E80_0020];
    let (mut ipl, _dir) = harness_with("branch", Some(waiting()), &[(START, &BRANCHES)]);
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let mut pcs = Vec::new();
        let mut step = 0;
        for _ in 0..10 {
            let rec = stopped(c.send(Command::Step { count: 1 }));
            assert_eq!((rec.reason.clone(), rec.step), (PauseReason::SingleStep, step + 1));
            step = rec.step;
            pcs.push(rec.pc - START);
        }
        assert_eq!(pcs, [0x8, 0xC, 0x10, 0x14, 0x10, 0x14, 0x18, 0x20, 0x1C, 0x1C]);
        assert_eq!(registers(&c, &[Register::Gpr(3), Register::Gpr(5), Register::Lr, Register::Ctr]), [0, 2, START + 0x1C, 0]);
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(100_000));
    client.join().unwrap();
}

/// `ori r3,r3,0x8000; mtmsrd r3,1` (EE on); `li r4,20; mtdec r4`; then `addi r5,r5,1; b -4`.
/// The decrementer's handler (0x900): `mfsrr0 r6; b .`.
const TICKING: [u32; 6] = [0x6063_8000, 0x7C61_0164, 0x3880_0014, 0x7C96_03A6, 0x38A5_0001, 0x4BFF_FFFC];
const DEC_HANDLER: [u32; 2] = [0x7CDA_02A6, 0x4800_0000];

/// The decrementer's interrupt arriving during a step: taken in place of an instruction and
/// counted as one step, the PC its vector, SRR0 the instruction it displaced; a longer step
/// across it retires exactly its count.
#[test]
fn a_decrementer_interrupt_during_a_step_is_one_step_onto_its_vector() {
    let code: [(u64, &[u32]); 2] = [(START, &TICKING), (0x900, &DEC_HANDLER)];
    // one step at a time: find the step the interrupt took
    let (mut ipl, _dir) = harness_with("dec1", Some(waiting()), &code);
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let mut prev = stopped(c.send(Command::Step { count: 4 }));
        assert_eq!(prev.pc, START + 16, "the decrementer is armed");
        for _ in 0..200 {
            let rec = stopped(c.send(Command::Step { count: 1 }));
            assert_eq!(rec.step, prev.step + 1);
            if rec.pc == solstice_machine_ppcas::vector::entry(0x900) {
                let [r5, srr0, msr] = registers(&c, &[Register::Gpr(5), Register::Spr(26), Register::Msr])[..] else { panic!() };
                assert_eq!(srr0, prev.pc, "SRR0 is the instruction the interrupt displaced");
                assert_eq!(msr & 0x8000, 0, "the interrupt masks the next");
                c.detach().unwrap();
                return (rec.step, r5);
            }
            prev = rec;
        }
        panic!("no decrementer interrupt in 200 steps");
    });
    let _ = ipl.run(Ea(START), Step(100_000));
    let (taken, r5) = client.join().unwrap();
    drop(ipl);
    // the same run, one step across the interrupt: its count, the handler's loop where it ends
    let (mut ipl, _dir) = harness_with("dec2", Some(waiting()), &code);
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let rec = stopped(c.send(Command::Step { count: taken + 3 }));
        assert_eq!((rec.reason.clone(), rec.step, rec.pc), (PauseReason::SingleStep, taken + 3, solstice_machine_ppcas::vector::entry(0x904)));
        assert_eq!(registers(&c, &[Register::Gpr(5)]), [r5], "nothing executed in the interrupt's place");
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(100_000));
    client.join().unwrap();
}

/// A read by effective address through the page table, across two mapped pages whose frames
/// are apart, is the two frames' bytes; a range reaching an unmapped page reads nothing.
#[test]
fn an_effective_read_spans_two_mapped_pages() {
    const HTAB: u64 = 0x4_0000;
    const EA: u64 = 0x0001_0000_1000_0000;
    let (mut ipl, _dir) = harness("xlate", Some(waiting()));
    let m = &mut ipl.machine;
    // a page-table entry mapping effective page `ea` to `frame` (HTABSIZE 0: 2048 groups)
    let mut map = |ea: u64, frame: u64| {
        let hash = ((ea >> 28) & 0xF_FFFF_FFFF) ^ ((ea >> 12) & 0xFFFF);
        let group = HTAB + (hash & 0x7FF) * 128;
        for i in 0..8u64 {
            let p = group + i * 16;
            if m.read_real(p, 8).unwrap() == [0; 8] {
                m.write_real(p, &((((ea >> 12) >> 11) << 7) | 1).to_be_bytes(), None).unwrap();
                m.write_real(p + 8, &(frame & 0x000F_FFFF_FFFF_F000).to_be_bytes(), None).unwrap();
                return;
            }
        }
        panic!("no free entry");
    };
    for page in [0x1000, 0x2000] {
        map(page, page);
    }
    map(EA, 0x9_0000);
    map(EA + 0x1000, 0xC_0000);
    m.write_real(0x9_0FF8, &[1, 2, 3, 4, 5, 6, 7, 8], None).unwrap();
    m.write_real(0xC_0000, &[9, 10, 11, 12, 13, 14, 15, 16], None).unwrap();
    m.write(Register::Spr(25), HTAB);
    m.write(Register::Msr, (1 << 63) | (1 << 62) | (1 << 5) | (1 << 4)); // SF TAG IR DR
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        stopped(c.send(Command::Step { count: 5 }));
        assert_eq!(c.send(Command::ReadReal { real: 0x2000, len: 4 }).unwrap(), Reply::Bytes(3u32.to_be_bytes().to_vec()), "the loop ran translated");
        let at = EA + 0xFF8;
        assert_eq!(c.send(Command::Translate { ea: at, forced: false }).unwrap(), Reply::Translation { ea: at, forced: false, real: Some(0x9_0FF8) });
        assert_eq!(c.send(Command::Translate { ea: EA + 0x1000, forced: false }).unwrap(), Reply::Translation { ea: EA + 0x1000, forced: false, real: Some(0xC_0000) });
        assert_eq!(c.send(Command::ReadEffective { ea: at, len: 16 }).unwrap(), Reply::Bytes((1..=16).collect()));
        assert_eq!(c.send(Command::ReadEffective { ea: EA + 0x1FF8, len: 16 }).unwrap_err().kind, "unmapped", "the third page is not mapped");
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(100_000));
    client.join().unwrap();
}

/// A step whose count would carry the instruction clock past its end is refused, nothing
/// executed; the pause goes on and steps again.
#[test]
fn a_step_past_the_end_of_the_instruction_clock_is_refused() {
    let (mut ipl, _dir) = harness("step-max", Some(waiting()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let c = handle.attach("test", true).unwrap();
        let at = stopped(c.send(Command::Step { count: 3 }));
        let e = c.send(Command::Step { count: u64::MAX }).unwrap_err();
        assert_eq!(e.kind, "bad-request");
        assert!(e.to_string().contains("pass the end of the instruction clock"), "{e}");
        let rec = stopped(c.send(Command::Step { count: 1 }));
        assert_eq!((rec.step, rec.pc), (at.step + 1, at.pc + 4), "nothing executed by the refused step");
        c.detach().unwrap();
    });
    let _ = ipl.run(Ea(START), Step(100_000));
    client.join().unwrap();
}
