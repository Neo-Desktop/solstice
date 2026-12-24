//! The landings one by one: small 68000 sequences in the card's storage call them.

use super::*;

use crate::board::Wired;
use crate::panel::Panel;
use crate::Absent;

/// A card's board and 68000 with the stand-in, the stack at 2C00, in supervisor state.
fn rig() -> (Cpu, Board) {
    let mut firmware = vec![0u8; crate::panel::ROM_LEN];
    firmware[..2].copy_from_slice(&[0x80, 0xFE]);
    let mut cpu = Cpu::new();
    cpu.a[7] = 0x2C00;
    (cpu, Board::with_rom_stand_in(Panel::new(&firmware).unwrap()))
}

fn put(b: &mut Board, addr: u32, size: Size, v: u32) {
    b.write(addr, size, v, &mut Absent).unwrap();
}

fn get(b: &mut Board, addr: u32, size: Size) -> u32 {
    b.read(addr, size).unwrap()
}

fn code(b: &mut Board, addr: u32, words: &[u16]) {
    for (k, w) in words.iter().enumerate() {
        put(b, addr + 2 * k as u32, Size::Word, u32::from(*w));
    }
}

/// Run until the 68000 is at `until`: instructions in storage, landings in the ROM's range.
fn run(cpu: &mut Cpu, b: &mut Board, until: u32) -> Result<(), NotProvided> {
    for _ in 0..10_000 {
        if cpu.pc == until {
            return Ok(());
        }
        if cpu.pc >= crate::board::ROM_BASE {
            land(cpu, b, &mut Absent)?;
        } else {
            cpu.step(&mut Wired { board: b, system: &mut Absent }).unwrap();
        }
    }
    panic!("did not arrive at {until:#x}: at {:#x}", cpu.pc);
}

/// As a `JSR` to `landing` from just before `back`.
fn call(cpu: &mut Cpu, b: &mut Board, landing: Landing, back: u32) {
    cpu.a[7] -= 4;
    put(b, cpu.a[7], Size::Long, back);
    cpu.pc = landing.address();
}

const RTS: u16 = 0x4E75;
const RTE: u16 = 0x4E73;

#[test]
fn timer_service_loads_and_starts_the_timer() {
    let (mut cpu, mut b) = rig();
    cpu.d[0] = 0xAAAA_1234;
    call(&mut cpu, &mut b, Landing::TimerService, 0x1000);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!(get(&mut b, TIMER_LIMIT, Size::Word), 0x1234);
    assert_eq!(get(&mut b, TIMER_CONTROL, Size::Byte) & 1, 1, "running");
    assert_eq!((cpu.a[7], cpu.d[0]), (0x2C00, 0xAAAA_1234));
    // a limit of 0 leaves it held
    cpu.d[0] = 0;
    call(&mut cpu, &mut b, Landing::TimerService, 0x1000);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!(get(&mut b, TIMER_CONTROL, Size::Byte) & 1, 0);
}

#[test]
fn trap_13_runs_the_routine_a5_points_at() {
    let (mut cpu, mut b) = rig();
    put(&mut b, 0xB4, Size::Long, Landing::Trap13.address());
    code(&mut b, 0x1000, &[0x4E4D]); // TRAP #13
    put(&mut b, 0x2000, Size::Long, 0x3000);
    code(&mut b, 0x3000, &[0x7E07, RTE]); // MOVEQ #7,D7
    (cpu.pc, cpu.a[5]) = (0x1000, 0x2000);
    run(&mut cpu, &mut b, 0x1002).unwrap();
    assert_eq!((cpu.d[7], cpu.a[5], cpu.a[7]), (7, 0x3000, 0x2C00));
}

