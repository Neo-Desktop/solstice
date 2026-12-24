//! The system-level processor on a hand-built machine (no outside data): two tasks, a
//! send/receive counter, a receive that waits and is re-executed, preemption, TI; and the same
//! through the `Processor` trait (callout, stop, posted events, state round trip).

use solstice_cpu_impi::address::RealAddress;
use solstice_cpu_impi::system::{Halt, HlicLayout, Inbound, NoBus, Posted, SysImpi, VR};
use solstice_processor::{Exit, HostMailbox, Processor, ProcessorClock, RealStore};

/// HLIC's tables as these tests lay them out: the hash table at 0x8000 (256 entries), the spare
/// messages at 0x9000.
fn hlic() -> HlicLayout {
    HlicLayout { hash_table: RealAddress::new(0x8000), hash_entries: 0x100, spare_messages: RealAddress::new(0x9000), frame_word_shift: 0 }
}

const TDQ: usize = 0x1000;
const T1: usize = 0x2000; // priority 1: RECC, then TI
const T2: usize = 0x2100; // priority 2: SENDC
const CTR: usize = 0x4000;
const CODE: usize = 0x30000;

fn put48(m: &mut [u8], at: usize, v: u64) {
    m[at..at + 6].copy_from_slice(&v.to_be_bytes()[2..]);
}

fn tde(m: &mut [u8], t: usize, desc: u8, pri: u32, iar: u16, name: &str, regs: &[(usize, u64)]) {
    m[t] = desc;
    m[t + 8..t + 12].copy_from_slice(&pri.to_be_bytes());
    m[t + 0x2C..t + 0x30].copy_from_slice(&8u32.to_be_bytes()); // CC 0 (one-hot 8)
    m[t + 0x30..t + 0x32].copy_from_slice(&iar.to_be_bytes());
    put48(m, t + 0x32, VR | CODE as u64); // B0: the code segment
    for &(r, v) in regs {
        put48(m, t + 0x32 + 6 * r, v);
    }
    let n = solstice_cpu_impi::system::names::to_ebcdic(&format!("{name:<6}"));
    m[t + 0xF2..t + 0xF8].copy_from_slice(&n);
}

/// CAT+0x52 -> the prime TDQ holding T1 then T2; T1 waits on the counter at CTR (limit 1),
/// T2 sends to it; T1 (higher priority) preempts and terminates with R2 = 1234.
fn machine() -> SysImpi<NoBus> {
    machine_with(|_| {})
}

/// [`machine`] with `edit` applied to the store before it is built.
fn machine_with(edit: impl FnOnce(&mut Vec<u8>)) -> SysImpi<NoBus> {
    let mut m = vec![0u8; 1 << 20];
    put48(&mut m, 0x52, VR | TDQ as u64);
    m[TDQ] = 0x10;
    put48(&mut m, TDQ + 2, VR | T1 as u64);
    tde(
        &mut m,
        T1,
        0x08 | 0x04 | 0x01,
        1,
        0x0000,
        "TASK1",
        &[(1, VR | CTR as u64), (2, 0x1234)],
    );
    put48(&mut m, T1 + 2, VR | T2 as u64);
    tde(
        &mut m,
        T2,
        0x04 | 0x01,
        2,
        0x1000,
        "TASK2",
        &[(1, VR | CTR as u64)],
    );
    m[CTR + 10..CTR + 12].copy_from_slice(&1u16.to_be_bytes());
    // T1: RECC 000(B1),00 ; TI R2
    m[CODE..CODE + 6].copy_from_slice(&[0x67, 0x00, 0x10, 0x00, 0x0D, 0x24]);
    // T2: SENDC 000(B1),00 ; BU @1000
    m[CODE + 0x1000..CODE + 0x1008]
        .copy_from_slice(&[0x66, 0x00, 0x10, 0x00, 0x6F, 0x00, 0x10, 0x00]);
    edit(&mut m);
    SysImpi::from_image(m, hlic(), NoBus)
}

