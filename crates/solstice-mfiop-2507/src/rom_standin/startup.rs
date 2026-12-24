//! The stand-in's start-up: what the ROM does between the 68000's reset (or the program's jump
//! back for a re-IPL) and its jump into the card's program.
//!
//! The ROM tests the card for about a minute, asks the panel for the IPL the operator chose,
//! scans the disk bus, reads the card's program from the disk or the tape, and leaves the
//! card's storage and devices in the state the program starts from.  The stand-in performs
//! none of the tests: it waits their time, reports the same progress to the panel, issues
//! the same commands to the devices, and leaves the same state.
//!
//! Times are from the 68000's reset.  A step is taken when its time has come; between steps
//! the landing waits ([`Landed::waiting`]).

use super::*;
use crate::Time;

/// The start-up under way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Startup {
    /// The card's time at the reset.
    pub t0: Time,
    pub step: u8,
    /// How far the step has come: its own count.
    pub part: u32,
    /// A device operation of the step is under way.
    pub busy: bool,
    /// Progress frames sent.
    pub sent: u8,
    /// The tape load: where the next record goes and how many bytes are still to come.
    pub to: u32,
    pub left: u32,
}

const MS: u64 = 1_000_000;

/// The progress frames the ROM sends the panel (`C1 kk B1 tt`): when, and the test `tt`; `kk`
/// counts the frames of one test.
const PROGRESS: [(u64, u8); 17] = [
    (1_145, 0x22),
    (1_148, 0x11),
    (4_294, 0x11),
    (10_585, 0x11),
    (16_876, 0x11),
    (20_022, 0x11),
    (26_313, 0x11),
    (32_604, 0x11),
    (35_750, 0x11),
    (42_041, 0x11),
    (48_399, 0x11),
    (49_963, 0x12),
    (53_074, 0x85),
    (54_074, 0x85),
    (55_074, 0x81),
    (56_074, 0x90),
    (57_074, 0x90),
];

/// When the steps begin (ms from the reset).
/// The ROM runs the panel link's time-out count from its first tests to here.
const AT_LINK_COUNTED: u64 = 425;
const AT_PANEL: u64 = 545;
const AT_STORAGE: u64 = 49_962;
const AT_SCAN: u64 = 55_270;

const B: Size = Size::Byte;
const W: Size = Size::Word;

/// Registers as the ROM's first tests leave them.
const EARLY: [(u32, Size, u32); 16] = [
    (0x40_83F0, W, 0),
    (0x40_83F2, W, 0),
    (0x40_83F8, W, 0),
    (0x40_83FA, W, 0),
    (0x40_83F4, W, 0xC100),
    (0x40_83F6, W, 0xB100),
    (0x40_4005, B, 0),
    (0x40_0002, B, 0),
    (0x40_0000, B, 0xFF),
    (0x40_0003, B, 0x80),
    (0x40_3002, B, 0),
    (0x40_3000, B, 0xFF),
    (0x40_0006, B, 0x14),
    (0x40_0004, B, 0xFF),
    (0x40_3003, B, 0x08),
    (0x40_3003, B, 0x10),
];

/// Registers as the tests after the storage test leave them.  The real-time clock's eight
/// holding registers (`406011`-`40601F`) are not among them: they are the chip's
/// battery-backed storage, and the card's program keeps state there across power-offs (its
/// leap-day flag, `406013` bit 1; the timed power-on's time).  A start-up that cleared them
/// would make the program put the clock back a day at every IPL in a leap year or the year
/// after one (#413).
const MIDDLE: [(u32, Size, u32); 28] = [
    (0x40_1011, B, 0xFF),
    (0x40_100F, B, 0),
    (0x40_1012, W, 0x7FFF),
    (0x40_8448, W, 0),
    (0x40_844A, W, 0),
    (0x40_84B4, B, 0),
    (0x40_8420, W, 0),
    (0x40_8424, W, 0),
    (0x40_8428, W, 0),
    (0x40_842C, W, 0),
    (0x40_8430, W, 0),
    (0x40_8434, W, 0),
    (0x40_8438, W, 0),
    (0x40_8408, B, 0xFE),
    (0x40_1003, B, 0x88),
    (0x40_10FF, B, 2),
    (0x40_1001, B, 0x0A),
    (0x40_100A, W, 0xFFFF),
    (0x40_0001, B, 0x10),
    (0x40_4003, B, 0),
    (0x40_3001, B, 2),
    (0x40_5400, B, 0xFF),
    (0x40_83FC, W, 0),
    (0x40_1008, W, 0x1FF),
    (0x41_800E, B, 0),
    (0x41_800F, B, 0),
    (0x41_800D, B, 3),
    (0x41_800C, B, 0),
];

/// The last DMA channel's test and the bus adapter's set-up, just before the load.
const LATE: [(u32, Size, u32); 33] = [
    (0x41_8001, B, 0),
    (0x41_800B, B, 0),
    (0x40_8408, W, 0xFE00),
    (0x40_84B0, B, 0x20),
    (0x40_8440, W, 0),
    (0x40_8442, W, 0x0C),
    (0x40_8470, W, 0x10),
    (0x40_84B6, W, 0x100),
    (0x40_8442, W, 0),
    (0x40_8470, W, 0),
    (0x40_8490, B, 0x3F),
    (0x40_8470, W, 0x10),
    (0x40_8442, W, 0x80),
    (0x40_84B6, W, 0x100),
    (0x40_8442, W, 0x7C),
    (0x40_8470, W, 0),
    (0x40_8490, B, 0x3F),
    (0x40_100D, B, 7),
    (0x40_1019, B, 0),
    (0x40_841E, W, 0),
    (0x40_8400, W, 0),
    (0x40_8402, W, 0xCC00),
    (0x40_8404, W, 0),
    (0x40_8406, W, 0xD000),
    (0x40_8408, W, 0xFF78),
    (0x40_841E, W, 0x1C),
    (0x40_8416, W, 0xFEFF),
    (0x40_8414, W, 0xC000),
    (0x40_841D, B, 0xF5),
    (0x40_8411, B, 0x14),
    (0x40_8410, B, 1),
    (0x40_83FE, W, 0x1811),
    (0x40_8408, W, 0xFF78),
];

/// The card's status word, and the bits start-up sets in it as it goes.
const STATUS: u32 = 0x40_83FE;
/// The panel link.
const LINK_DATA: u32 = 0x40_4001;
const LINK_STATUS: u32 = 0x40_4003;
const LINK_CONTROL: u32 = 0x40_4005;
/// Where the ROM keeps the panel's answers and the link's registers as found: in the bus
/// adapter's buffer, until storage is set up.
const REQUEST_KEPT: u32 = 0x40_8300;
/// The IPL request in storage (twelve bytes), and what start-up derives from it.
const IPL_REQUEST: u32 = 0xA94;
const IPL_FLAGS: u32 = 0xA80;
const LOAD_ID: u32 = 0xA88;
/// The card's own program.
const PROGRAM: u32 = 0x8174_0702;
const LOAD_AT: u32 = 0x4000;
/// The device table.
const TABLE: u32 = 0x1280;
/// The scan's maps by target: answered, operational, a disk.
const ANSWERED: u32 = 0x1801;
const OPERATIONAL: u32 = 0x1802;
const DISKS: u32 = 0x1803;