#[test]
fn timer_interrupt_calls_the_programs_routine_and_returns() {
    let (mut cpu, mut b) = rig();
    put(&mut b, SLOT_TICK, Size::Long, 0x3000);
    code(&mut b, 0x3000, &[0x7005, 0x2C40, RTS]); // MOVEQ #5,D0 ; MOVEA.L D0,A6
    // the interrupt's frame: from user state at 1000
    cpu.a[7] -= 6;
    put(&mut b, cpu.a[7], Size::Word, 0x0004);
    put(&mut b, cpu.a[7] + 2, Size::Long, 0x1000);
    (cpu.d[0], cpu.a[6], cpu.other_sp) = (0x1111_1111, 0x6666_6666, 0x7000);
    cpu.pc = Landing::TimerInterrupt.address();
    land(&mut cpu, &mut b, &mut Absent).unwrap();
    assert_eq!(cpu.pc, 0x3000);
    assert_eq!(cpu.a[7], 0x2C00 - 6 - 64 - 4, "sixteen registers and the return address");
    assert_eq!(get(&mut b, cpu.a[7], Size::Long), Landing::TimerInterruptBack.address());
    assert_eq!(get(&mut b, cpu.a[7] + 4, Size::Long), 0x1111_1111, "D0 lowest");
    assert_eq!(get(&mut b, TIMER_CONTROL, Size::Byte) & 1, 1);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!((cpu.d[0], cpu.a[6]), (0x1111_1111, 0x6666_6666), "the registers are the interrupted program's again");
    assert_eq!((cpu.sr, cpu.a[7], cpu.other_sp), (0x0004, 0x7000, 0x2C00), "back in user state");
}

/// A bus message at 5000 with this function and subcode, and the service called.
fn bus_command_rig(function: u32, subcode: u32) -> (Cpu, Board) {
    let (mut cpu, mut b) = rig();
    put(&mut b, 0x5000, Size::Long, function);
    put(&mut b, 0x5004, Size::Long, 0xE000_0000 | subcode);
    put(&mut b, 0x5008, Size::Long, 0x5555_5555);
    put(&mut b, 0x500C, Size::Long, 0xAAAA_AAAA);
    put(&mut b, SLOT_REPLY, Size::Long, 0x3000);
    code(&mut b, 0x3000, &[0x4238, 0x0600, RTS]); // CLR.B (600).W
    (cpu.d[0], cpu.d[6], cpu.d[7], cpu.a[0]) = (0x5000, 6, 7, 8);
    call(&mut cpu, &mut b, Landing::BusCommand, 0x1000);
    (cpu, b)
}

#[test]
fn bus_command_ce_answers_through_the_programs_reply_routine() {
    let (mut cpu, mut b) = bus_command_rig(0xCE, 0x80);
    land(&mut cpu, &mut b, &mut Absent).unwrap();
    assert_eq!(cpu.pc, 0x3000);
    assert_eq!(cpu.a[7], 0x2C00 - 4 - 12 - 0x20 - 4);
    assert_eq!(get(&mut b, 0x600, Size::Byte), 1, "busy until the program's routine says otherwise");
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!((cpu.d[6], cpu.d[7], cpu.a[0], cpu.a[7]), (6, 7, 8, 0x2C00));
    assert_eq!(get(&mut b, 0x604, Size::Long), 0xCE);
    assert_eq!(get(&mut b, 0x610, Size::Long), 0xAAAA_AAAA);
    assert_eq!(get(&mut b, 0x61C, Size::Long) & 0xE01F_00FF, 0x8000_00CE, "the reply's header: the function, the top bits");
    assert_eq!(get(&mut b, 0x620, Size::Long), 0xE000_2080, "the message's top bits, reply code 20, the subcode marked");
    assert_eq!((get(&mut b, 0x62F, Size::Byte), get(&mut b, 0x645, Size::Byte)), (1, 3));
    assert_eq!(get(&mut b, 0x654, Size::Long), Landing::ReplyDone.address());
}