#[test]
fn a_receive_waits_a_send_wakes_and_preempts() {
    let mut c = machine();
    c.trace_on(Box::new(()));
    c.start().unwrap();
    let r = c.run_to(100);
    assert_eq!(
        r,
        Err(Halt::Terminate {
            reg: 2,
            code: 0x1234
        })
    );
    assert_eq!(
        c.cpu.steps, 4,
        "RECC (waits), SENDC, RECC again (satisfied), TI"
    );
    let lines = c.trace_lines().to_vec();
    let expect = [
        "[        0 (wait)] HLIC hand-over: prime TDQ 001000 = TASK1 TASK2",
        "[        0 TASK1 ] DISPATCH (IPL: first TDE on the prime TDQ): (wait) -> TASK1 IAR 030000",
        "[        1 TASK1 ] WAIT RECC on 004000 004000",
        "[        1 TASK2 ] DISPATCH (receive wait): TASK1 -> TASK2 IAR 031000",
        "[        2 TASK1 ] DISPATCH (preempt): TASK2 -> TASK1 IAR 030000",
        "[        4 TASK1 ] TI (terminate immediately) R2=1234",
    ];
    assert_eq!(lines, expect);
    // the counter was sent once and received once; T2 is back on the TDQ, saved past its SENDC
    assert_eq!(c.cpu.mem.u16(RealAddress::new(CTR as u32 + 8)), 0);
    assert_eq!(c.cpu.mem.u16(RealAddress::new(T2 as u32 + 0x30)), 0x1004);
    assert_eq!(c.cpu.cur.map(u64::from), Some(T1 as u64));
    assert_eq!(c.switches(), 3);
}

#[test]
fn the_processor_trait_drives_it() {
    let mut c = machine();
    c.start().unwrap();
    c.host_mut().set_deadline(2);
    match Processor::run(&mut c, 100) {
        Exit::Callout { ea, real } => {
            assert_eq!(
                (ea, real),
                (VR | 0x30000, 0x30000),
                "callout before the 3rd instruction: T1's RECC again"
            );
        }
        other => panic!("{other:?}"),
    }
    // the deadline stands until the machine moves it
    assert!(matches!(Processor::run(&mut c, 100), Exit::Callout { .. }));
    c.host_mut().set_deadline(u64::MAX);
    // save, run on, restore, and the run repeats
    let mut st = solstice_formats::state::Writer::new();
    c.save_state(&mut st);
    let st = st.into_bytes();
    let mut ms = solstice_formats::state::Writer::new();
    c.save_store(&mut ms);
    let ms = ms.into_bytes();
    let first = Processor::run(&mut c, 100);
    assert!(matches!(
        first,
        Exit::Trapped(Halt::Terminate { code: 0x1234, .. })
    ));
    let steps = c.steps();
    let mut d = machine();
    d.load_store(&mut solstice_formats::state::Reader::new(&ms, "MEM_")).unwrap();
    d.load_state(&mut solstice_formats::state::Reader::new(&st, "CPU_")).unwrap();
    assert_eq!(d.steps(), 2);
    let again = Processor::run(&mut d, 100);
    assert!(matches!(
        again,
        Exit::Trapped(Halt::Terminate { code: 0x1234, .. })
    ));
    assert_eq!(d.steps(), steps);
    assert_eq!(d.store().ram_size(), 1 << 20);
    // the clock: 4096 TOD units per step
    assert_eq!(
        d.clock().time(d.steps() + 3) - d.clock().time(d.steps()),
        3 * 4096
    );
    let mut b = [0u8; 6];
    d.store().read(T1 as u64 + 0x32 + 12, &mut b).unwrap();
    // a stop request ends the next lap before anything runs
    d.host_mut().request_stop();
    assert!(matches!(Processor::run(&mut d, 10), Exit::Stopped));
    // the disassembler
    assert_eq!(
        SysImpi::<NoBus>::disassemble(
            &[0x67, 0x00, 0x10, 0x00],
            0,
            solstice_processor::Style::Architected
        )
        .map(|x| x.1),
        Some(4)
    );
}