fn due(at: &At, s: &Startup, ms: u64) -> bool {
    at.board.now >= s.t0.after(ms * MS)
}

/// One arrival at the reset landing.
pub(super) fn step(at: &mut At) -> Done {
    let mut s = match at.state.startup.take() {
        Some(s) => s,
        None => Startup { t0: at.board.now, ..Startup::default() },
    };
    let done = run(at, &mut s);
    if !matches!(done, Ok(Landed { waiting: false, .. })) {
        at.state.startup = Some(s);
    }
    done
}

fn run(at: &mut At, s: &mut Startup) -> Done {
    // the progress frames whose time has come
    while let Some(&(ms, test)) = PROGRESS.get(usize::from(s.sent)) {
        if !due(at, s, ms) {
            break;
        }
        progress(at, test)?;
        s.sent += 1;
    }
    loop {
        match s.step {
            0 => {
                at.cpu.set_sr(0x2700);
                at.cpu.a[7] = START_STACK;
                let (status, control) = (at.b(LINK_STATUS)?, at.b(LINK_CONTROL)?);
                at.set_b(REQUEST_KEPT + 8, status)?;
                buffer_pattern(at)?;
                at.set_b(REQUEST_KEPT + 8, status)?;
                at.set_b(REQUEST_KEPT + 9, control)?;
                at.set_w(REQUEST_KEPT + 10, 0)?;
                for (addr, size, v) in EARLY {
                    at.write(addr, size, v)?;
                }
                at.set_w(STATUS, 0x0411)?;
                s.step = 1;
            }
            1 | 3 => {
                if s.step == 1 && s.part == 0 && due(at, s, AT_LINK_COUNTED) {
                    at.set_b(0x40_3001, 0x10)?;
                    s.part = 1;
                }
                if !due(at, s, AT_PANEL) {
                    return Ok(WAITING);
                }
                // ask the panel: 02 = its state (the keylock, the IPL type), then 04
                if s.step == 1 {
                    for _ in 0..4 {
                        at.b(LINK_DATA)?;
                    }
                    at.b(LINK_STATUS)?;
                    at.b(LINK_STATUS)?;
                }
                for b in [if s.step == 1 { 2 } else { 4 }, 0, 0, 0] {
                    at.set_b(LINK_DATA, b)?;
                }
                at.b(LINK_STATUS)?;
                s.part = 0;
                s.step += 1;
            }
            2 | 4 => {
                if at.b(LINK_STATUS)? & 0x80 == 0 {
                    s.part += 1;
                    if at.board.now > s.t0.after((AT_PANEL + 5_000) * MS) {
                        return Err(at.not("start-up: the panel did not answer the ROM's question"));
                    }
                    return Ok(WAITING);
                }
                let line = at.b(0x40_0001)?;
                let to = REQUEST_KEPT + if s.step == 2 { 0 } else { 4 };
                for k in 0..4 {
                    let b = at.b(LINK_DATA)?;
                    at.set_b(to + k, b)?;
                }
                at.b(LINK_STATUS)?;
                at.set_b(0x40_0001, line | 0x10)?;
                at.b(0x40_0001)?;
                if s.step == 4 {
                    let status = at.w(STATUS)?;
                    at.set_w(STATUS, status | 0x1000)?;
                }
                s.step += 1;
            }
            5 => {
                // the storage test's time
                if !due(at, s, AT_STORAGE) {
                    return Ok(WAITING);
                }
                let status = at.w(STATUS)?;
                if status & 0x0300 != 0 {
                    return Err(at.not("start-up with storage to keep (bits 8 and 9 of 4083FE)"));
                }
                at.set_w(STATUS, status | 0x0800)?;
                // the check logic first: storage written from here on gets its check bits
                at.set_b(0x40_1001, 0x0A)?;
                at.set_b(0x40_100D, 3)?;
                storage(at)?;
                for (addr, size, v) in MIDDLE {
                    at.write(addr, size, v)?;
                }
                s.step = 6;
            }
            6 => {
                if !due(at, s, AT_SCAN) {
                    return Ok(WAITING);
                }
                scan_begin(at)?;
                s.step = 7;
            }
            7 => {
                // the last of the controller's own tests: its registers keep its command block
                if ended(at, 0, true)?.is_none() {
                    return Ok(WAITING);
                }
                at.set_b(0x41_8001, 0x20)?;
                at.set_b(0x41_8001, 0x60)?;
                (s.part, s.busy) = (0, false);
                s.step = 8;
            }
            8 => match scan(at, s)? {
                Poll::Waiting => return Ok(WAITING),
                Poll::Done => {
                    tables(at)?;
                    at.set_b(TIMER_CONTROL, TIMER_HOLD)?;
                    at.set_w(TIMER_LIMIT, 0)?;
                    for (addr, size, v) in LATE {
                        at.write(addr, size, v)?;
                    }
                    bus_work_area(at)?;
                    let flags = at.b(0x6CE)?;
                    at.set_b(0x6CE, flags | 0x80)?;
                    at.set_b(0x40_83FA, 0xF0)?;
                    s.part = 0;
                    s.step = 9;
                }
            },
            9 => match load(at, s)? {
                Poll::Waiting => return Ok(WAITING),
                Poll::Done => {
                    hand_over(at)?;
                    return Ok(Landed { waiting: false, instructions: 100 });
                }
            },
            _ => return Err(at.not("start-up: a step it does not have")),
        }
    }
}

/// A progress frame to the panel for `test`, as the ROM's routine sends it: `C1`, the count
/// of this test's frames, `B1`, the test.  The frame's bytes stay in `4083F4-4083F7`.
fn progress(at: &mut At, test: u8) -> Result<(), NotProvided> {
    at.set_b(0x40_83FA, u32::from(test))?;
    if at.b(0x40_83F7)? != u32::from(test) {
        at.set_b(0x40_83F7, u32::from(test))?;
        at.set_b(0x40_83F5, 0)?;
    } else {
        let n = at.b(0x40_83F5)?;
        at.set_b(0x40_83F5, n + 1)?;
    }
    at.b(LINK_STATUS)?;
    for k in 0..4 {
        let b = at.b(0x40_83F4 + k)?;
        at.set_b(LINK_DATA, b)?;
    }
    at.b(LINK_STATUS)?;
    Ok(())
}

fn fill(at: &mut At, from: u32, to: u32, v: u32) -> Result<(), NotProvided> {
    for a in (from..to).step_by(4) {
        at.set_l(a, v)?;
    }
    Ok(())
}

/// Where the ROM leaves the system's record (the nonvolatile storage's bank 2) in storage.
const SYSTEM_RECORD: u32 = 0xA14;