#[test]
fn bus_command_cf_asks_the_programs_bus_routine_first() {
    for (status, reply) in [(0x0040, 0x30), (0x0000, 0x31)] {
        let (mut cpu, mut b) = bus_command_rig(0xCF, 0x80);
        // the bus routine: its status word where D0 points
        code(&mut b, BUS_ROUTINE, &[0x2040, 0x30BC, status, RTE]); // MOVEA.L D0,A0 ; MOVE.W #status,(A0)
        run(&mut cpu, &mut b, 0x1000).unwrap();
        assert_eq!(get(&mut b, 0x622, Size::Byte), reply);
        assert_eq!((cpu.d[6], cpu.d[7], cpu.a[0], cpu.a[7]), (6, 7, 8, 0x2C00));
    }
}

/// The program's bus routine: this status long where D0 points, A0-A2 kept.
fn bus_routine(b: &mut Board, status: u32) {
    code(b, BUS_ROUTINE, &[0x2640, 0x26BC, (status >> 16) as u16, status as u16, RTE]); // MOVEA.L D0,A3 ; MOVE.L #status,(A3)
}

#[test]
fn bus_command_ce_70_asks_the_bus_routine_twice_and_sends_nothing() {
    let (mut cpu, mut b) = bus_command_rig(0xCE, 0x70);
    bus_routine(&mut b, 0x0154_0000);
    put(&mut b, CE70_FLAGS, Size::Byte, 0x01);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!((cpu.d[6], cpu.d[7], cpu.a[0], cpu.a[7]), (6, 7, 8, 0x2C00));
    assert_eq!((get(&mut b, CE70_FLAGS, Size::Byte), get(&mut b, CE70_MARK, Size::Byte)), (0x11, 0x40));
    assert_eq!(get(&mut b, BUSY, Size::Byte), 0, "free again");
    // the second time: the mask
    let frame = 0x2C00 - 4 - 12 - 0x20 - 4 - 20 - CE70_FRAME;
    assert_eq!((get(&mut b, frame + 8, Size::Long), get(&mut b, frame + 0xC, Size::Long)), (1, 0xFFEF_FFFF));
    // bit 22 clear: never seen
    let (mut cpu, mut b) = bus_command_rig(0xCE, 0x70);
    bus_routine(&mut b, 0x0100_0000);
    assert!(run(&mut cpu, &mut b, 0x1000).is_err());
}

/// What the system does with the transfer described at 644: bit 7 of 644 = from the card.
fn do_transfer(b: &mut Board, system: &mut [u8], base: u32) {
    let from_card = get(b, TRANSFER, Size::Byte) & 0x80 != 0;
    let (length, card, at) = (get(b, TRANSFER_LENGTH, Size::Word), get(b, TRANSFER_CARD, Size::Long), get(b, TRANSFER_SYSTEM, Size::Long));
    for k in 0..length {
        let s = (at - base + k) as usize;
        if from_card {
            system[s] = get(b, card + k, Size::Byte) as u8;
        } else {
            put(b, card + k, Size::Byte, u32::from(system[s]));
        }
    }
}

#[test]
fn bus_test_writes_the_page_reads_it_back_checks_it_and_replies() {
    let (mut cpu, mut b) = bus_command_rig(0xCF, 0x01);
    put(&mut b, SLOT_BUS_TEST, Size::Long, Landing::BusTest.address());
    put(&mut b, BUS_TEST_STATE, Size::Long, 0xFFFF_FFFF);
    bus_routine(&mut b, 0x0154_0000);
    code(&mut b, TRANSFER_ROUTINE, &[0x4294, RTE]); // CLR.L (A4): taken
    code(&mut b, SEND_ROUTINE, &[0x4294, 0x4278, 0x0632, RTE]); // CLR.L (A4) ; CLR.W (632).W
    let base = 0xAAAA_AAAA;
    let mut system = vec![0x55u8; 0x400];
    run(&mut cpu, &mut b, 0x1000).unwrap();
    let mut transfers = 0;
    while get(&mut b, BUSY, Size::Byte) != 0 {
        assert!(transfers < 20, "the test does not end");
        do_transfer(&mut b, &mut system, base);
        transfers += 1;
        let end = Landing::at(get(&mut b, TRANSFER_END, Size::Long)).unwrap();
        call(&mut cpu, &mut b, end, 0x1000);
        run(&mut cpu, &mut b, 0x1000).unwrap();
        assert_eq!(cpu.a[7], 0x2C00);
    }
    assert_eq!(transfers, 10, "the page out, eight pieces of the pattern, the page back");
    assert_eq!(get(&mut b, BUS_TEST_STATE, Size::Long), 0x0200_0048, "eight pieces sent, the last step 4");
    assert_eq!(crc(&system[..0x200], 0xFFFF), BUS_TEST_CHECK, "the page the system holds gives the ROM's check");
    assert_eq!(get(&mut b, REPLY + REPLY_OUTCOME, Size::Word), 0);
    assert_eq!((cpu.d[6], cpu.d[7], cpu.a[0]), (6, 7, 8));
    // a transfer the program does not take: not provided
    let (mut cpu, mut b) = bus_command_rig(0xCF, 0x01);
    put(&mut b, SLOT_BUS_TEST, Size::Long, Landing::BusTest.address());
    bus_routine(&mut b, 0x0154_0000);
    code(&mut b, TRANSFER_ROUTINE, &[0x7001, 0x2880, RTE]); // MOVEQ #1,D0 ; MOVE.L D0,(A4)
    assert!(run(&mut cpu, &mut b, 0x1000).is_err());
}