#[test]
fn a_posted_message_is_delivered_in_the_wait_state() {
    // no task can run (TDQ empty) but a bus message is due at step 50: the wait state skips
    // to it, HLIC takes a buffer from the CAT+0xB8 pool, EQMs it on I/O register table +0x82
    // and SENDCs +0x8A, which wakes the task waiting there
    let mut m = vec![0u8; 1 << 20];
    put48(&mut m, 0x52, VR | TDQ as u64); // empty TDQ
    put48(&mut m, 0xBA, VR | 0x5000); // free-buffer pool (empty: HLIC's own area is used)
    put48(&mut m, 0x2A, VR | 0x6000); // I/O register table
    put48(&mut m, 0x6000 + 0x82, VR | 0x6100); // its queue
    put48(&mut m, 0x6000 + 0x8A, VR | 0x6200); // its counter
    m[0x6200 + 10..0x6200 + 12].copy_from_slice(&1u16.to_be_bytes());
    // T1 waits on the counter
    m[0x6200] = 0x10;
    put48(&mut m, 0x6200 + 2, VR | T1 as u64);
    tde(
        &mut m,
        T1,
        0x04 | 0x01,
        1,
        0x0000,
        "BUSMSG",
        &[(1, VR | 0x6200), (2, 0x77)],
    );
    m[CODE..CODE + 6].copy_from_slice(&[0x67, 0x00, 0x10, 0x00, 0x0D, 0x24]);
    let mut c = SysImpi::from_image(m, hlic(), NoBus);
    c.trace_on(Box::new(()));
    c.start().unwrap();
    assert_eq!(c.cpu.cur, None);
    Processor::post(
        &mut c,
        Posted {
            due: solstice_cpu_impi::address::Step(50),
            what: Inbound::Message {
                unit: 0,
                function: 0x70,
                src: 0x9C,
                ua: 0,
                data: None,
            },
        },
    );
    assert_eq!(c.run_to(1000), Err(Halt::Terminate { reg: 2, code: 0x77 }));
    assert_eq!(c.cpu.steps, 52);
    // the SRM as HLIC built it, enqueued (descriptor bit 0x04)
    assert_eq!(
        &c.cpu.mem.ram()[0x9000..0x9000 + 0x18],
        &[0x64, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xF0, 0, 0, 0, 0, 0, 0x9C, 0, 0, 0, 0, 0x70]
    );
    let lines = c.trace_lines();
    // the empty TDQ at the hand-over dispatches nothing (no current task either: no event)
    assert_eq!(
        lines[0],
        "[        0 (wait)] HLIC hand-over: prime TDQ 001000 = "
    );
    assert_eq!(lines[1], "[       50 (wait)] BUS MSG in: SRM 009000 -> 006100 (+C F0 +E 00 +12 9C +17 70) + SENDC 006200");
    assert_eq!(
        lines[2],
        "[       50 (wait)] bus message -> SENDC 006200 wakes BUSMSG"
    );
    assert_eq!(
        lines[3],
        "[       50 BUSMSG] DISPATCH (bus message): (wait) -> BUSMSG IAR 030000"
    );
}

fn busmsg_machine() -> SysImpi<NoBus> {
    let mut m = vec![0u8; 1 << 20];
    put48(&mut m, 0x52, VR | TDQ as u64);
    put48(&mut m, 0xBA, VR | 0x5000);
    put48(&mut m, 0x2A, VR | 0x6000);
    put48(&mut m, 0x6000 + 0x82, VR | 0x6100);
    put48(&mut m, 0x6000 + 0x8A, VR | 0x6200);
    m[0x6200 + 10..0x6200 + 12].copy_from_slice(&1u16.to_be_bytes());
    m[0x6200] = 0x10;
    put48(&mut m, 0x6200 + 2, VR | T1 as u64);
    tde(&mut m, T1, 0x04 | 0x01, 1, 0x0000, "BUSMSG", &[(1, VR | 0x6200), (2, 0x77)]);
    m[CODE..CODE + 6].copy_from_slice(&[0x67, 0x00, 0x10, 0x00, 0x0D, 0x24]);
    let mut c = SysImpi::from_image(m, hlic(), NoBus);
    c.start().unwrap();
    assert_eq!(c.cpu.cur, None);
    c
}

fn post_message(c: &mut SysImpi<NoBus>, due: u64) {
    let what = Inbound::Message { unit: 0, function: 0x70, src: 0x9C, ua: 0, data: None };
    Processor::post(c, Posted { due: solstice_cpu_impi::address::Step(due), what });
}