/// The card's storage as start-up leaves it, before the scan and the load.
fn storage(at: &mut At) -> Result<(), NotProvided> {
    for a in (0x0C..0x400).step_by(4) {
        let l = match a {
            0x64 => Landing::TimerInterrupt,
            0x70 => Landing::Other,
            0xB4 => Landing::Trap13,
            _ => Landing::NoRoutine,
        };
        at.set_l(a, l.address())?;
    }
    for (k, slot) in pointer_table().iter().enumerate() {
        let v = match slot {
            Slot::To(l) => l.address(),
            Slot::Value(v) => *v,
        };
        at.set_l(0x400 + 4 * k as u32, v)?;
    }
    fill(at, 0x500, 0x6C0, u32::MAX)?;
    at.set_w(0x502, 0x1F)?;
    at.set_l(0x600, 0)?;
    at.set_b(0x680, 0x0F)?;
    fill(at, 0x6C0, 0x700, 0)?;
    fill(at, 0x700, 0xA00, u32::MAX)?;
    fill(at, 0xA00, 0xAC0, 0)?;
    // the system's record, recalled from the nonvolatile storage's second bank to where the
    // program and the system read it: the serial number, the machine type and the model.  A
    // bank that does not read leaves the area zero, as the status blocks beside it are.
    if let Ok(record) = crate::records::decode(&at.board.nvram.copy()[crate::records::BANK..]) {
        for (k, b) in record.iter().enumerate() {
            at.set_b(SYSTEM_RECORD + k as u32, u32::from(*b))?;
        }
    }
    fill(at, 0xAC0, 0xB00, u32::MAX)?;
    fill(at, 0xB00, 0xC00, 0)?;
    at.set_b(0xB42, 0x1A)?;
    fill(at, 0xC00, 0x1280, u32::MAX)?;
    fill(at, 0x1280, 0x1480, 0)?;
    at.set_l(TABLE, 0xFFFF_8000)?;
    fill(at, 0x1480, 0x3B00, u32::MAX)?;
    fill(at, 0x1800, 0x1808, 0)?;
    at.set_w(0x1806, 0xFFFF)?;
    fill(at, 0x2C80, 0x3480, 0)?;
    for n in 0..32 {
        at.set_b(0x2C80 + 0x40 * n, 1)?;
    }
    fill(at, VPD, 0x3B80, 0)?;
    at.set_l(VPD, 0x2507_0001)?;
    at.set_l(VPD + 4, PROGRAM)?;
    fill(at, 0x3B80, crate::board::RAM_LEN, u32::MAX)?;
    // the IPL request: the panel's answers and the link's registers as found
    for k in 0..12 {
        let b = at.b(REQUEST_KEPT + k)?;
        at.set_b(IPL_REQUEST + k, b)?;
    }
    at.set_b(IPL_REQUEST + 10, 1)?;
    let kind = at.b(IPL_REQUEST + 2)?;
    let mut flags = (kind & 0x0C) << 4 & 0xFF;
    let mut load = PROGRAM;
    match kind & 3 {
        1 => load |= 0x8000,
        2 => load |= 0x4000,
        3 => flags |= 2,
        _ => {}
    }
    at.set_b(IPL_FLAGS, flags)?;
    at.set_b(0xA83, 0x10)?;
    at.set_b(0xA8E, 4)?;
    at.set_l(LOAD_ID, load)
}

/// The system-bus driver's work area, which the program's own driver goes on with.
fn bus_work_area(at: &mut At) -> Result<(), NotProvided> {
    for (at_, target) in [(0x3EE4, Landing::Other), (0x3EEC, Landing::Other), (0x3EF4, Landing::Other)] {
        at.set_w(at_, 0x4EF9)?;
        at.set_l(at_ + 2, target.address())?;
    }
    for n in 1..=11 {
        let slot = 0x3DFA + 0x14 * n;
        at.set_w(slot, 0)?;
        at.set_w(slot + 2, 0)?;
        at.set_w(slot + 4, 0xFFFF)?;
    }
    for k in 0..7 {
        at.set_w(0x3F20 + 2 * k, 0x8000 >> k)?;
    }
    at.set_w(0x3F30, 0x0100)?;
    at.set_w(0x3F34, 0x0040)?;
    at.set_l(0x3F48, u32::MAX)?;
    at.set_w(0x3F3C, 0)?;
    at.set_b(0x3EE0, 0)?;
    at.set_b(0x3EE1, 0)?;
    at.set_b(0x3EE2, 0)?;
    at.set_b(0x3EE3, 1)?;
    fill(at, 0x3F0C, 0x3F1C, 0)?;
    at.set_w(0x3F1C, 0xCC00)?;
    at.set_w(0x3F38, 0xD400)?;
    at.set_b(0x3F4E, 0)?;
    at.set_b(0x3F4F, 0)?;
    at.set_l(0x3F50, 1)?;
    at.set_b(0x3F54, 0)?;
    at.set_b(0x3F56, 0)
}

/// A target's command window in the controller's shared storage, its bit in the
/// controller's registers and its DMA channel's registers.
fn window(t: u32) -> u32 {
    SHARED + 0x600 + 0x400 * t
}

fn target_bit(t: u32) -> u32 {
    0x40 >> t
}

/// The model of a command block the ROM keeps 0x100 above each window: where the command,
/// the data ring, the header area and the status byte are in the shared storage.
fn scan_begin(at: &mut At) -> Result<(), NotProvided> {
    at.set_b(0x41_8001, 0x60)?;
    for t in 0..7 {
        let w = 0x600 + 0x400 * t;
        let model = window(t) + 0x100;
        for k in (0..0x20).step_by(4) {
            at.set_l(model + k, 0)?;
        }
        at.set_w(model, w + 0x1E)?;
        at.set_w(model + 4, 0x2000 + 0x800 * t)?;
        at.set_w(model + 8, 0x2000 + 0x800 * t)?;
        at.set_w(model + 0x0C, 0x400 * (t + 1))?;
        at.set_w(model + 0x10, 0x400 * (t + 1))?;
        at.set_w(model + 0x14, w + 0x1A)?;
    }
    // an operation of the controller's own on the first window: 0x200 bytes and an 8-byte
    // header from its shared storage to the DMA channel
    let w = window(0);
    for k in 0..0x16 {
        let b = at.b(w + 0x100 + k)?;
        at.set_b(w + k, b)?;
    }
    for k in 0x16..0x28 {
        at.set_b(w + k, 0)?;
    }
    at.set_w(w + 6, 0x200)?;
    at.set_w(w + 0x0E, 8)?;
    at.set_b(w + 0x18, 0x10)?;
    at.set_b(CHANNEL_CONTROL, 0x23)?;
    at.set_b(CHANNEL_ADDRESS + 1, 0)?;
    at.set_w(CHANNEL_ADDRESS + 2, SENSE_AT)?;
    at.set_w(CHANNEL_COUNT, 0x208)?;
    at.set_w(CHANNEL_START, 0x8000)?;
    at.set_b(0x41_8000, target_bit(0))
}

/// The bus adapter's buffer as the ROM's tests leave it: a three-byte pattern through the
/// DMA channels' buffers, each word's own address in the rest, and three longs of the ROM's.
fn buffer_pattern(at: &mut At) -> Result<(), NotProvided> {
    const BUFFER: u32 = 0x40_8000;
    for o in 0..0x1C0u32 {
        at.set_b(BUFFER + o, [0xDB, 0x6D, 0xB6][((o + o / 64) % 3) as usize])?;
    }
    for o in (0x1C0..0x3F0u32).step_by(2) {
        at.set_w(BUFFER + o, if (0x200..0x240).contains(&o) { 0xFFFF } else { 0x8000 | o })?;
    }
    at.set_l(BUFFER + 0x3C0, u32::MAX)?;
    at.set_l(BUFFER + 0x3C4, 0x2FC)?;
    at.set_l(BUFFER + 0x3C8, 0x400)
}