#[test]
fn bus_command_leaves_what_it_does_not_have() {
    for (function, subcode) in [(0xCE, 0x00), (0xCE, 0x20)] {
        let (mut cpu, mut b) = bus_command_rig(function, subcode);
        assert!(land(&mut cpu, &mut b, &mut Absent).is_err());
    }
    for subcode in [0x00, 0x02, 0x03, 0x20, 0x23] {
        let (mut cpu, mut b) = bus_command_rig(0xCF, subcode);
        bus_routine(&mut b, 0);
        assert!(run(&mut cpu, &mut b, 0x1000).is_err());
    }
    // a message for another unit is not the service's: straight back
    let (mut cpu, mut b) = bus_command_rig(0x0001_00CE, 0x80);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!((get(&mut b, 0x600, Size::Byte), cpu.a[7]), (0, 0x2C00));
    // CC and CD are taken and dropped
    let (mut cpu, mut b) = bus_command_rig(0xCC, 0x80);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!(get(&mut b, 0x600, Size::Byte), 0);
}

#[test]
fn slot_allocate_gives_out_the_next_free_slot() {
    let (mut cpu, mut b) = rig();
    for n in 0..32 {
        put(&mut b, 0x2C80 + 0x40 * n, Size::Byte, 1);
    }
    put(&mut b, 0x502, Size::Word, 0x1F);
    for slot in [0, 1] {
        cpu.d[0] = 0x5000;
        call(&mut cpu, &mut b, Landing::SlotAllocate, 0x1000);
        run(&mut cpu, &mut b, 0x1000).unwrap();
        assert_eq!((get(&mut b, 0x5000, Size::Word), get(&mut b, 0x5002, Size::Word)), (slot, 0));
        let base = 0x2C80 + 0x40 * slot;
        assert_eq!((get(&mut b, base, Size::Long), get(&mut b, base + 4, Size::Long)), (0x0200_0000, 0x1C00_300F));
        assert_eq!(get(&mut b, base + 0x3E, Size::Word), 0xFFFF);
        assert_eq!(get(&mut b, 0x502, Size::Word), slot);
    }
    // the next one taken already: not provided
    put(&mut b, 0x2C80 + 0x80, Size::Byte, 2);
    cpu.d[0] = 0x5000;
    call(&mut cpu, &mut b, Landing::SlotAllocate, 0x1000);
    assert!(run(&mut cpu, &mut b, 0x1000).is_err());
}