/// Under a reference time (the host's clock) the wait state's advance to a bus event carries the
/// machine's time by the event's latency -- its steps at the instruction clock's rate, one disk
/// access at most -- and the reference with it (the skew), so no wall time passes and the
/// machine's timers see the I/O's time, as the PowerPC AS bus link's skew does.
#[test]
fn following_a_reference_time_an_advance_to_a_bus_event_carries_the_time() {
    let mut c = busmsg_machine();
    let t0 = c.cpu.clock.time;
    c.cpu.clock.follow(10_000 * 4096);
    let due = c.cpu.steps + 100_000;
    post_message(&mut c, due);
    assert_eq!(c.run_to(200_000), Err(Halt::Terminate { reg: 2, code: 0x77 }), "the event comes and wakes the task");
    let carried = solstice_cpu_impi::system::CARRY_MAX;
    assert_eq!(c.cpu.clock.skew, carried, "100,000 steps carry one disk access, 10 ms");
    assert!(c.cpu.clock.time >= t0 + carried, "the machine's time moved with the I/O");
    assert_eq!(c.cpu.clock.reference, Some(t0 + carried), "and the reference with it: no wall time passed");
}

/// A timer due before the event's time is served first: the time is carried to the timer, the
/// timer pops, and the steps do not jump to the event.
#[test]
fn following_a_reference_time_a_timer_before_the_event_comes_first() {
    let mut c = busmsg_machine();
    let t0 = c.cpu.clock.time;
    c.cpu.clock.follow(10_000 * 4096);
    let timer = t0 + 5_000 * 4096;
    c.cpu.clock.it2 = Some(timer as u128);
    let (s0, due) = (c.cpu.steps, c.cpu.steps + 10_000);
    post_message(&mut c, due);
    let _ = Processor::run(&mut c, 1);
    assert_eq!(c.cpu.clock.time, timer, "the time is carried to the timer");
    assert!(c.cpu.steps < due && c.cpu.steps <= s0 + 1, "the steps stay short of the event");
    assert_eq!(c.cpu.clock.skew, 5_000 * 4096);
}

/// The carried waits hold the machine's time at most `SKEW_MAX` ahead of the host's (issue
/// #407): an advance to a bus event at the bound carries nothing, and the wait state still
/// reaches the event.
#[test]
fn following_a_reference_time_the_carries_stop_at_the_skew_bound() {
    use solstice_cpu_impi::system::SKEW_MAX;
    let mut c = busmsg_machine();
    c.cpu.clock.follow(10_000 * 4096);
    let r0 = c.cpu.clock.reference.unwrap();
    c.cpu.clock.carry(SKEW_MAX - 4096);
    assert_eq!(c.cpu.clock.skew, SKEW_MAX - 4096);
    let due = c.cpu.steps + 100_000;
    post_message(&mut c, due);
    assert_eq!(c.run_to(200_000), Err(Halt::Terminate { reg: 2, code: 0x77 }), "the event comes and wakes the task");
    assert_eq!(c.cpu.clock.skew, SKEW_MAX, "the advance carried only what was left below the bound");
    assert_eq!(c.cpu.clock.reference, Some(r0 + SKEW_MAX));
    c.cpu.clock.carry(CARRY_MAX_UNITS);
    assert_eq!(c.cpu.clock.skew, SKEW_MAX, "nothing more is carried at the bound");
}

const CARRY_MAX_UNITS: u64 = solstice_cpu_impi::system::CARRY_MAX;

/// The host pays the skew back by half its move at each report (issue #407): the reference
/// moves on at half the host's pace, never back, until it is the host's time again, and then
/// moves with it.
#[test]
fn following_a_reference_time_the_host_pays_the_skew_back() {
    let mut c = busmsg_machine();
    c.cpu.clock.follow(10_000 * 4096);
    let h0 = 1u64 << 50;
    c.cpu.clock.host_time(h0);
    let r0 = c.cpu.clock.reference.unwrap();
    let carried = 400_000 * 4096; // 400 ms
    c.cpu.clock.carry(carried);
    assert_eq!(c.cpu.clock.reference, Some(r0 + carried));
    let ms = 1_000 * 4096;
    let mut h = h0;
    let mut last = c.cpu.clock.reference.unwrap();
    for _ in 0..1000 {
        h += ms;
        c.cpu.clock.host_time(h);
        let r = c.cpu.clock.reference.unwrap();
        assert!(r >= last + ms / 2, "the reference moves at half the host's pace at least");
        last = r;
    }
    assert_eq!(c.cpu.clock.skew, 0, "800 ms of host time paid 400 ms back");
    assert_eq!(c.cpu.clock.reference, Some(h.max(r0)), "the reference is the host's time again");
    h += ms;
    c.cpu.clock.host_time(h);
    assert_eq!(c.cpu.clock.reference, Some(h), "and moves with it");
}