/// Give target `t` a command: `data` = where its bytes go in storage and how many at most.
fn issue(at: &mut At, t: u32, command: &[u8], data: Option<(u32, u32)>) -> Result<(), NotProvided> {
    issue_as(at, t, command, data, true)
}

/// As [`issue`]; `scan` = the DMA channel set up the way the scan does it (its address as a
/// byte and a word, control 23), else the way the loads do it (a long, control 20).
fn issue_as(at: &mut At, t: u32, command: &[u8], data: Option<(u32, u32)>, scan: bool) -> Result<(), NotProvided> {
    let w = window(t);
    for k in 0..0x16 {
        let b = at.b(w + 0x100 + k)?;
        at.set_b(w + k, b)?;
    }
    for k in 0x16..0x28 {
        at.set_b(w + k, 0)?;
    }
    at.set_w(w + 2, 6)?;
    let count = data.map_or(0, |d| d.1);
    at.set_w(w + 6, count)?;
    at.set_w(w + 0x0A, count)?;
    at.set_b(w + 0x18, if data.is_some() { 0x1C } else if scan { 0x0C } else { 0x08 })?;
    at.set_w(w + 0x1A, 0xAAAA)?;
    for (k, b) in command.iter().enumerate() {
        at.set_b(w + 0x1E + k as u32, u32::from(*b))?;
    }
    match data {
        Some((to, count)) if scan => {
            at.set_b(CHANNEL_CONTROL + 2 * t, 0x23)?;
            at.set_b(CHANNEL_ADDRESS + 4 * t + 1, 0)?;
            at.set_w(CHANNEL_ADDRESS + 4 * t + 2, to)?;
            at.set_w(CHANNEL_COUNT + 2 * t, count)?;
            at.set_w(CHANNEL_START, 0x8000 >> t)?;
        }
        Some((to, count)) => {
            at.set_l(CHANNEL_ADDRESS + 4 * t, to)?;
            at.set_w(CHANNEL_COUNT + 2 * t, count)?;
            at.set_b(CHANNEL_CONTROL + 2 * t, 0x20)?;
            at.set_w(CHANNEL_START, 0x8000 >> t)?;
        }
        None => {}
    }
    at.set_b(0x41_8000, target_bit(t))
}

/// How a command ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// The target's status byte.
    Status(u32),
    NoTarget,
}

/// The command given to `t`, if it has ended: its bits dropped as the ROM drops them.
fn ended(at: &mut At, t: u32, data: bool) -> Result<Option<Ended>, NotProvided> {
    if at.b(0x41_8002)? & target_bit(t) == 0 {
        return Ok(None);
    }
    at.b(0x41_8006)?;
    let who = at.b(0x41_8007)?;
    at.b(0x41_8003)?;
    at.set_b(0x41_8006, 0xFF)?;
    at.set_b(0x41_8007, 0xF8)?;
    at.set_b(0x41_8003, target_bit(t))?;
    at.set_b(0x41_8002, target_bit(t))?;
    at.set_b(0x41_8008, 0x7F)?;
    if who & 0x40 != 0 {
        return Ok(Some(Ended::NoTarget));
    }
    if data {
        let channel = at.b(CHANNEL_STATUS + 2 * t)?;
        at.set_b(CHANNEL_STATUS + 2 * t, channel)?;
    }
    let status = at.b(window(t) + 0x1A)?;
    Ok(Some(Ended::Status(status)))
}