#[test]
fn identification_of_the_base_card() {
    let (mut cpu, mut b) = rig();
    // the header
    put(&mut b, 0x5008, Size::Long, 0x0000_1234);
    (cpu.d[0], cpu.a[0]) = (0x5000, 0x77);
    call(&mut cpu, &mut b, Landing::IdHeader, 0x1000);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!((get(&mut b, 0x500E, Size::Word), cpu.a[0], cpu.d[0]), (0, 0x77, u32::from(CRC_GOOD)));
    assert_eq!((get(&mut b, ID_HEADER + 8, Size::Byte), get(&mut b, ID_HEADER + 2, Size::Word)), (u32::from(CLASS), 1));
    // VP: from the card's storage
    put(&mut b, VPD, Size::Long, 0x2507_0001);
    for (at, v) in [(0x5000, 0x6000), (0x5004, 4), (0x5008, 0)] {
        put(&mut b, at, Size::Long, v);
    }
    put(&mut b, 0x500C, Size::Word, u32::from(KEY_VP));
    cpu.d[0] = 0x5000;
    call(&mut cpu, &mut b, Landing::IdRecord, 0x1000);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!((get(&mut b, 0x6000, Size::Long), get(&mut b, 0x500E, Size::Word)), (0x2507_0001, 0));
    // found by its key
    cpu.d[0] = 0x5000;
    call(&mut cpu, &mut b, Landing::IdFind, 0x1000);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!((get(&mut b, 0x500E, Size::Word), get(&mut b, ID_RECORD + 8, Size::Word)), (0, u32::from(KEY_VP)));
    // another key: the base card has no such record
    put(&mut b, 0x500C, Size::Word, 0xC3D6);
    cpu.d[0] = 0x5000;
    call(&mut cpu, &mut b, Landing::IdRecord, 0x1000);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!(get(&mut b, 0x500E, Size::Word), u32::from(NOT_FOUND));
    // an adapter position nothing answered in
    put(&mut b, 0x5008, Size::Long, 0x0010_0000);
    cpu.d[0] = 0x5000;
    call(&mut cpu, &mut b, Landing::IdHeader, 0x1000);
    run(&mut cpu, &mut b, 0x1000).unwrap();
    assert_eq!(get(&mut b, 0x500E, Size::Word), u32::from(NO_ADAPTER));
}

#[test]
fn what_the_stand_in_does_not_have_stops_and_says_so() {
    let (mut cpu, mut b) = rig();
    call(&mut cpu, &mut b, Landing::Other, 0x1234);
    let e = land(&mut cpu, &mut b, &mut Absent).unwrap_err();
    assert_eq!((e.pc, e.caller), (Landing::Other.address(), 0x1234));
    cpu.pc = crate::board::ROM_BASE + 0x9000;
    assert!(land(&mut cpu, &mut b, &mut Absent).is_err());
    assert!(b.read(crate::board::ROM_BASE + 0x7538, Size::Byte).is_err(), "no ROM to read");
    assert_eq!(b.read(crate::board::ROM_BASE + 4, Size::Long), Ok(Landing::Reset.address()));
}

#[test]
fn landing_addresses_round_trip() {
    for l in ALL {
        assert_eq!(Landing::at(l.address()), Some(l));
    }
    assert_eq!(Landing::at(LANDINGS + 2), None);
    assert_eq!(Landing::at(LANDINGS + 4 * ALL.len() as u32), None);
    assert_eq!(Landing::at(crate::board::ROM_BASE), None);
}

#[test]
fn identification_header_checks() {
    let d = identification();
    assert_eq!(crc(&d[..16], 0xFFFF), CRC_GOOD);
    assert_eq!((d[1], d[3], d[8], d[9]), (1, 1, CLASS, 0));
    assert_eq!(&d[24..26], &KEY_VP.to_be_bytes());
}

#[test]
fn pointer_table_slots() {
    let t = pointer_table();
    let at = |a: u32| t[((a - 0x400) / 4) as usize];
    assert_eq!(at(0x400), at(0x4A0), "empty slots compare equal");
    assert_eq!(at(0x458), Slot::To(Landing::TimerService));
    assert_eq!(at(0x4B8), Slot::Value(0x1280));
    assert_eq!(at(0x424), Slot::Value(0x20_0000));
    assert_eq!(at(SLOT_BUS_TEST), Slot::To(Landing::BusTest));
}