/// `91 e7` divides signed: VLIC's date conversion takes -1 / 365 on day 0 of a
/// four-year cycle and needs 0, not 0xFFFFFFFF / 365.
#[test]
fn a_word_divide_is_signed() {
    // T1: W(F) = -1 ; 91 F,7,100(B0) (365) ; TI RF
    let mut c = machine_with(|m| {
        put48(m, T1 + 0x32 + 6 * 15, 0xFFFF_FFFF);
        m[CODE..CODE + 6].copy_from_slice(&[0x91, 0xF7, 0x01, 0x00, 0x0D, 0xF4]);
        m[CODE + 0x100..CODE + 0x104].copy_from_slice(&365u32.to_be_bytes());
    });
    c.start().unwrap();
    match Processor::run(&mut c, 100) {
        Exit::Trapped(Halt::Terminate { code, .. }) => assert_eq!(code, 0, "-1 / 365 = 0"),
        other => panic!("{other:?}"),
    }
}

/// Following a reference time: with every task waiting and a timer a second away, the wait goes
/// to the machine again and again and the TOD never jumps to the timer; a report of the
/// reference moves the TOD on with it (the wait state keeps the lead it took), never down; and
/// when the report reaches the timer the wait is over.
#[test]
fn following_a_reference_time_a_wait_never_jumps_the_clock() {
    // both tasks wait on the counter (T2's SENDC becomes a RECC)
    let mut c = machine_with(|m| {
        m[CODE + 0x1000..CODE + 0x1004].copy_from_slice(&[0x67, 0x00, 0x10, 0x00]);
    });
    c.start().unwrap();
    let t0 = c.cpu.clock.time;
    c.cpu.clock.follow(10_000 * 4096);
    let timer = t0 + 4_096_000_000;
    c.cpu.clock.it2 = Some(timer as u128);
    for _ in 0..3 {
        match Processor::run(&mut c, 100) {
            Exit::Idle { deadline, .. } => assert_eq!(deadline, timer),
            other => panic!("{other:?}"),
        }
    }
    assert!(c.cpu.clock.time < timer, "the TOD stays with the host's time");
    // the machine reports half a second: the TOD follows it, the lead the wait took kept
    let lead = 10_000 * 4096;
    c.clock_mut().host_time(t0 + 2_048_000_000);
    assert_eq!(c.cpu.clock.time, t0 + 2_048_000_000 + lead);
    // a report behind the TOD never lowers it
    c.clock_mut().host_time(t0 + 1_000_000_000);
    assert_eq!(c.cpu.clock.time, t0 + 2_048_000_000 + lead);
    assert!(matches!(Processor::run(&mut c, 100), Exit::Idle { deadline, .. } if deadline == timer));
    // the report reaches the timer: the wait ends, the timer pops
    c.clock_mut().host_time(timer);
    assert!(!matches!(Processor::run(&mut c, 100), Exit::Idle { .. }));
    assert!(c.cpu.clock.time >= timer);
}

/// The instruction clock's rate: the instructions of [`machine`] that tick the clock (three of
/// its four steps; the receive that waits does not) advance the TOD floor(3 * 4,096,000,000 /
/// rate) units -- 3 µs at the default, 3 / 17 µs at 17 M a second.
#[test]
fn the_instruction_clock_runs_at_its_declared_rate() {
    for (rate, units) in [(None, 3 * 4096), (Some(17_000_000u64), 3 * 4_096_000_000u64 / 17_000_000), (Some(3), 4_096_000_000)] {
        let mut c = machine();
        if let Some(r) = rate {
            c.cpu.clock.insn = solstice_cpu_impi::system::InsnClock::at_rate(r);
        }
        c.start().unwrap();
        let t0 = c.cpu.clock.time;
        assert_eq!(c.run_to(100), Err(Halt::Terminate { reg: 2, code: 0x1234 }));
        assert_eq!((c.cpu.steps, c.cpu.clock.time - t0), (4, units), "rate {rate:?}");
    }
}