/// A command's bytes, and where its data go in storage and how many at most.
type Command = (&'static [u8], Option<(u32, u32)>);

const INQUIRY_SHORT: [u8; 6] = [0x12, 0, 0, 0, 2, 0];
const INQUIRY: [u8; 6] = [0x12, 0, 0, 0, 0x80, 0];
const TEST_UNIT_READY: [u8; 6] = [0; 6];
const REQUEST_SENSE: [u8; 6] = [3, 0, 0, 0, 0x0D, 0];
const SEND_DIAGNOSTIC: [u8; 6] = [0x1D, 4, 0, 0, 0, 0];
/// Where the ROM takes a tape's sense bytes.
const SENSE_AT: u32 = 0xAC00;

fn area(t: u32) -> u32 {
    0x1480 + 0x80 * t
}

/// The disk bus scan.  `s.part` = the pass (bits 8-9), the target (bits 4-6) and the stage of
/// the target's commands (bits 0-3).
fn scan(at: &mut At, s: &mut Startup) -> Result<Poll, NotProvided> {
    loop {
        let (pass, t, stage) = (s.part >> 8, s.part >> 4 & 7, s.part & 0xF);
        let next_target = |s: &mut Startup| {
            s.part = if t == 6 { (pass + 1) << 8 } else { pass << 8 | (t + 1) << 4 };
            s.busy = false;
        };
        let answered = at.b(ANSWERED)? & 1 << t != 0;
        let disk = at.b(DISKS)? & 1 << t != 0;
        // the command of this pass, target and stage; none = on to the next target
        let command: Option<Command> = match (pass, stage) {
            (0, 0 | 1) => Some((&INQUIRY_SHORT, Some((area(t), 2)))),
            (0, 2 | 4) => Some((&TEST_UNIT_READY, None)),
            (0, 3 | 5) => Some((&REQUEST_SENSE, Some((SENSE_AT, 0x0D)))),
            (1, 0) if answered && disk => Some((&TEST_UNIT_READY, None)),
            (1, 1) if answered && disk => Some((&SEND_DIAGNOSTIC, None)),
            (2, 0) if answered => Some((&INQUIRY, Some((area(t), 0x80)))),
            (3, _) => return Ok(Poll::Done),
            _ => None,
        };
        let Some((bytes, data)) = command else {
            next_target(s);
            continue;
        };
        if !s.busy {
            issue(at, t, bytes, data)?;
            s.busy = true;
        }
        let Some(end) = ended(at, t, data.is_some())? else {
            return Ok(Poll::Waiting);
        };
        s.busy = false;
        match (pass, stage, end) {
            // no answer: once more, then the next target
            (0, 0, Ended::NoTarget) => {
                at.set_b(0x41_8001, 0x61)?;
                at.set_b(0x41_8001, 0x60)?;
                s.part += 1;
            }
            (0, 1, Ended::NoTarget) => {
                at.set_b(0x41_8001, 0x61)?;
                at.set_b(0x41_8001, 0x60)?;
                next_target(s);
            }
            (0, 0 | 1, Ended::Status(_)) => {
                for map in [ANSWERED, OPERATIONAL] {
                    let m = at.b(map)?;
                    at.set_b(map, m | 1 << t)?;
                }
                if at.b(area(t))? & 0x1F == 0 {
                    let m = at.b(DISKS)?;
                    at.set_b(DISKS, m | 1 << t)?;
                    at.set_b(DISKS + 2, m | 1 << t)?;
                }
                s.part = s.part & !0xF | 2;
            }
            // not ready (a tape with something to say): its sense bytes, and once more
            (0, 2 | 4, Ended::Status(status)) if status != 0 => s.part += 1,
            (0, 3, _) => s.part += 1,
            (_, _, Ended::NoTarget) => return Err(at.not("start-up: a target that answered the scan stopped answering")),
            (1, 0, _) => s.part += 1,
            _ => next_target(s),
        }
    }
}

/// The device table from the scan's maps: a header and two entries for each target that
/// answered.
fn tables(at: &mut At) -> Result<(), NotProvided> {
    let (answered, operational, disks) = (at.b(ANSWERED)?, at.b(OPERATIONAL)?, at.b(DISKS)?);
    let mut entry = TABLE + 8;
    let mut entries = 1;
    for t in (0..7).filter(|t| answered & 1 << t != 0) {
        let flags = if operational & 1 << t != 0 { 0x80 } else { 0 } | if disks & 1 << t != 0 { 0x08 } else { 0 };
        let kind = if disks & 1 << t != 0 { 0x09 } else { 0x0A };
        at.set_l(entry, (t + 1) << 24 | 0xFF << 16 | flags << 8)?;
        at.set_l(entry + 4, 0x08 << 24 | (t + 1) << 20)?;
        at.set_l(entry + 8, (t + 1) << 24 | flags << 8)?;
        at.set_l(entry + 12, kind << 24 | (t + 1) << 20)?;
        entry += 16;
        entries += 2;
    }
    at.set_l(0x4B8, TABLE)?;
    at.set_l(0x4BC, entries)
}

/// The load from the first disk: its header block, its directory, the card's program.
/// `s.part` = which read is under way.
fn load(at: &mut At, s: &mut Startup) -> Result<Poll, NotProvided> {
    if at.b(IPL_FLAGS)? & 2 != 0 {
        return load_from_tape(at, s);
    }
    if at.b(DISKS)? & 1 == 0 {
        return Err(at.not("start-up: the load with no disk at the first address"));
    }
    loop {
        if s.busy {
            if let Poll::Waiting = disk_poll(at)? {
                return Ok(Poll::Waiting);
            }
            s.busy = false;
            s.part += 1;
        }
        match s.part {
            0 => disk_begin(at, 0, 1, LOAD_AT)?,
            1 => {
                // the header: IMD1, then after a byte FF the directory's block and two bytes
                // the ROM keeps
                let (directory, kept) = header(at)?;
                at.set_w(0xB54, kept)?;
                at.set_l(DIRECTORY_BLOCK, directory)?;
                progress(at, 0xF0)?;
                disk_begin(at, directory, 1, LOAD_AT)?
            }
            2 => {
                let first = at.l(LOAD_AT)?;
                let entries = first & 0xFF_FFFF;
                if first & 0x8000_0000 == 0 || entries == 0 {
                    return Err(at.not("start-up: the disk's load directory is empty"));
                }
                let length = (entries + 1) << 5;
                at.set_l(DIRECTORY_LENGTH, length)?;
                let blocks = (length + 0x1FF) >> 9;
                if blocks > 1 {
                    let directory = at.l(DIRECTORY_BLOCK)?;
                    disk_begin(at, directory + 1, blocks - 1, LOAD_AT + 0x200)?
                } else {
                    s.part += 1;
                    continue;
                }
            }
            3 => {
                let length = at.l(DIRECTORY_LENGTH)?;
                let (block, blocks) = find(at, length)?;
                let end = program_end(at, blocks)?;
                at.set_l(0x420, end)?;
                (at.cpu.d[1], at.cpu.d[2], at.cpu.a[1]) = (block, blocks, LOAD_AT + length);
                at.set_b(0x40_83FB, 0x80)?;
                disk_begin(at, block, blocks, LOAD_AT)?
            }
            _ => return Ok(Poll::Done),
        }
        s.busy = true;
    }
}

/// The tape: the first target that answered the scan and is no disk.
fn tape_target(at: &mut At) -> Result<u32, NotProvided> {
    let (answered, disks) = (at.b(ANSWERED)?, at.b(DISKS)?);
    (0..7).find(|t| answered & !disks & 1 << t != 0).ok_or_else(|| at.not("start-up: the load from tape with no tape unit on the bus"))
}

const REWIND: [u8; 6] = [1, 0, 0, 0, 0, 0];
/// The largest record the ROM asks the tape for.
const TAPE_RECORD: u32 = 0x8000;
/// Where the ROM takes the sense bytes of a read.
const TAPE_SENSE_AT: u32 = 0x3AC0;

/// The load from the tape's first file after its labels: the header record, the directory
/// record the header names, then the program's records one after another.  Every read is of
/// [`TAPE_RECORD`] bytes and ends short; the sense bytes say by how much.  `s.part` = the stage
/// (bits 4-7) and the command of the stage (bits 0-3).
fn load_from_tape(at: &mut At, s: &mut Startup) -> Result<Poll, NotProvided> {
    let t = tape_target(at)?;
    loop {
        let (stage, command) = (s.part >> 4, s.part & 0xF);
        // a read is two commands: the read, then its sense bytes
        let reading = matches!(stage, 2 | 4 | 6);
        if !s.busy {
            match (stage, command) {
                (0, _) => {
                    progress(at, 0xF6)?;
                    issue_as(at, t, &REWIND, None, false)?
                }
                (1, _) => issue_as(at, t, &[0x11, 1, 0, 0, 1, 0], None, false)?,
                (3 | 5, _) => {
                    // forward over the records between
                    if s.left == 0 {
                        if stage == 5 {
                            // nothing between: the program's records are next
                            (s.left, s.to) = (at.cpu.d[2], LOAD_AT);
                            at.set_b(0x40_83FB, 0x40)?;
                        }
                        s.part = (stage + 1) << 4;
                        continue;
                    }
                    let n = s.left;
                    issue_as(at, t, &[0x11, 0, (n >> 16) as u8, (n >> 8) as u8, n as u8, 0], None, false)?
                }
                (_, 0) if reading => issue_as(at, t, &[8, 0, 0, 0x80, 0, 0], Some((s.to, TAPE_RECORD)), false)?,
                (_, _) if reading => {
                    at.set_b(CHANNEL_STATUS + 2 * t, 0x3F)?;
                    issue_as(at, t, &[3, 0, 0, 0, 7, 0], Some((TAPE_SENSE_AT, 7)), false)?
                }
                _ => return Ok(Poll::Done),
            }
            // the ROM times every command of the load with its timer
            at.set_w(TIMER_LIMIT, 0xC350)?;
            at.set_b(TIMER_CONTROL, 1)?;
            s.busy = true;
        }
        let with_data = reading;
        let Some(end) = ended(at, t, with_data && command == 1)? else {
            if at.b(TIMER_CONTROL)? & 4 != 0 {
                at.set_b(TIMER_CONTROL, 5)?;
            }
            return Ok(Poll::Waiting);
        };
        s.busy = false;
        let Ended::Status(status) = end else {
            return Err(at.not("start-up: the tape unit stopped answering during the load"));
        };
        if reading && command == 0 {
            // a read that ends short ends with a check condition: its sense bytes say why
            s.part += 1;
            continue;
        }
        if status != 0 {
            return Err(at.not("start-up: the tape unit refused a command of the load"));
        }
        let length = if reading { read_length(at)? } else { 0 };
        match stage {
            0 | 1 => {
                s.to = LOAD_AT;
                s.part = (stage + 1) << 4;
            }
            2 => {
                let (directory, kept) = header(at)?;
                at.set_w(0xB54, kept)?;
                at.set_l(DIRECTORY_BLOCK, directory)?;
                progress(at, 0xF0)?;
                // the header was record 0
                s.left = directory.saturating_sub(1);
                s.part = 3 << 4;
            }
            3 => s.part = 4 << 4,
            4 => {
                let first = at.l(LOAD_AT)?;
                let entries = first & 0xFF_FFFF;
                if first & 0x8000_0000 == 0 || entries == 0 {
                    return Err(at.not("start-up: the tape's load directory is empty"));
                }
                let dir_length = (entries + 1) << 5;
                at.set_l(DIRECTORY_LENGTH, dir_length)?;
                let (block, blocks) = find(at, dir_length)?;
                let end = program_end(at, blocks)?;
                at.set_l(0x420, end)?;
                (at.cpu.d[1], at.cpu.d[2], at.cpu.a[1]) = (block, blocks << 9, LOAD_AT + dir_length);
                let directory = at.l(DIRECTORY_BLOCK)?;
                // the records between the directory and the program
                s.left = block.saturating_sub(directory + 1);
                s.part = 5 << 4;
            }
            5 => {
                s.left = at.cpu.d[2];
                s.to = LOAD_AT;
                at.set_b(0x40_83FB, 0x40)?;
                s.part = 6 << 4;
            }
            6 => {
                if length == 0 {
                    return Err(at.not("start-up: the tape ended before the card's program was all read"));
                }
                let records = (s.to - LOAD_AT) / 0x6000;
                if records % 5 == 4 {
                    progress(at, 0xF6)?;
                }
                s.to += length;
                s.left = s.left.saturating_sub(length);
                s.part = if s.left == 0 { 7 << 4 } else { 6 << 4 };
            }
            _ => return Ok(Poll::Done),
        }
    }
}

/// Where the card's program ends in storage: `blocks` of 512 bytes from the load's address,
/// which the card's storage must hold.
fn program_end(at: &mut At, blocks: u32) -> Result<u32, NotProvided> {
    blocks.checked_mul(0x200).and_then(|n| LOAD_AT.checked_add(n)).filter(|&end| end <= crate::board::RAM_LEN).ok_or_else(|| at.not("start-up: the load directory names a program larger than the card's storage"))
}

/// How long the record a load's read took was, from the read's sense bytes: the read asked
/// for [`TAPE_RECORD`] bytes, and a record that is shorter ends with the incorrect-length bit
/// and what was left in the information bytes.  A tape mark, the end of the recorded data or
/// any other report where a record of the load should be stops the load, as does a record
/// longer than the read could take.
fn read_length(at: &mut At) -> Result<u32, NotProvided> {
    let flags = at.b(TAPE_SENSE_AT + 2)?;
    let left = at.l(TAPE_SENSE_AT + 3)? as i32;
    if flags & 0x80 != 0 {
        return Err(at.not("start-up: a tape mark where the tape's load goes on"));
    }
    if flags & 0x40 != 0 || flags & 0xF == 8 {
        return Err(at.not("start-up: the tape ended before the card's program was all read"));
    }
    if flags & 0xF != 0 {
        return Err(at.not("start-up: the tape unit reported an error reading the load"));
    }
    if flags & 0x20 == 0 {
        return Ok(TAPE_RECORD);
    }
    if left < 0 {
        return Err(at.not("start-up: a record of the tape's load longer than the read takes"));
    }
    match TAPE_RECORD.checked_sub(left as u32) {
        Some(n) if n > 0 => Ok(n),
        _ => Err(at.not("start-up: an empty record where the tape's load goes on")),
    }
}

/// The load directory's header in storage at the load's address: `IMD1`, then after a byte
/// FF the directory's block and two bytes the ROM keeps.
fn header(at: &mut At) -> Result<(u32, u32), NotProvided> {
    if at.l(LOAD_AT)? != 0xC9D4_C4F1 {
        return Err(at.not("start-up: the load source's first block is not a load directory's header"));
    }
    let mut k = 4;
    while at.b(LOAD_AT + k)? != 0xFF {
        k += 1;
        if k > 0x40 {
            return Err(at.not("start-up: the load source's header names no directory"));
        }
    }
    Ok((at.w(LOAD_AT + k + 1)?, at.w(LOAD_AT + k + 4)?))
}

/// The card's program in the directory in storage: its first block and its blocks.
fn find(at: &mut At, length: u32) -> Result<(u32, u32), NotProvided> {
    let id = at.l(LOAD_ID)?;
    let mut entry = LOAD_AT + 0x20;
    while at.l(entry)? != id {
        entry += 0x20;
        if entry >= LOAD_AT + length {
            return Err(at.not("start-up: the load directory does not have the card's program"));
        }
    }
    Ok((at.l(entry + 4)?, at.l(entry + 8)?))
}

/// The jump into the program, with the registers the ROM arrives with.
fn hand_over(at: &mut At) -> Result<(), NotProvided> {
    let tape = at.b(IPL_FLAGS)? & 2 != 0;
    // the IPL device: the second entry of the first disk, or of the tape
    let mut entry = TABLE + 0x10;
    if tape {
        let address = tape_target(at)? + 1;
        while at.b(entry)? != address {
            entry += 0x10;
        }
    }
    let flags = at.b(entry + 2)?;
    at.set_b(entry + 2, flags | 0x10)?;
    at.set_l(0xB4C, entry)?;
    let address = at.w(entry)?;
    at.set_w(0xA86, address)?;
    let unit = at.b(0x40_8411)?;
    at.set_b(0x40_8411, unit | 0x40)?;
    let rom = at.b(0x6CE)?;
    at.set_b(0x6CE, rom & 0x7F)?;
    let (id, end) = (at.l(LOAD_ID)?, at.l(0x420)?);
    let start = at.l(0x7998)?;
    let c = &mut at.cpu;
    c.d = [if tape { 0x8000_0012 } else { 0x12 }, c.d[1], c.d[2], 9, end, id, end - LOAD_AT, 0];
    c.a = [start, c.a[1], 0xB56, if tape { u32::MAX } else { 0x40_8490 }, 0x1C, entry, address, START_STACK];
    c.set_sr(if tape { 0x2700 } else { 0x2708 });
    c.pc = start;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::{BlockStore, Disk, Identity, MemoryStore, SECTOR};
    use crate::panel::Panel;
    use crate::Absent;

    /// A disk whose load directory has the card's program: 0x1F blocks from block 5, the
    /// program's start address (5000) where the ROM looks for it.
    fn disk() -> Disk {
        let mut store = MemoryStore::new(64);
        let mut put = |block: u64, at: usize, bytes: &[u8]| {
            let mut sector = [0u8; SECTOR];
            store.read(block, &mut sector).unwrap();
            sector[8 + at..8 + at + bytes.len()].copy_from_slice(bytes);
            store.write(block, &sector).unwrap();
        };
        put(0, 0, &[0xC9, 0xD4, 0xC4, 0xF1, 0, 0, 0, 0, 0, 0, 0x40, 0xFF, 0, 1, 0, 0x12, 0x34]);
        put(1, 0, &0x8000_0001u32.to_be_bytes());
        put(1, 0x20, &[0x81, 0x74, 0x07, 0x02, 0, 0, 0, 5, 0, 0, 0, 0x1F]);
        put(5, 0, &[0x4E, 0x71]);
        put(5 + 0x1C, 0x198, &0x5000u32.to_be_bytes());
        Disk::new(Box::new(store), Identity::new("IBM", "A DISK", "0001"))
    }

    /// A board with that disk at the first address, the panel's answers as the ROM keeps them
    /// (`type_byte` = the IPL type the panel holds), and the start-up at its storage step.
    fn rig(type_byte: u8) -> (Cpu, Board) {
        let mut firmware = vec![0u8; crate::panel::ROM_LEN];
        firmware[..2].copy_from_slice(&[0x80, 0xFE]);
        let mut board = Board::with_rom_stand_in(Panel::new(&firmware).unwrap());
        board.scsi.attach(0, Box::new(disk()));
        let system = crate::records::SystemRecord { load_id: 0, word_4: 0, serial: [0, 0, 0, 0x10, 0x01, 0x23, 0x45, 0x67], machine_type: crate::records::ebcdic4("9404"), model: crate::records::ebcdic4("B10") };
        board.nvram = crate::nvram::Nvram::with_records(&crate::records::CardRecord::from_bytes(&[0; crate::records::RECORD]), &system);
        board.now = Time::from_ns(60_000 * MS);
        for (k, b) in [0xF2, 0x04, type_byte, 0x20, 0xF4, 0x02, 0x08, 0x00, 0x00, 0x80, 0x00, 0x00].into_iter().enumerate() {
            board.write(REQUEST_KEPT + k as u32, Size::Byte, b.into(), &mut Absent).unwrap();
        }
        board.write(STATUS, Size::Word, 0x1411, &mut Absent).unwrap();
        board.rom_state.startup = Some(Startup { step: 5, sent: PROGRESS.len() as u8, ..Startup::default() });
        let mut cpu = Cpu::new();
        cpu.pc = Landing::Reset.address();
        (cpu, board)
    }

    /// The start-up to its end: the card's time moved on to each device's next event.
    fn start(cpu: &mut Cpu, board: &mut Board) -> Result<(), NotProvided> {
        for _ in 0..2_000_000 {
            let now = board.now;
            board.advance(now, &mut Absent);
            if !land(cpu, board, &mut Absent)?.waiting {
                return Ok(());
            }
            board.now = board.next_event().map_or(now.after(10_000), |t| t.max(now.after(1)).min(now.after(10_000)));
        }
        panic!("the start-up did not end: {:?}", board.rom_state.startup);
    }

    fn long(b: &mut Board, addr: u32) -> u32 {
        b.read(addr, Size::Long).unwrap()
    }

    #[test]
    fn start_up_loads_the_program_from_the_disk_and_starts_it() {
        let (mut cpu, mut b) = rig(0);
        start(&mut cpu, &mut b).unwrap();
        // in the program, with the registers the ROM arrives with
        assert_eq!((cpu.pc, cpu.sr, cpu.a[7]), (0x5000, 0x2708, START_STACK));
        assert_eq!((cpu.d[4], cpu.d[5], cpu.d[6]), (LOAD_AT + 0x1F * 512, PROGRAM, 0x1F * 512));
        assert_eq!((cpu.d[1], cpu.d[2], cpu.a[1]), (5, 0x1F, LOAD_AT + 0x40), "the load's block and blocks, the directory's end");
        assert_eq!((cpu.a[5], cpu.a[6]), (TABLE + 0x10, 0x0100), "the IPL device's entry and address");
        assert_eq!(b.read(LOAD_AT, Size::Word), Ok(0x4E71), "the program is in storage");
        // the device table: a header and the one disk's two entries, the second marked as the IPL device
        assert_eq!((long(&mut b, 0x4B8), long(&mut b, 0x4BC)), (TABLE, 3));
        assert_eq!([long(&mut b, TABLE), long(&mut b, TABLE + 8), long(&mut b, TABLE + 12)], [0xFFFF_8000, 0x01FF_8800, 0x0810_0000]);
        assert_eq!([long(&mut b, TABLE + 16), long(&mut b, TABLE + 20)], [0x0100_9800, 0x0910_0000]);
        assert_eq!((long(&mut b, 0xB4C), b.read(0xA86, Size::Word)), (TABLE + 0x10, Ok(0x0100)));
        assert_eq!(b.read(ANSWERED, Size::Long), Ok(0x0101_0100), "the scan's maps: one target, a disk");
        // what the load leaves, and the IPL request
        assert_eq!((long(&mut b, 0x420), long(&mut b, DIRECTORY_BLOCK), long(&mut b, DIRECTORY_LENGTH)), (LOAD_AT + 0x1F * 512, 1, 0x40));
        assert_eq!(b.read(0xB54, Size::Word), Ok(0x1234));
        assert_eq!((long(&mut b, LOAD_ID), b.read(IPL_FLAGS, Size::Byte)), (PROGRAM, Ok(0)));
        assert_eq!((long(&mut b, IPL_REQUEST), long(&mut b, IPL_REQUEST + 8)), (0xF204_0020, 0x0080_0100));
        // the system's record, where the program and the system read the serial number, the type and the model
        assert_eq!((long(&mut b, SYSTEM_RECORD + 8), long(&mut b, SYSTEM_RECORD + 12), long(&mut b, SYSTEM_RECORD + 29)), (0x10, 0x0123_4567, 0xF9F4_F0F4));
        // storage as the program expects it
        assert_eq!(long(&mut b, 0xB4), Landing::Trap13.address());
        assert_eq!(long(&mut b, 0x64), Landing::TimerInterrupt.address());
        assert_eq!(long(&mut b, 0x458), Landing::TimerService.address());
        assert_eq!((long(&mut b, 0x424), long(&mut b, 0x400)), (crate::board::RAM_LEN, long(&mut b, 0x4A0)));
        assert_eq!((b.read(0x502, Size::Word), b.read(0x2C80, Size::Byte), b.read(0x2CC0, Size::Byte)), (Ok(0x1F), Ok(1), Ok(1)));
        assert_eq!((long(&mut b, VPD), long(&mut b, VPD + 4)), (0x2507_0001, PROGRAM));
        assert_eq!((b.read(0x3F1C, Size::Word), b.read(0x3F20, Size::Word), b.read(0x3EF4, Size::Word)), (Ok(0xCC00), Ok(0x8000), Ok(0x4EF9)));
        assert_eq!(long(&mut b, 0x1F_FFFC), u32::MAX, "storage above the load keeps the fill");
        // the card's status and the devices
        assert_eq!(b.read(STATUS, Size::Word), Ok(0x1811));
        assert_eq!(b.read(0x40_8411, Size::Byte).map(|v| v & 0x40), Ok(0x40), "the card is on the bus as a unit");
        assert_eq!(b.read(0x6CE, Size::Byte), Ok(0));
        assert_eq!(b.rom_state, State::default(), "nothing of the start-up is left");
    }

    #[test]
    fn the_disk_services_read_the_directory_and_a_load() {
        let (mut cpu, mut b) = rig(0);
        start(&mut cpu, &mut b).unwrap();
        let call = |cpu: &mut Cpu, b: &mut Board, service: Landing| {
            cpu.a[7] -= 4;
            b.write(cpu.a[7], Size::Long, 0x5000, &mut Absent).unwrap();
            cpu.pc = service.address();
            start(cpu, b).unwrap();
            assert_eq!((cpu.pc, cpu.a[7]), (0x5000, START_STACK));
        };
        // the directory at block 1, into storage at 10000
        (cpu.d[0], cpu.d[1], cpu.d[7], cpu.a[0]) = (0, 1, 0x55, 0x1_0000);
        call(&mut cpu, &mut b, Landing::DiskDirectory);
        assert_eq!((cpu.d[7], long(&mut b, DIRECTORY_BLOCK), long(&mut b, DIRECTORY_LENGTH)), (0, 1, 0x40));
        assert_eq!(long(&mut b, 0x1_0020), PROGRAM);
        // the program's entry in it
        cpu.d[5] = PROGRAM;
        call(&mut cpu, &mut b, Landing::DiskFind);
        assert_eq!((cpu.d[1], cpu.d[2], cpu.d[7]), (5, 0x1F, 0));
        cpu.d[5] = 0x1234_5678;
        call(&mut cpu, &mut b, Landing::DiskFind);
        assert_eq!(cpu.d[7], 0x8000_0000, "no such load");
        // its first two blocks, into storage at 20000
        (cpu.d[0], cpu.d[1], cpu.d[2], cpu.a[0]) = (0, 5, 2, 0x2_0000);
        call(&mut cpu, &mut b, Landing::DiskRead);
        assert_eq!(b.read(0x2_0000, Size::Word), Ok(0x4E71));
        assert_eq!(b.rom_state, State::default());
    }

    #[test]
    fn the_panels_type_byte_picks_the_copy() {
        // type B: the second copy's identifier, which this disk's directory does not have
        let (mut cpu, mut b) = rig(1);
        let e = start(&mut cpu, &mut b).unwrap_err();
        assert!(e.what.contains("does not have the card's program"), "{}", e.what);
        assert_eq!(long(&mut b, LOAD_ID), PROGRAM | 0x8000);
        // the system's re-IPL request: bits 2-3 of the type go to the flags
        let (mut cpu, mut b) = rig(9);
        assert!(start(&mut cpu, &mut b).is_err());
        assert_eq!(b.read(IPL_FLAGS, Size::Byte), Ok(0x80));
    }

    #[test]
    fn a_load_from_tape_with_no_tape_unit_stops_by_name() {
        let (mut cpu, mut b) = rig(3);
        let e = start(&mut cpu, &mut b).unwrap_err();
        assert!(e.what.contains("no tape unit"), "{}", e.what);
        assert_eq!(b.read(IPL_FLAGS, Size::Byte), Ok(2));
    }

    /// A type D board with a tape unit at target 6 holding `records` after a label and its
    /// tape mark.
    fn tape_rig(records: Vec<crate::tape::Record>) -> (Cpu, Board) {
        use crate::tape::{Cartridge, Record, Tape};
        let (cpu, mut b) = rig(3);
        let mut tape = Tape::new(Identity::new("IBM", "A TAPE", "0001"));
        tape.load(Cartridge { records: [vec![Record::Data(vec![0x40; 80]), Record::Filemark], records].concat(), write_protected: true });
        b.scsi.attach(6, Box::new(tape));
        (cpu, b)
    }

    /// The tape's header, directory and program records (the program in one record).
    fn tape_load() -> Vec<crate::tape::Record> {
        use crate::tape::Record::Data;
        let header = vec![0xC9, 0xD4, 0xC4, 0xF1, 0, 0, 0, 0, 0, 0, 0x40, 0xFF, 0, 1, 0, 0x12, 0x34];
        let mut directory = vec![0u8; 0x40];
        directory[..4].copy_from_slice(&0x8000_0001u32.to_be_bytes());
        directory[0x20..0x2C].copy_from_slice(&[0x81, 0x74, 0x07, 0x02, 0, 0, 0, 2, 0, 0, 0, 0x1F]);
        let mut program = vec![0u8; 0x1F * 512];
        program[..2].copy_from_slice(&[0x4E, 0x71]);
        program[0x3998..0x399C].copy_from_slice(&0x5000u32.to_be_bytes());
        vec![Data(header), Data(directory), Data(program)]
    }

    #[test]
    fn start_up_loads_the_program_from_a_tape() {
        let (mut cpu, mut b) = tape_rig(tape_load());
        start(&mut cpu, &mut b).unwrap();
        assert_eq!((cpu.pc, cpu.sr), (0x5000, 0x2700));
        assert_eq!(b.read(LOAD_AT, Size::Word), Ok(0x4E71));
    }

    /// A damaged install tape stops the load by name: one that ends, or has a tape mark, where
    /// the program goes on, and one whose record is longer than the read takes.
    #[test]
    fn a_tape_load_that_meets_the_end_a_mark_or_a_long_record_stops_by_name() {
        use crate::tape::Record::{Data, Filemark};
        let ended = tape_load()[..2].to_vec();
        let marked = [&tape_load()[..2], &[Filemark, Data(vec![1; 512])]].concat();
        let long = [&tape_load()[..2], &[Data(vec![1; 0x9000])]].concat();
        for (records, says) in [(ended, "tape ended"), (marked, "tape mark"), (long, "longer than")] {
            let (mut cpu, mut b) = tape_rig(records);
            let e = start(&mut cpu, &mut b).unwrap_err();
            assert!(e.what.contains(says), "{says}: {}", e.what);
        }
    }

    /// A directory entry with a block count past the card's storage stops by name.
    #[test]
    fn a_program_larger_than_the_cards_storage_stops_by_name() {
        use crate::tape::Record::Data;
        let mut records = tape_load();
        if let Data(d) = &mut records[1] {
            d[0x28..0x2C].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
        }
        let (mut cpu, mut b) = tape_rig(records);
        let e = start(&mut cpu, &mut b).unwrap_err();
        assert!(e.what.contains("larger than the card's storage"), "{}", e.what);
    }

    /// The stand-in's accesses are masked to the processor's 24 address lines.
    #[test]
    fn the_stand_ins_accesses_take_24_address_bits() {
        let (mut cpu, mut b) = rig(0);
        let state = std::mem::take(&mut b.rom_state);
        let mut at = At { cpu: &mut cpu, board: &mut b, system: &mut Absent, pc: 0, state };
        at.set_l(0xFF00_2000, 0x1234_5678).unwrap();
        assert_eq!(at.l(0x2000).unwrap(), 0x1234_5678);
        let _ = at.l(0xFFFF_FFFE); // answered or refused, never a panic
    }

    #[test]
    fn progress_frames_count_within_a_test() {
        let (mut cpu, mut b) = rig(0);
        let state = std::mem::take(&mut b.rom_state);
        let mut at = At { cpu: &mut cpu, board: &mut b, system: &mut Absent, pc: 0, state };
        at.set_w(0x40_83F4, 0xC100).unwrap();
        at.set_w(0x40_83F6, 0xB100).unwrap();
        for (test, count) in [(0x11, 0), (0x11, 1), (0x11, 2), (0x12, 0)] {
            progress(&mut at, test).unwrap();
            assert_eq!(at.l(0x40_83F4).unwrap(), 0xC100_B100 | count << 16 | u32::from(test));
        }
    }
}
