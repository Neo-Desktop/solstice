//! A stand-in for the card's ROM: what the card's program needs of it, done by the emulator.
//!
//! The card's program is the user's, from the install media; the ROM is not on any media.  With
//! this stand-in the ROM's address range holds no instructions, only **landing addresses**
//! ([`Landing`]): when the 68000's program counter arrives at one, [`land`] does to the card's
//! storage, registers and devices what the program expects of the ROM's routine there, and the
//! 68000 goes on.  The program reaches the ROM through three exception vectors and through a
//! table of pointers the ROM leaves at `400-4FF`; the stand-in puts landing addresses in both.
//!
//! | landing | reached through | what it does |
//! |---|---|---|
//! | [`Landing::Trap13`] | vector `B4` | runs the routine the caller's `A5` points at, in supervisor state |
//! | [`Landing::TimerService`] | slot `458` | loads the interval timer's limit from `D0` and starts it |
//! | [`Landing::TimerInterrupt`] | vector `64` | restarts the timer and calls the program's routine at `49C` |
//! | [`Landing::BusCommand`] | slot `45C` | answers a bus command the ROM owns, through the program's routine at `440`; CE subcode 70 itself ([`Landing::Ce70`]) |
//! | [`Landing::BusTest`] | slot `4D8` | function CF subcode 01: the card's path to the system's storage tested with one page, through the program's transfer routine, then the reply ([`Landing::Send`]) |
//! | [`Landing::IdRead`], [`Landing::IdHeader`], [`Landing::IdRecord`], [`Landing::IdFind`] | slots `480`, `488`, `48C`, `484` | the identification data of the card and of its adapter cards |
//! | [`Landing::SlotAllocate`] | slot `490` | gives out one of the 32 control blocks at `2C80` |
//! | [`Landing::BusError`] | vector `8` | goes on at the address the program left at `46C` |
//!
//! Where the ROM's routine calls the program in the middle, the stand-in pushes the frame the
//! routine would have pushed, with a `...Back` landing as the return address, and finishes when
//! the 68000 arrives there: everything a call in progress needs is on the 68000's stack, as it
//! is with a ROM.  A service the stand-in does not provide, or a path of one it has not been
//! given, stops the card and says which ([`NotProvided`]): it never answers with a guess.
//!
//! Every landing takes the card's time: the instructions the ROM's routine runs for it
//! ([`Landed::instructions`]).

mod startup;

use crate::board::Board;
use crate::System;
use solstice_cpu_m68k::{Cpu, Size};

/// Where the landing addresses start in the ROM's range, one every four bytes.
pub const LANDINGS: u32 = crate::board::ROM_BASE + 0x100;
/// The stack the ROM starts on, and the 68000's first stack pointer.
pub const START_STACK: u32 = 0x2C80;

/// The landing addresses, in their order from [`LANDINGS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Landing {
    /// The reset vector, and where the program jumps for a re-IPL.
    Reset,
    BusError,
    Trap13,
    TimerService,
    TimerInterrupt,
    TimerInterruptBack,
    BusCommand,
    BusCommandBack,
    BusCommandBackTrap,
    IdHeader,
    IdRecord,
    IdFind,
    SlotAllocate,
    /// What the bus-command service leaves at `654` for a reply's completion.
    ReplyDone,
    /// A routine that does nothing: two slots of the table hold one.
    Return,
    /// What an empty slot of the table and an unused vector hold.
    NoRoutine,
    /// The disk services (slots `4F4`, `4F0`, `4EC`).
    DiskDirectory,
    DiskFind,
    DiskRead,
    /// A routine of the ROM the stand-in does not have.
    Other,
    /// The identification read (slot `480`): the request's bytes of a source, as they are.
    IdRead,
    /// The bus-command service's end, after a routine of its own it called.
    BusCommandLeave,
    /// Function CE subcode 70, and its returns from the program's bus routine.
    Ce70,
    Ce70Back,
    Ce70BackSecond,
    /// The bus test (slot `4D8`, function CF subcode 01), its return, and the routine it
    /// leaves at `654` for each transfer's end, with its return.
    BusTest,
    BusTestReturn,
    BusTestTransferEnd,
    BusTestTransferEndReturn,
    /// A transfer between the card's storage and the system's, through the program's
    /// routine, and its return.
    Transfer,
    TransferBack,
    /// The reply the ROM sends itself, its send through the program's routines, and the
    /// returns.
    Reply,
    ReplySent,
    Send,
    SendStatusBack,
    SendBack,
}

const ALL: [Landing; 36] = [
    Landing::Reset,
    Landing::BusError,
    Landing::Trap13,
    Landing::TimerService,
    Landing::TimerInterrupt,
    Landing::TimerInterruptBack,
    Landing::BusCommand,
    Landing::BusCommandBack,
    Landing::BusCommandBackTrap,
    Landing::IdHeader,
    Landing::IdRecord,
    Landing::IdFind,
    Landing::SlotAllocate,
    Landing::ReplyDone,
    Landing::Return,
    Landing::NoRoutine,
    Landing::DiskDirectory,
    Landing::DiskFind,
    Landing::DiskRead,
    Landing::Other,
    Landing::IdRead,
    Landing::BusCommandLeave,
    Landing::Ce70,
    Landing::Ce70Back,
    Landing::Ce70BackSecond,
    Landing::BusTest,
    Landing::BusTestReturn,
    Landing::BusTestTransferEnd,
    Landing::BusTestTransferEndReturn,
    Landing::Transfer,
    Landing::TransferBack,
    Landing::Reply,
    Landing::ReplySent,
    Landing::Send,
    Landing::SendStatusBack,
    Landing::SendBack,
];

impl Landing {
    pub const fn address(self) -> u32 {
        LANDINGS + 4 * self as u32
    }

    pub fn at(pc: u32) -> Option<Landing> {
        let k = pc.checked_sub(LANDINGS)?;
        (k % 4 == 0).then(|| ALL.get((k / 4) as usize).copied()).flatten()
    }
}

/// What a slot of the pointer table at `400-4FF` holds after start-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    To(Landing),
    Value(u32),
}

/// The pointer table, slot by slot from `400`: the services, the constants, and
/// [`Landing::NoRoutine`] or [`Landing::Other`] everywhere else.
pub fn pointer_table() -> [Slot; 64] {
    use Landing::*;
    let mut t = [Slot::To(NoRoutine); 64];
    let mut set = |addr: u32, s: Slot| t[((addr - 0x400) / 4) as usize] = s;
    for a in [0x408, 0x40C, 0x430, 0x434, 0x438, 0x43C, 0x440, 0x44C, 0x450, 0x470, 0x474, 0x478, 0x47C, 0x494, 0x49C, 0x4A4, 0x4A8, 0x4AC, 0x4B0] {
        set(a, Slot::To(Other));
    }
    for (a, v) in [(0x41C, 0), (0x424, crate::board::RAM_LEN), (0x428, u32::MAX), (0x42C, u32::MAX), (0x460, 0x4000), (0x464, 0x4000), (0x4B8, 0x1280), (0x4BC, 0)] {
        set(a, Slot::Value(v));
    }
    for (a, l) in [(0x458, TimerService), (0x45C, BusCommand), (0x468, Return), (0x498, Return), (0x480, IdRead), (0x484, IdFind), (0x488, IdHeader), (0x48C, IdRecord), (0x490, SlotAllocate), (0x4EC, DiskRead), (0x4F0, DiskFind), (0x4F4, DiskDirectory), (0x4D8, BusTest)] {
        set(a, Slot::To(l));
    }
    t
}

/// The 64 KB the ROM's range reads as with the stand-in: the two reset vectors and the
/// bus-error vector, and the level-7 vector the board serves from the ROM; nothing else.
pub fn image() -> Vec<u8> {
    let mut rom = vec![0u8; crate::board::ROM_LEN as usize];
    for (at, v) in [(0, START_STACK), (4, Landing::Reset.address()), (8, Landing::BusError.address()), (0x7C, Landing::NoRoutine.address())] {
        rom[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }
    rom
}

/// The stand-in was asked for something it does not provide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotProvided {
    pub what: &'static str,
    /// The landing address, or the address in the ROM's range the 68000 arrived at.
    pub pc: u32,
    /// The return address on top of the stack, where there is one: the caller.
    pub caller: u32,
}

/// A landing done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Landed {
    /// The instructions the ROM's routine runs for this, for the card's time.
    pub instructions: u32,
    /// The landing waits for a device: the 68000 stays at it, and the card's time moves on
    /// to the device's next event.
    pub waiting: bool,
}

/// What the stand-in keeps between two arrivals at a landing that waits for a device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// The disk read under way.
    disk: Option<DiskRead>,
    /// How far a service made of several reads has come.
    stage: u8,
    /// The start-up under way.
    startup: Option<startup::Startup>,
}

impl solstice_formats::state::State for State {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        let d = self.disk.clone().unwrap_or_default();
        w.put(&(self.disk.is_some(), self.stage, d.block, d.left, d.buffer, d.chunk));
        w.put(&(d.kept, d.deadline));
        let u = self.startup.clone().unwrap_or_default();
        w.put(&(self.startup.is_some(), u.t0, u.step, u.part, u.busy, u.sent));
        w.put(&(u.to, u.left));
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let (active, stage, block, left, buffer, chunk): (bool, u8, u32, u32, u32, u32) = r.get()?;
        let (kept, deadline) = r.get()?;
        let (starting, t0, step, part, busy, sent): (bool, crate::Time, u8, u32, bool, u8) = r.get()?;
        let (to, to_come): (u32, u32) = r.get()?;
        let startup = starting.then_some(startup::Startup { t0, step, part, busy, sent, to, left: to_come });
        Ok(State { disk: active.then_some(DiskRead { block, left, buffer, chunk, kept, deadline }), stage, startup })
    }
}

/// A read of 512-byte blocks from the disk at target 0, as the ROM does it: at most
/// [`DISK_CHUNK`] blocks to a command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DiskRead {
    block: u32,
    left: u32,
    buffer: u32,
    /// The blocks of the command under way.
    chunk: u32,
    /// `408408`, `40101F` and `418001` as they were, put back at the end.
    kept: (u32, u32, u32),
    /// When the command under way is given up.
    deadline: crate::Time,
}

/// The card's own identification data (source 0): a 16-byte header and its 10-byte records.
///
/// | header | |
/// |---|---|
/// | `+1` | 01: the data is contiguous |
/// | `+2` (word) | the number of records |
/// | `+8` | the card's class |
/// | `+9` | the number of sub-units |
/// | `+E` (word) | the complement of the CRC of the fourteen bytes before it |
///
/// A record: where its data is (long), the data's length (word), its CRC (word), the key (two
/// EBCDIC letters).  The base card has one record, `VP`, whose data the services take from
/// the card's storage at `3B00`.
pub fn identification() -> [u8; 26] {
    let mut d = [0u8; 26];
    d[..14].copy_from_slice(&[0, 1, 0, 1, 0, 1, 0, 0, CLASS, 0, 0, 0, 0, 0]);
    let check = !crc(&d[..14], 0xFFFF);
    d[14..16].copy_from_slice(&check.to_be_bytes());
    d[20..22].copy_from_slice(&0x0080u16.to_be_bytes());
    d[24..26].copy_from_slice(&KEY_VP.to_be_bytes());
    d
}

/// The base card's class in its identification header.
const CLASS: u8 = 0x50;
const KEY_VP: u16 = 0xE5D7;
/// What a good header's CRC comes to with its check word included.
const CRC_GOOD: u16 = 0x1D0F;
/// The identification's work areas in the card's storage: the header and one record.
const ID_HEADER: u32 = 0x560;
const ID_RECORD: u32 = 0x570;
/// Return codes of the identification services.
const NOT_FOUND: u16 = 0xC1;
const NO_ADAPTER: u16 = 0xC0;
const BAD_CHECK: u16 = 0xC3;
/// The card's type, model and load identifier, as the ROM keeps them in storage.
const VPD: u32 = 0x3B00;
/// The bit map of adapter positions that answered (the program's).
const ADAPTERS_PRESENT: u32 = 0x1220;

/// CRC-CCITT (polynomial 1021, high bit first) of `data` from `start`.
pub fn crc(data: &[u8], start: u16) -> u16 {
    data.iter().fold(start, |c, &b| (0..8).fold(c ^ u16::from(b) << 8, |c, _| if c & 0x8000 != 0 { c << 1 ^ 0x1021 } else { c << 1 }))
}

/// The 68000, the board and the system for one landing.
struct At<'a> {
    cpu: &'a mut Cpu,
    board: &'a mut Board,
    system: &'a mut dyn System,
    pc: u32,
    state: State,
}

type Done = Result<Landed, NotProvided>;

impl At<'_> {
    fn not(&mut self, what: &'static str) -> NotProvided {
        let caller = self.board.read(self.cpu.a[7], Size::Long).unwrap_or(0);
        NotProvided { what, pc: self.pc, caller }
    }

    /// The card's processor drives 24 address lines: the stand-in's accesses are masked as its
    /// are.
    fn read(&mut self, addr: u32, size: Size) -> Result<u32, NotProvided> {
        self.board.read(addr & 0xFF_FFFF, size).map_err(|_| self.not("an access of the stand-in's that the card does not answer"))
    }

    fn write(&mut self, addr: u32, size: Size, v: u32) -> Result<(), NotProvided> {
        self.board.write(addr & 0xFF_FFFF, size, v, self.system).map_err(|_| self.not("an access of the stand-in's that the card does not answer"))
    }

    fn b(&mut self, addr: u32) -> Result<u32, NotProvided> {
        self.read(addr, Size::Byte)
    }

    fn w(&mut self, addr: u32) -> Result<u32, NotProvided> {
        self.read(addr, Size::Word)
    }

    fn l(&mut self, addr: u32) -> Result<u32, NotProvided> {
        self.read(addr, Size::Long)
    }

    fn set_b(&mut self, addr: u32, v: u32) -> Result<(), NotProvided> {
        self.write(addr, Size::Byte, v & 0xFF)
    }

    fn set_w(&mut self, addr: u32, v: u32) -> Result<(), NotProvided> {
        self.write(addr, Size::Word, v & 0xFFFF)
    }

    fn set_l(&mut self, addr: u32, v: u32) -> Result<(), NotProvided> {
        self.write(addr, Size::Long, v)
    }

    fn push_l(&mut self, v: u32) -> Result<(), NotProvided> {
        self.cpu.a[7] = self.cpu.a[7].wrapping_sub(4);
        self.set_l(self.cpu.a[7], v)
    }

    fn push_w(&mut self, v: u32) -> Result<(), NotProvided> {
        self.cpu.a[7] = self.cpu.a[7].wrapping_sub(2);
        self.set_w(self.cpu.a[7], v)
    }

    fn pop_l(&mut self) -> Result<u32, NotProvided> {
        let v = self.l(self.cpu.a[7])?;
        self.cpu.a[7] = self.cpu.a[7].wrapping_add(4);
        Ok(v)
    }

    /// `RTS`.
    fn rts(&mut self) -> Result<(), NotProvided> {
        self.cpu.pc = self.pop_l()?;
        Ok(())
    }

    /// `RTE`: the status register, then the address.
    fn rte(&mut self) -> Result<(), NotProvided> {
        let sr = self.w(self.cpu.a[7])?;
        let pc = self.l(self.cpu.a[7].wrapping_add(2))?;
        self.cpu.a[7] = self.cpu.a[7].wrapping_add(6);
        self.cpu.pc = pc;
        self.cpu.set_sr(sr as u16);
        Ok(())
    }

    /// `TRAP #13` to the routine whose address the long at `A5` holds, to come back at
    /// `back`: the exception's frame on the stack for the routine's `RTE`.
    fn trap(&mut self, back: Landing) -> Result<(), NotProvided> {
        let routine = self.l(self.cpu.a[5])?;
        let sr = u32::from(self.cpu.sr);
        self.push_l(back.address())?;
        self.push_w(sr)?;
        self.cpu.a[5] = routine;
        self.cpu.pc = routine;
        Ok(())
    }

    /// `JSR` to `target`, to come back at `back`.
    fn call(&mut self, target: u32, back: Landing) -> Result<(), NotProvided> {
        self.push_l(back.address())?;
        self.cpu.pc = target;
        Ok(())
    }

    /// The registers `mask` names (bit n = Dn, bit 8 + n = An) pushed as `MOVEM.L ...,-(A7)`
    /// does: the lowest register at the lowest address, A7 as it was before.
    fn push_registers(&mut self, mask: u16) -> Result<(), NotProvided> {
        let before = self.cpu.a[7];
        let values: Vec<u32> = (0..16).filter(|n| mask >> n & 1 != 0).map(|n| if n < 8 { self.cpu.d[n] } else { self.cpu.a[n - 8] }).collect();
        let base = before.wrapping_sub(4 * values.len() as u32);
        for (k, v) in values.iter().enumerate() {
            self.set_l(base.wrapping_add(4 * k as u32), *v)?;
        }
        self.cpu.a[7] = base;
        Ok(())
    }

    /// `MOVEM.L (A7)+,...`: A7 itself, when named, ends as the address after the last long.
    fn pop_registers(&mut self, mask: u16) -> Result<(), NotProvided> {
        let mut at = self.cpu.a[7];
        for n in (0..16).filter(|n| mask >> n & 1 != 0) {
            let v = self.l(at)?;
            at = at.wrapping_add(4);
            if n < 8 {
                self.cpu.d[n] = v;
            } else {
                self.cpu.a[n - 8] = v;
            }
        }
        self.cpu.a[7] = at;
        Ok(())
    }
}

const ALL_REGISTERS: u16 = 0xFFFF;
/// D6, D7 and A0: what the bus-command service keeps.
const BUS_COMMAND_KEPT: u16 = 1 << 6 | 1 << 7 | 1 << 8;
/// The bus-command service's work space on the stack.
const BUS_COMMAND_FRAME: u32 = 0x20;

/// The interval timer's registers ([`crate::timer`]).
const TIMER_CONTROL: u32 = 0x40_1015;
const TIMER_LIMIT: u32 = 0x40_101A;
const TIMER_HOLD: u32 = 0x0C;
const TIMER_RUN: u32 = 0x0D;

/// Slots of the pointer table the services call or go on through.
const SLOT_REPLY: u32 = 0x440;
/// The program's jumps to its send and transfer routines, reached through TRAP #13.
const SEND_ROUTINE: u32 = 0x3EE4;
const TRANSFER_ROUTINE: u32 = 0x3EEC;
/// The bus-command service's busy flag, and the reply it builds.
const BUSY: u32 = 0x600;
const REPLY: u32 = 0x61C;
/// In a reply: its function byte, and the word the send routine leaves its outcome in.
const REPLY_FUNCTION: u32 = 3;
const REPLY_OUTCOME: u32 = 0x16;
/// A transfer's description for the program's transfer routine: direction and unit (`+0`, bit
/// 7 = from the card), routing (`+1`), length (`+2`, word), the card's address (`+8`), the
/// system's (`+C`), the routine called at its end (`+10`), and its outcome (`+16`, word).
const TRANSFER: u32 = 0x644;
const TRANSFER_ROUTING: u32 = 0x645;
const TRANSFER_LENGTH: u32 = 0x646;
const TRANSFER_CARD: u32 = 0x64C;
const TRANSFER_SYSTEM: u32 = 0x650;
const TRANSFER_END: u32 = 0x654;
const TRANSFER_OUTCOME: u32 = 0x65A;
/// The bus test (function CF subcode 01): its long at `65C` (the pattern's offset in the high
/// word, the test's step in bits 4-7, the pattern pieces sent in bits 0-3), the slot it is
/// called through, its buffer, and the check the page read back must give.
const BUS_TEST_STATE: u32 = 0x65C;
const SLOT_BUS_TEST: u32 = 0x4D8;
const BUS_TEST_BUFFER: u32 = 0x8C00;
const BUS_TEST_PAGE: u32 = 0x200;
const BUS_TEST_PATTERN: u32 = 0x40;
const BUS_TEST_CHECK: u16 = 0x049B;
/// The message's second long (bit 8: the test's other form) and its system address.
const MESSAGE_SECOND: u32 = 0x608;
const MESSAGE_ADDRESS: u32 = 0x610;
/// Function CE subcode 70: the registers it keeps, its work space, and the bytes it sets.
const CE70_KEPT: u16 = 1 << 6 | 1 << 7 | 1 << 8 | 1 << 9 | 1 << 10;
const CE70_FRAME: u32 = 0x10;
const CE70_FLAGS: u32 = 0x6CE;
const CE70_MARK: u32 = 0x1C80;
/// The send routine: the registers it keeps and its work space.
const SEND_KEPT: u16 = 1 << 4 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 8 | 1 << 9;
const SEND_FRAME: u32 = 0x2C;
/// The transfer routine: the registers it keeps and its work space.
const TRANSFER_KEPT: u16 = 1 << 4 | 1 << 5;
const TRANSFER_FRAME: u32 = 8;
const SLOT_CONTINUE: u32 = 0x46C;
const SLOT_TICK: u32 = 0x49C;
/// The program's jump to its bus routine, reached through TRAP #13.
const BUS_ROUTINE: u32 = 0x3EF4;

/// The 68000 is at `cpu.pc`, in the ROM's range: do what the program expects there.
pub fn land(cpu: &mut Cpu, board: &mut Board, system: &mut dyn System) -> Done {
    let pc = cpu.pc;
    let state = std::mem::take(&mut board.rom_state);
    let mut at = At { cpu, board, system, pc, state };
    let done = landed(&mut at);
    at.board.rom_state = std::mem::take(&mut at.state);
    done
}

fn landed(at: &mut At) -> Done {
    let Some(landing) = Landing::at(at.pc) else {
        return Err(at.not("an address in the ROM's range that is no landing"));
    };
    match landing {
        Landing::Trap13 => {
            // the routine whose address the caller's A5 points at, the exception frame left
            // on the stack for its RTE
            let routine = at.l(at.cpu.a[5])?;
            at.cpu.a[5] = routine;
            at.cpu.pc = routine;
            Ok(Landed { waiting: false, instructions: 2 })
        }
        Landing::TimerService => {
            let limit = at.cpu.d[0] & 0xFFFF;
            at.set_b(TIMER_CONTROL, TIMER_HOLD)?;
            at.set_w(TIMER_LIMIT, limit)?;
            if limit != 0 {
                at.set_b(TIMER_CONTROL, TIMER_RUN)?;
            }
            at.rts()?;
            Ok(Landed { waiting: false, instructions: 6 })
        }
        Landing::TimerInterrupt => {
            at.push_registers(ALL_REGISTERS)?;
            at.set_b(TIMER_CONTROL, TIMER_RUN)?;
            let routine = at.l(SLOT_TICK)?;
            at.cpu.a[0] = routine;
            at.call(routine, Landing::TimerInterruptBack)?;
            Ok(Landed { waiting: false, instructions: 4 })
        }
        Landing::TimerInterruptBack => {
            at.pop_registers(ALL_REGISTERS)?;
            at.rte()?;
            Ok(Landed { waiting: false, instructions: 2 })
        }
        Landing::BusCommand => bus_command(at),
        Landing::BusCommandBackTrap => bus_command_after_routine(at),
        Landing::BusCommandBack => {
            bus_command_leave(at)?;
            Ok(Landed { waiting: false, instructions: 4 })
        }
        Landing::SlotAllocate => slot_allocate(at),
        Landing::IdHeader => {
            at.push_l(at.cpu.a[0])?;
            at.cpu.a[0] = at.cpu.d[0];
            id_header(at)?;
            at.cpu.a[0] = at.pop_l()?;
            at.rts()?;
            Ok(Landed { waiting: false, instructions: 300 })
        }
        Landing::IdRecord => id_record(at),
        Landing::IdRead => {
            let block = at.cpu.d[0];
            id_read(at, block)?;
            at.rts()?;
            Ok(Landed { waiting: false, instructions: 200 })
        }
        Landing::IdFind => {
            let block = at.cpu.d[0];
            id_find(at, block)?;
            at.rts()?;
            Ok(Landed { waiting: false, instructions: 400 })
        }
        Landing::BusError => bus_error(at),
        Landing::Return => {
            at.rts()?;
            Ok(Landed { waiting: false, instructions: 1 })
        }
        Landing::Reset => startup::step(at),
        Landing::ReplyDone => Err(at.not("the ROM's routine for a reply's completion")),
        Landing::NoRoutine => Err(at.not("an empty slot of the ROM's table, or an exception the ROM does not expect")),
        Landing::DiskRead => disk_read_service(at),
        Landing::DiskDirectory => disk_directory(at),
        Landing::DiskFind => disk_find(at),
        Landing::Other => Err(at.not("a routine of the ROM the stand-in does not have")),
        Landing::BusCommandLeave => {
            bus_command_leave(at)?;
            Ok(Landed { waiting: false, instructions: 4 })
        }
        Landing::Ce70 => ce70(at),
        Landing::Ce70Back => ce70_back(at),
        Landing::Ce70BackSecond => ce70_back_second(at),
        Landing::BusTest => bus_test(at),
        Landing::BusTestReturn | Landing::BusTestTransferEndReturn => {
            at.cpu.d[4] = at.pop_l()?;
            at.rts()?;
            Ok(Landed { waiting: false, instructions: 3 })
        }
        Landing::BusTestTransferEnd => bus_test_transfer_end(at),
        Landing::Transfer => transfer(at),
        Landing::TransferBack => transfer_back(at),
        Landing::Reply => {
            at.cpu.d[0] = REPLY;
            at.call(Landing::Send.address(), Landing::ReplySent)?;
            Ok(Landed { waiting: false, instructions: 2 })
        }
        Landing::ReplySent => {
            at.set_b(BUSY, 0)?;
            at.rts()?;
            Ok(Landed { waiting: false, instructions: 2 })
        }
        Landing::Send => send(at),
        Landing::SendStatusBack => send_status_back(at),
        Landing::SendBack => send_back(at),
    }
}

/// The bus-command service: `D0` = the address of a 16-byte bus message whose function
/// (`+3`) is `CC`-`CF`.
fn bus_command(at: &mut At) -> Done {
    at.push_registers(BUS_COMMAND_KEPT)?;
    at.cpu.a[7] = at.cpu.a[7].wrapping_sub(BUS_COMMAND_FRAME);
    let message = at.cpu.d[0];
    at.cpu.a[6] = message;
    let first = at.l(message)?;
    at.cpu.d[6] = first;
    at.cpu.d[7] = first & 0x1F_0000;
    if at.cpu.d[7] != 0 {
        bus_command_leave(at)?;
        return Ok(Landed { waiting: false, instructions: 12 });
    }
    if at.b(0x600)? != 0 {
        return Err(at.not("the bus-command service entered while it is busy (the flag at 600)"));
    }
    at.set_b(0x600, 1)?;
    at.set_l(0x604, first)?;
    for k in [4, 8, 12] {
        let v = at.l(message + k)?;
        at.set_l(0x604 + k, v)?;
    }
    // the reply's header at 61C
    let d = at.l(0x61C)?;
    at.set_l(0x61C, (d | 0x8000_0000) & 0x9FE0_FFFF)?;
    let function = at.b(0x607)?;
    at.set_b(0x61F, function)?;
    let word = at.w(0x622)?;
    let second = at.l(0x608)?;
    at.cpu.d[0] = word | second & 0xE000_0000;
    at.set_l(0x620, at.cpu.d[0])?;
    at.set_b(0x62F, 1)?;
    at.set_b(0x622, 0)?;
    let subcode = at.b(0x60B)?;
    at.set_b(0x623, subcode | 0x80)?;
    at.set_l(0x624, 0)?;
    at.set_l(0x628, 0)?;
    // the reply's routing
    let unit = at.l(0x604)? >> 16 & 0x1F;
    at.set_b(0x644, unit)?;
    at.set_b(0x645, 3)?;
    at.set_l(0x654, Landing::ReplyDone.address())?;
    at.cpu.d[1] = 0;
    at.cpu.d[2] = 3;
    at.cpu.d[3] = Landing::ReplyDone.address();
    at.cpu.d[7] = function.wrapping_sub(0xCC);
    match function {
        0xCC | 0xCD => {
            at.set_b(0x600, 0)?;
            bus_command_leave(at)?;
            Ok(Landed { waiting: false, instructions: 70 })
        }
        0xCE => {
            at.cpu.d[7] = subcode;
            if subcode == 0x70 {
                at.call(Landing::Ce70.address(), Landing::BusCommandLeave)?;
                return Ok(Landed { waiting: false, instructions: 75 });
            }
            if matches!(subcode, 0x00 | 0x20) {
                return Err(at.not("bus function CE with subcode 00 or 20 (the ROM handles these itself)"));
            }
            at.set_b(0x622, 0x20)?;
            bus_command_reply(at)?;
            Ok(Landed { waiting: false, instructions: 75 })
        }
        0xCF => {
            // the program's bus routine, through TRAP #13: D0 = where its status word goes,
            // D1 = a zero long, D2 = -1
            let frame = at.cpu.a[7];
            at.set_l(frame + 0x14, BUS_ROUTINE)?;
            at.set_l(frame + 0x18, 0)?;
            at.set_l(frame + 0x1C, 0)?;
            at.cpu.a[4] = frame + 0x18;
            at.cpu.d[0] = frame + 0x10;
            at.cpu.a[6] = frame + 0x1C;
            at.cpu.d[1] = frame + 0x1C;
            at.cpu.d[2] = u32::MAX;
            let sr = u32::from(at.cpu.sr);
            at.push_l(Landing::BusCommandBackTrap.address())?;
            at.push_w(sr)?;
            at.cpu.a[5] = BUS_ROUTINE;
            at.cpu.pc = BUS_ROUTINE;
            Ok(Landed { waiting: false, instructions: 80 })
        }
        _ => {
            at.set_b(0x600, 0)?;
            bus_command_leave(at)?;
            Ok(Landed { waiting: false, instructions: 70 })
        }
    }
}

/// Function CF after the program's bus routine: the reply's code from its status word.
fn bus_command_after_routine(at: &mut At) -> Done {
    let frame = at.cpu.a[7];
    let status = at.w(frame + 0x10)? & 0x40;
    let subcode = at.b(0x60B)?;
    at.cpu.d[7] = status;
    at.cpu.d[6] = subcode;
    at.cpu.a[5] = subcode.wrapping_sub(0x20);
    if subcode == 0x01 {
        // the bus test: its state back to the start, then the routine in slot 4D8
        let state = at.l(BUS_TEST_STATE)?;
        at.cpu.d[7] = state & 0xFFFF_FF0F | 0x10;
        at.set_l(BUS_TEST_STATE, at.cpu.d[7])?;
        at.cpu.d[0] = SLOT_BUS_TEST;
        let routine = at.l(SLOT_BUS_TEST)?;
        at.cpu.a[4] = routine;
        at.call(routine, Landing::BusCommandLeave)?;
        return Ok(Landed { waiting: false, instructions: 30 });
    }
    if matches!(subcode, 0x20..=0x23 | 0x00 | 0x02 | 0x03) {
        return Err(at.not("bus function CF with subcode 20-23, 00, 02 or 03 (the ROM handles these itself)"));
    }
    at.set_b(0x622, if status != 0 { 0x30 } else { 0x31 })?;
    bus_command_reply(at)?;
    Ok(Landed { waiting: false, instructions: 20 })
}

/// The program's reply routine at `440`, to come back at [`Landing::BusCommandBack`].
fn bus_command_reply(at: &mut At) -> Result<(), NotProvided> {
    at.cpu.d[0] = SLOT_REPLY;
    let routine = at.l(SLOT_REPLY)?;
    at.cpu.a[4] = routine;
    at.call(routine, Landing::BusCommandBack)
}

fn bus_command_leave(at: &mut At) -> Result<(), NotProvided> {
    at.cpu.a[7] = at.cpu.a[7].wrapping_add(BUS_COMMAND_FRAME);
    at.pop_registers(BUS_COMMAND_KEPT)?;
    at.rts()
}

/// Function CE subcode 70: the program's bus routine asked for its status; with bit 22 of it
/// set, asked again with `1` and the mask `FFEFFFFF`; then bit 4 of `6CE` and `1C80` set, the
/// service free again, and no reply.
fn ce70(at: &mut At) -> Done {
    at.push_registers(CE70_KEPT)?;
    at.cpu.a[7] = at.cpu.a[7].wrapping_sub(CE70_FRAME);
    let frame = at.cpu.a[7];
    at.cpu.d[7] = BUS_ROUTINE;
    at.set_l(frame + 4, BUS_ROUTINE)?;
    at.set_l(frame + 8, 0)?;
    at.set_l(frame + 0xC, 0)?;
    (at.cpu.a[0], at.cpu.a[1], at.cpu.a[2]) = (frame + 4, frame + 8, frame + 0xC);
    (at.cpu.a[5], at.cpu.a[4], at.cpu.a[6]) = (frame + 4, frame + 8, frame + 0xC);
    (at.cpu.d[0], at.cpu.d[1], at.cpu.d[2]) = (frame, frame + 0xC, u32::MAX);
    at.trap(Landing::Ce70Back)?;
    Ok(Landed { waiting: false, instructions: 20 })
}

fn ce70_back(at: &mut At) -> Done {
    let frame = at.cpu.a[7];
    at.cpu.d[6] = at.l(frame)? & 0x40_0000;
    if at.cpu.d[6] == 0 {
        return Err(at.not("bus function CE subcode 70 with bit 22 of the bus routine's status clear (not measured)"));
    }
    at.set_l(frame + 4, at.cpu.d[7])?;
    at.set_l(frame + 8, 1)?;
    at.set_l(frame + 0xC, 0xFFEF_FFFF)?;
    (at.cpu.a[5], at.cpu.a[4], at.cpu.a[2]) = (at.cpu.a[0], at.cpu.a[1], frame + 0xC);
    (at.cpu.d[0], at.cpu.d[1], at.cpu.d[2]) = (frame, frame + 0xC, u32::MAX);
    at.trap(Landing::Ce70BackSecond)?;
    Ok(Landed { waiting: false, instructions: 14 })
}

fn ce70_back_second(at: &mut At) -> Done {
    at.cpu.a[2] = CE70_FLAGS - 0xE;
    let flags = at.b(CE70_FLAGS)?;
    at.set_b(CE70_FLAGS, flags | 0x10)?;
    at.set_b(CE70_MARK, 0x40)?;
    at.set_b(BUSY, 0)?;
    at.cpu.a[7] = at.cpu.a[7].wrapping_add(CE70_FRAME);
    at.pop_registers(CE70_KEPT)?;
    at.rts()?;
    Ok(Landed { waiting: false, instructions: 9 })
}

/// The bus test, its next step by its state: 1 = a page of zeros to the system's address,
/// 2 = a short piece of a pattern over it (eight of them, each at another offset and
/// alignment), 3 = the page read back, 4 = its check and the reply.  Each transfer's end
/// comes back through [`Landing::BusTestTransferEnd`].
fn bus_test(at: &mut At) -> Done {
    at.push_l(at.cpu.d[4])?;
    at.cpu.d[0] = BUS_TEST_BUFFER;
    let state = at.l(BUS_TEST_STATE)?;
    at.cpu.d[1] = state;
    match state >> 4 & 0xF {
        1 => {
            let second = at.l(MESSAGE_SECOND)?;
            at.cpu.d[2] = second;
            if second & 0x100 != 0 {
                return Err(at.not("the bus test's other form (bit 8 of the message's second long; not measured)"));
            }
            let routing = at.b(TRANSFER_ROUTING)?;
            at.set_b(TRANSFER_ROUTING, routing & 0xF8 | 3)?;
            let address = at.l(MESSAGE_ADDRESS)?;
            at.set_l(TRANSFER_SYSTEM, address)?;
            at.set_l(TRANSFER_CARD, BUS_TEST_BUFFER)?;
            at.set_l(TRANSFER_END, Landing::BusTestTransferEnd.address())?;
            let unit = at.b(TRANSFER)?;
            at.set_b(TRANSFER, unit | 0x80)?;
            for k in 0..BUS_TEST_PAGE {
                at.set_b(BUS_TEST_BUFFER + k, 0)?;
            }
            at.cpu.a[6] = BUS_TEST_BUFFER + BUS_TEST_PAGE;
            at.set_w(TRANSFER_LENGTH, BUS_TEST_PAGE)?;
            at.set_w(BUS_TEST_STATE, 0)?;
            at.set_w(BUS_TEST_STATE + 2, 0)?;
            at.cpu.d[4] = at.l(BUS_TEST_STATE)? & 0xFFFF_FF0F | 0x10;
            at.set_l(BUS_TEST_STATE, at.cpu.d[4])?;
            at.call(Landing::Transfer.address(), Landing::BusTestReturn)?;
            Ok(Landed { waiting: false, instructions: 40 + 5 * BUS_TEST_PAGE })
        }
        2 => {
            at.set_w(TRANSFER_LENGTH, 0x3C)?;
            at.cpu.d[4] = BUS_TEST_BUFFER + (state >> 2 & 1);
            at.set_l(TRANSFER_CARD, at.cpu.d[4])?;
            let address = at.l(MESSAGE_ADDRESS)?;
            at.cpu.d[1] = state & 3;
            at.cpu.d[4] = (state >> 16).wrapping_add(address).wrapping_add(at.cpu.d[1]);
            at.set_l(TRANSFER_SYSTEM, at.cpu.d[4])?;
            at.call(Landing::Transfer.address(), Landing::BusTestReturn)?;
            Ok(Landed { waiting: false, instructions: 30 })
        }
        3 => {
            for k in 0..BUS_TEST_PAGE {
                at.set_b(BUS_TEST_BUFFER + k, 0xAA)?;
            }
            at.cpu.a[6] = BUS_TEST_BUFFER + BUS_TEST_PAGE;
            at.cpu.d[1] = state & 0xFFFF_FF0F | 0x40;
            at.set_l(BUS_TEST_STATE, at.cpu.d[1])?;
            let unit = at.b(TRANSFER)?;
            at.set_b(TRANSFER, unit & 0x7F)?;
            at.set_w(TRANSFER_LENGTH, BUS_TEST_PAGE)?;
            let address = at.l(MESSAGE_ADDRESS)?;
            at.set_l(TRANSFER_SYSTEM, address)?;
            at.set_l(TRANSFER_CARD, BUS_TEST_BUFFER)?;
            at.call(Landing::Transfer.address(), Landing::BusTestReturn)?;
            Ok(Landed { waiting: false, instructions: 30 + 5 * BUS_TEST_PAGE })
        }
        4 => {
            let mut page = vec![0u8; BUS_TEST_PAGE as usize];
            for (k, b) in page.iter_mut().enumerate() {
                *b = at.b(BUS_TEST_BUFFER + k as u32)? as u8;
            }
            let sum = crc(&page, 0xFFFF);
            at.cpu.d[0] = u32::from(sum);
            if sum != BUS_TEST_CHECK {
                return Err(at.not("the bus test read back a page whose check is not 049B (the ROM replies 25: not measured)"));
            }
            at.call(Landing::Reply.address(), Landing::BusTestReturn)?;
            Ok(Landed { waiting: false, instructions: 20 + 15 * BUS_TEST_PAGE })
        }
        _ => Err(at.not("the bus test in a step the measured runs never reached (steps 5-7 are its other form)")),
    }
}

/// The routine the bus test leaves at `654` for each transfer's end, called by the program:
/// the transfer's outcome, the next step, and the step itself.
fn bus_test_transfer_end(at: &mut At) -> Done {
    at.push_l(at.cpu.d[4])?;
    at.cpu.d[4] = BUS_TEST_BUFFER;
    if at.w(TRANSFER_OUTCOME)? != 0 {
        return Err(at.not("a transfer of the bus test that the program ended with an error (65A; the ROM replies 24: not measured)"));
    }
    if at.b(0x622)? == 0x24 {
        return Err(at.not("a transfer's end of the bus test after a failed one (reply 24; not measured)"));
    }
    let state = at.l(BUS_TEST_STATE)?;
    at.cpu.d[2] = state;
    let mut instructions = 25;
    match state >> 4 & 0xF {
        1 => {
            at.set_l(BUS_TEST_STATE, state & 0xFFFF_FF0F | 0x20)?;
            for k in 0..BUS_TEST_PATTERN {
                at.set_b(BUS_TEST_BUFFER + k, 0x15u32.wrapping_sub(k) & 0xFF)?;
            }
            (at.cpu.d[3], at.cpu.a[6]) = (0x15u32.wrapping_sub(BUS_TEST_PATTERN), BUS_TEST_PATTERN);
            instructions += 5 * BUS_TEST_PATTERN;
        }
        2 => {
            let count = at.w(BUS_TEST_STATE + 2)?;
            at.set_w(BUS_TEST_STATE + 2, count.wrapping_add(1) & 0xFFFF)?;
            let offset = at.w(BUS_TEST_STATE)?;
            at.set_w(BUS_TEST_STATE, offset.wrapping_add(BUS_TEST_PATTERN) & 0xFFFF)?;
            let state = at.l(BUS_TEST_STATE)?;
            at.cpu.d[3] = state;
            if state & 8 != 0 {
                at.cpu.d[3] = state & 0xFFFF_FF0F | 0x30;
                at.set_l(BUS_TEST_STATE, at.cpu.d[3])?;
            }
        }
        3 | 4 => {}
        _ => return Err(at.not("a transfer's end of the bus test in a step the measured runs never reached (steps 5-7 are its other form)")),
    }
    at.call(Landing::BusTest.address(), Landing::BusTestTransferEndReturn)?;
    Ok(Landed { waiting: false, instructions })
}

/// A transfer through the program's routine, with the description at `644`.
fn transfer(at: &mut At) -> Done {
    at.push_registers(TRANSFER_KEPT)?;
    at.cpu.a[7] = at.cpu.a[7].wrapping_sub(TRANSFER_FRAME);
    let frame = at.cpu.a[7];
    (at.cpu.d[5], at.cpu.d[4]) = (0, TRANSFER_ROUTINE);
    at.set_l(frame + 4, TRANSFER_ROUTINE)?;
    (at.cpu.a[5], at.cpu.a[4], at.cpu.d[0]) = (frame + 4, frame, TRANSFER);
    at.trap(Landing::TransferBack)?;
    Ok(Landed { waiting: false, instructions: 12 })
}

fn transfer_back(at: &mut At) -> Done {
    at.cpu.a[6] = at.l(at.cpu.a[7])?;
    if at.cpu.a[6] != 0 {
        return Err(at.not("a transfer the program's routine did not take (the ROM tries six times: not measured)"));
    }
    at.cpu.a[7] = at.cpu.a[7].wrapping_add(TRANSFER_FRAME);
    at.pop_registers(TRANSFER_KEPT)?;
    at.rts()?;
    Ok(Landed { waiting: false, instructions: 9 })
}

/// The ROM's own send of the reply at `D0`: the program's bus routine asked for its status,
/// then, the bus ready, the program's send routine given the reply.
fn send(at: &mut At) -> Done {
    at.push_registers(SEND_KEPT)?;
    at.cpu.a[7] = at.cpu.a[7].wrapping_sub(SEND_FRAME);
    let frame = at.cpu.a[7];
    at.cpu.a[1] = at.cpu.d[0];
    at.cpu.d[3] = 0xBADD;
    at.set_l(frame + 0x28, 0xBADD)?;
    at.set_w(at.cpu.a[1] + REPLY_OUTCOME, 0xBADD)?;
    at.set_l(frame + 0x1C, BUS_ROUTINE)?;
    at.cpu.d[4] = 0;
    at.set_l(frame + 0x20, 0)?;
    at.set_l(frame + 0x24, 0)?;
    (at.cpu.a[5], at.cpu.a[4], at.cpu.a[6]) = (frame + 0x1C, frame + 0x20, frame + 0x24);
    (at.cpu.d[0], at.cpu.d[1], at.cpu.d[2]) = (frame + 0x18, frame + 0x24, u32::MAX);
    at.trap(Landing::SendStatusBack)?;
    Ok(Landed { waiting: false, instructions: 22 })
}

fn send_status_back(at: &mut At) -> Done {
    let frame = at.cpu.a[7];
    at.cpu.d[0] = at.l(frame + 0x18)? & 0x0100_0000;
    at.cpu.d[1] = at.b(0x3EE1)?;
    at.cpu.d[2] = at.b(0x40_841D)? & 2;
    at.cpu.d[3] = at.b(at.cpu.a[1] + REPLY_FUNCTION)?;
    if at.cpu.d[0] == 0 || at.cpu.d[1] != 0 || at.cpu.d[3] != 0xD6 && at.cpu.d[2] == 2 {
        return Err(at.not("the ROM's own reply with the bus not ready for it (the ROM leaves it unsent: not measured)"));
    }
    at.cpu.d[2] = at.b(0x40_840B)?;
    if at.cpu.d[3] == 0xD6 && at.cpu.d[2] != 0 {
        return Err(at.not("the ROM's own reply of function D6 with the bus not ready for it (not measured)"));
    }
    (at.cpu.a[0], at.cpu.d[5], at.cpu.d[6]) = (0xBADD_BADD, 0x4020_0AD1, 0xFFF);
    at.set_l(frame + 0x1C, SEND_ROUTINE)?;
    (at.cpu.a[5], at.cpu.a[4], at.cpu.d[0]) = (frame + 0x1C, frame, at.cpu.a[1]);
    at.trap(Landing::SendBack)?;
    Ok(Landed { waiting: false, instructions: 30 })
}

fn send_back(at: &mut At) -> Done {
    at.cpu.d[7] = at.l(at.cpu.a[7])?;
    at.cpu.d[3] = at.w(at.cpu.a[1] + REPLY_OUTCOME)?;
    if at.cpu.d[7] != 0 || at.cpu.d[3] != 0 {
        return Err(at.not("the ROM's own reply that the program's send routine did not take at once (not measured)"));
    }
    at.cpu.d[2] = 0;
    at.cpu.a[7] = at.cpu.a[7].wrapping_add(SEND_FRAME);
    at.pop_registers(SEND_KEPT)?;
    at.rts()?;
    Ok(Landed { waiting: false, instructions: 12 })
}

/// The slot-allocate service: `D0` = the address of two result words (the slot's number, a
/// return code).  The 32 slots are 64 bytes each from `2C80`; byte 0 is 01 while a slot is
/// free; word `502` is the number of the slot given out last.
fn slot_allocate(at: &mut At) -> Done {
    const SLOTS: u32 = 0x2C80;
    const LAST: u32 = 0x502;
    let result = at.cpu.d[0];
    at.cpu.a[4] = result;
    at.set_w(result + 2, 0xC5)?;
    let last = at.w(LAST)? & 0x1F;
    at.cpu.d[0] = last;
    let status = at.w(0x40_83FE)?;
    at.cpu.d[2] = status;
    let mut slot = (last + 1) & 0x1F;
    if slot == 0 && status & 0x400 != 0 {
        slot = 1;
    }
    let base = SLOTS + (slot << 6);
    if at.b(base)? != 1 {
        return Err(at.not("the slot-allocate service when the next slot is not free"));
    }
    for k in 0..0x40 {
        at.set_b(base + k, 0)?;
    }
    at.set_b(base, 2)?;
    at.set_l(base + 4, 0x1C00_300F)?;
    at.set_w(base + 0x3E, 0xFFFF)?;
    at.set_w(LAST, slot)?;
    at.set_w(result, slot)?;
    at.set_w(result + 2, 0)?;
    at.cpu.d[1] = 0;
    at.cpu.d[2] = 0x1C00_300F;
    at.cpu.d[3] = slot;
    at.cpu.a[5] = slot << 6;
    at.cpu.a[6] = (slot << 6) + 0x40;
    at.rts()?;
    Ok(Landed { waiting: false, instructions: 250 })
}

/// A request of the identification services, at `block`: the buffer (long), the length
/// (long), the source in bits 20-23 and the offset in bits 0-19 (long), the key (word), the
/// return code (word).
fn id_read(at: &mut At, block: u32) -> Result<(), NotProvided> {
    at.set_w(block + 0xE, 0)?;
    let buffer = at.l(block)?;
    let length = at.l(block + 4)?;
    let place = at.l(block + 8)?;
    let (source, offset) = (place >> 20 & 0xF, place & 0xF_FFFF);
    if source == 0 {
        let data = identification();
        for k in 0..length {
            let b = data.get((offset + k) as usize).copied().unwrap_or(0xFF);
            at.set_b(buffer.wrapping_add(k), u32::from(b))?;
        }
        return Ok(());
    }
    // an adapter card's own storage, when the program found a card in that position
    let present = at.b(ADAPTERS_PRESENT + (source >> 3))?;
    if present & (0x80 >> (source & 7)) == 0 {
        return at.set_w(block + 0xE, u32::from(NO_ADAPTER));
    }
    let base = 0x60_4000 + ((source - 1) << 15);
    let contiguous = at.b(base + 1)? == 1;
    for k in 0..length {
        let from = if contiguous { base + offset + k } else { base + 2 * (offset + k) + 1 };
        let b = at.b(from)?;
        at.set_b(buffer.wrapping_add(k), b)?;
    }
    Ok(())
}

/// The header of the source in `A0`'s request, into its work area, and checked.
fn id_header(at: &mut At) -> Result<(), NotProvided> {
    let block = at.cpu.a[0];
    at.set_l(block, ID_HEADER)?;
    at.set_l(block + 4, 0x10)?;
    let place = at.l(block + 8)?;
    at.set_l(block + 8, place & 0xFFF0_0000)?;
    at.cpu.a[6] = 0x10;
    id_read(at, block)?;
    if at.w(block + 0xE)? != 0 {
        return Ok(());
    }
    let mut header = [0u8; 16];
    for (k, b) in header.iter_mut().enumerate() {
        *b = at.b(ID_HEADER + k as u32)? as u8;
    }
    let sum = crc(&header, 0xFFFF);
    at.cpu.d[0] = u32::from(sum);
    at.cpu.d[1] = 0x10;
    if sum != CRC_GOOD {
        at.set_w(block + 0xE, u32::from(BAD_CHECK))?;
    }
    Ok(())
}

/// The record with the request's key, into the record work area; return code
/// [`NOT_FOUND`] when the source has none.
fn id_find(at: &mut At, block: u32) -> Result<(), NotProvided> {
    let (buffer, length) = (at.l(block)?, at.l(block + 4)?);
    let kept = at.cpu.a[0];
    at.cpu.a[0] = block;
    id_header(at)?;
    at.cpu.a[0] = kept;
    if at.w(block + 0xE)? == 0 {
        at.set_l(block, ID_RECORD)?;
        at.set_l(block + 4, 10)?;
        let key = at.w(block + 0xC)?;
        let records = at.w(ID_HEADER + 2)?;
        let mut found = false;
        for n in 0..records {
            let place = at.l(block + 8)?;
            at.set_l(block + 8, place & 0xFFF0_0000 | (0x10 + 10 * n))?;
            id_read(at, block)?;
            if at.w(ID_RECORD + 8)? == key {
                found = true;
                break;
            }
        }
        if !found {
            at.set_w(block + 0xE, u32::from(NOT_FOUND))?;
        }
    }
    let _ = (buffer, length);
    Ok(())
}

/// The record-read service: the card's own `VP` record comes from its storage at `3B00`;
/// any other is found in the source's identification data and read from where its record says.
fn id_record(at: &mut At) -> Done {
    let block = at.cpu.d[0];
    let place = at.l(block + 8)?;
    let key = at.w(block + 0xC)?;
    if place & 0xF0_0000 == 0 && key == u32::from(KEY_VP) {
        let buffer = at.l(block)? & 0xFF_FFFF;
        let length = at.l(block + 4)?;
        at.set_w(block + 0xE, 0)?;
        for k in 0..length {
            let b = at.b(VPD + k)?;
            at.set_b(buffer + k, b)?;
        }
        at.rts()?;
        return Ok(Landed { waiting: false, instructions: 40 + 3 * length });
    }
    let (buffer, wanted) = (at.l(block)?, at.l(block + 4)?);
    id_find(at, block)?;
    if at.w(block + 0xE)? == 0 {
        // the record: where its data is, how long it is, its CRC
        at.set_l(block, buffer)?;
        let offset = at.l(ID_RECORD)? & 0xF_FFFF;
        at.set_l(block + 8, place & 0xFFF0_0000 | offset)?;
        let length = at.w(ID_RECORD + 4)?;
        if wanted < length {
            at.set_l(block + 4, wanted)?;
            id_read(at, block)?;
            if at.w(block + 0xE)? == 0 {
                at.set_w(block + 0xE, 0xC4)?;
            }
        } else {
            at.set_l(block + 4, length)?;
            id_read(at, block)?;
            if at.w(block + 0xE)? == 0 {
                let mut data = Vec::with_capacity(length as usize);
                for k in 0..length {
                    data.push(at.b(buffer.wrapping_add(k))? as u8);
                }
                if u32::from(crc(&data, 0xFFFF)) != at.w(ID_RECORD + 6)? {
                    at.set_w(block + 0xE, u32::from(BAD_CHECK))?;
                }
            }
        }
    }
    at.rts()?;
    Ok(Landed { waiting: false, instructions: 600 })
}

/// The most blocks the ROM asks of the disk in one command.
const DISK_CHUNK: u32 = 0x40;
/// The command block the ROM builds, in the card's storage.
const REQUEST: u32 = 0x3A80;
/// The disk at target 0: its command window in the controller's shared storage, the model
/// of a command block the start-up leaves 0x100 above it, its bits in the controller's
/// registers and its DMA channel.
const SHARED: u32 = 0x41_0000;
const WINDOW: u32 = SHARED + 0x600;
const TARGET_BIT: u32 = 0x40;
const CHANNEL_ADDRESS: u32 = 0x40_8420;
const CHANNEL_COUNT: u32 = 0x40_8460;
const CHANNEL_STATUS: u32 = 0x40_8480;
const CHANNEL_CONTROL: u32 = 0x40_84A0;
const CHANNEL_START: u32 = 0x40_84B6;
/// The ROM gives a command thirty rounds of its timer (50,000 counts each).
const DISK_PATIENCE_NS: u64 = 30 * 50_000 * crate::timer::COUNT_NS;
/// Where the directory read leaves the directory's block and its length in bytes.
const DIRECTORY_BLOCK: u32 = 0x4D0;
const DIRECTORY_LENGTH: u32 = 0x4D4;

enum Poll {
    Done,
    Waiting,
}

const WAITING: Landed = Landed { waiting: true, instructions: 80 };

/// Start a read of `count` blocks from `block` into the card's storage at `buffer`.
fn disk_begin(at: &mut At, block: u32, count: u32, buffer: u32) -> Result<(), NotProvided> {
    at.set_b(0x40_83FA, 0xF4)?;
    let mask = at.w(0x40_8408)?;
    at.set_w(0x40_8408, mask | 0xFF00)?;
    let line = at.b(0x40_101F)?;
    at.set_b(0x40_101F, line & 0xF6)?;
    let control = at.b(0x41_8001)?;
    at.set_b(0x41_8001, control & 0x9F)?;
    if control & 2 != 0 {
        return Err(at.not("a disk read while the controller is on its second set of command windows"));
    }
    at.set_b(REQUEST + 0x38, 0)?;
    for k in 0..0x16 {
        let b = at.b(WINDOW + 0x100 + k)?;
        at.set_b(REQUEST + k, b)?;
    }
    at.set_w(REQUEST + 0x16, 0)?;
    at.set_w(REQUEST + 0x1A, 0xFFFF)?;
    at.state.disk = Some(DiskRead { block, left: count, buffer, chunk: 0, kept: (mask, line, control), deadline: crate::Time::ZERO });
    Ok(())
}

/// The next command of the read under way: a READ(10) of up to [`DISK_CHUNK`] blocks.
fn disk_command(at: &mut At) -> Result<(), NotProvided> {
    let Some(mut read) = at.state.disk.clone() else { return Ok(()) };
    let n = read.left.min(DISK_CHUNK);
    at.set_l(REQUEST + 0x3A, n)?;
    at.set_w(REQUEST + 2, 0x0A)?;
    at.set_w(REQUEST + 0x12, n * 8)?;
    at.set_w(REQUEST + 6, n * 512)?;
    at.set_w(REQUEST + 0x0A, n * 512)?;
    at.set_b(REQUEST + 0x1F, 0)?;
    at.set_l(REQUEST + 0x20, read.block)?;
    at.set_l(REQUEST + 0x24, n << 8)?;
    at.set_b(REQUEST + 0x18, 0x18)?;
    at.set_b(REQUEST + 0x1E, 0x28)?;
    for k in 0..0x28 {
        let b = at.b(REQUEST + k)?;
        at.set_b(WINDOW + k, b)?;
    }
    disk_check(at)?;
    at.set_b(0x41_8000, TARGET_BIT)?;
    disk_check(at)?;
    at.set_l(CHANNEL_ADDRESS, read.buffer)?;
    at.set_w(CHANNEL_COUNT, n * 512)?;
    at.set_b(CHANNEL_CONTROL, 0x20)?;
    at.set_w(CHANNEL_START, 0x8000)?;
    if at.w(0x40_841E)? & 0x10 != 0 || at.b(0x40_1019)? & 8 != 0 {
        return Err(at.not("a disk read with a parity error latched as its channel starts"));
    }
    at.set_w(TIMER_LIMIT, 0xC350)?;
    at.set_b(TIMER_CONTROL, 1)?;
    read.chunk = n;
    read.deadline = at.board.now.after(DISK_PATIENCE_NS);
    at.state.disk = Some(read);
    Ok(())
}

fn disk_check(at: &mut At) -> Result<(), NotProvided> {
    let status = at.b(0x41_8006)? << 8 | at.b(0x41_8007)?;
    if status & 0x3800 != 0 || at.b(0x40_1019)? & 1 != 0 {
        return Err(at.not("a disk read with an error latched at the controller"));
    }
    Ok(())
}

/// Move the read under way on: `Done` when all its blocks are in storage.
fn disk_poll(at: &mut At) -> Result<Poll, NotProvided> {
    loop {
        let Some(mut read) = at.state.disk.clone() else { return Ok(Poll::Done) };
        if read.chunk == 0 {
            disk_command(at)?;
            continue;
        }
        if at.b(0x41_8002)? & TARGET_BIT == 0 {
            if at.board.now > read.deadline {
                return Err(at.not("a disk read the controller did not end in the ROM's time"));
            }
            // the ROM counts rounds of its timer while it waits: each round's flag dropped
            if at.b(TIMER_CONTROL)? & 4 != 0 {
                at.set_b(TIMER_CONTROL, 5)?;
            }
            return Ok(Poll::Waiting);
        }
        // ended: the controller's status, the target's, the channel's
        let status = at.b(0x41_8006)? << 8 | at.b(0x41_8007)?;
        if status != 1 {
            return Err(at.not("a disk read the controller ended with an error status"));
        }
        if at.b(0x41_8003)? & TARGET_BIT != 0 {
            at.set_b(0x41_8003, TARGET_BIT)?;
        }
        at.set_b(0x41_8002, TARGET_BIT)?;
        let status_at = at.w(REQUEST + 0x14)?;
        if at.b(SHARED + status_at)? != 0 {
            return Err(at.not("a disk read the disk ended with a status other than good"));
        }
        let channel = at.b(CHANNEL_STATUS)?;
        if channel != 2 {
            return Err(at.not("a disk read whose DMA channel did not run out as the command ended"));
        }
        at.set_b(CHANNEL_STATUS, channel)?;
        if at.b(0x40_1019)? & 9 != 0 {
            return Err(at.not("a disk read that left an error latched at 401019"));
        }
        read.block += read.chunk;
        read.buffer += read.chunk * 512;
        read.left -= read.chunk;
        read.chunk = 0;
        if read.left == 0 {
            let (mask, line, control) = read.kept;
            at.set_b(0x41_8001, control)?;
            at.set_b(0x40_101F, line)?;
            at.set_w(0x40_8408, mask)?;
            at.state.disk = None;
            return Ok(Poll::Done);
        }
        at.state.disk = Some(read);
    }
}

/// What the disk services take of `D0`: the low three bits say what kind of read; the ROM
/// makes them 2 unless they are 4 (a write), and bit 31 picks the tape.
fn disk_request(at: &mut At) -> Result<u32, NotProvided> {
    let d0 = at.cpu.d[0];
    if d0 & 0x8000_0000 != 0 {
        return Err(at.not("the ROM's read service asked for the tape"));
    }
    if d0 & 7 == 4 {
        return Err(at.not("the ROM's read service asked to write"));
    }
    Ok(d0 & !7 | 2)
}

/// The read service: `D1` = the first block, `D2` = how many, `A0` = where to; `D7` bit 31
/// comes back set for a failure (the stand-in stops instead).
fn disk_read_service(at: &mut At) -> Done {
    if at.state.disk.is_none() {
        disk_request(at)?;
        let (block, count, buffer) = (at.cpu.d[1], at.cpu.d[2], at.cpu.a[0]);
        if count == 0 {
            return Err(at.not("the ROM's read service asked for no blocks"));
        }
        disk_begin(at, block, count, buffer)?;
    }
    match disk_poll(at)? {
        Poll::Waiting => Ok(WAITING),
        Poll::Done => {
            at.rts()?;
            Ok(Landed { waiting: false, instructions: 150 })
        }
    }
}

/// The directory service: `D1` = the directory's block, `A0` = where to.  The first block's
/// first long is the number of 32-byte entries (bit 31 set); the service leaves the block at
/// `4D0` and the directory's length at `4D4`, and reads the rest of the directory.
fn disk_directory(at: &mut At) -> Done {
    let (block, buffer) = (at.cpu.d[1], at.cpu.a[0]);
    if at.state.stage == 0 && at.state.disk.is_none() {
        at.cpu.d[7] = 0;
        at.cpu.d[0] = at.cpu.d[0] & !0xFF | at.cpu.d[0] & 0xE0 | 2;
        disk_request(at)?;
        disk_begin(at, block, 1, buffer)?;
    }
    if at.state.stage == 0 {
        if let Poll::Waiting = disk_poll(at)? {
            return Ok(WAITING);
        }
        let first = at.l(buffer)?;
        let entries = first & 0xFF_FFFF;
        if first & 0x8000_0000 == 0 || entries == 0 {
            at.cpu.d[7] |= 0x8000_0000;
            at.rts()?;
            return Ok(Landed { waiting: false, instructions: 200 });
        }
        let length = (entries + 1) << 5;
        let blocks = (length + 0x1FF) >> 9;
        at.set_l(DIRECTORY_BLOCK, block)?;
        at.set_l(DIRECTORY_LENGTH, length)?;
        (at.cpu.d[2], at.cpu.d[3], at.cpu.d[4], at.cpu.d[5], at.cpu.d[6]) = (1, length, 9, blocks, length & 0x1FF);
        if blocks > 1 {
            disk_begin(at, block + 1, blocks - 1, buffer + 0x200)?;
            at.state.stage = 1;
            (at.cpu.d[1], at.cpu.d[2], at.cpu.d[5], at.cpu.d[6]) = (block + 1, blocks - 1, blocks - 1, 0x200);
        } else {
            at.cpu.d[5] = 0;
        }
    }
    if at.state.stage == 1 {
        if let Poll::Waiting = disk_poll(at)? {
            return Ok(WAITING);
        }
        at.state.stage = 0;
    }
    at.rts()?;
    Ok(Landed { waiting: false, instructions: 200 })
}

/// The find service: `D5` = a load's identifier, `A0` = the directory in storage.  `D1` = the
/// load's first block and `D2` = its blocks; `D7` bit 31 when the directory has no such load.
fn disk_find(at: &mut At) -> Done {
    at.cpu.d[7] = 0;
    at.cpu.d[6] = 0x20;
    let length = at.l(DIRECTORY_LENGTH)?;
    let end = at.cpu.a[0].wrapping_add(length);
    at.cpu.a[1] = end;
    let mut entry = at.cpu.a[0] + 0x20;
    let mut looked = 0;
    loop {
        looked += 1;
        if at.l(entry)? == at.cpu.d[5] {
            at.cpu.d[1] = at.l(entry + 4)?;
            at.cpu.d[2] = at.l(entry + 8)?;
            at.cpu.a[0] = entry + 12;
            break;
        }
        entry += 0x20;
        if entry >= end {
            at.cpu.a[0] = entry;
            at.cpu.d[7] |= 0x8000_0000;
            break;
        }
    }
    at.rts()?;
    Ok(Landed { waiting: false, instructions: 6 + 5 * looked })
}

/// A bus error the program expects (it probes for adapter cards): on at the address it left
/// at `46C`.  The ROM's handler pushes a word and every register first and never takes them
/// off; the program sets its stack again.
fn bus_error(at: &mut At) -> Done {
    const LATCH: u32 = 0x40_1008;
    at.push_w(0x0E40)?;
    at.push_registers(ALL_REGISTERS)?;
    let latch = at.w(LATCH)?;
    at.set_w(LATCH, 0x1FF)?;
    let causes: Vec<u32> = (0..9).filter(|n| latch >> n & 1 != 0).collect();
    let [cause] = causes[..] else {
        return Err(at.not("a bus error with no cause, or more than one, in the latch at 401008"));
    };
    let code = 0x41 + cause;
    at.set_b(at.cpu.a[7] + 0x41, code)?;
    if code == 0x48 {
        return Err(at.not("a bus error whose cause is bit 7 of the latch at 401008"));
    }
    let status = at.w(0x40_83FE)?;
    if status & 0xC000 != 0 {
        return Err(at.not("a bus error with bit 15 or 14 of 4083FE set"));
    }
    at.cpu.d[0] = at.cpu.d[0] & 0xFFFF_0000 | status;
    at.cpu.d[1] = 0;
    at.cpu.d[2] = at.cpu.d[2] & 0xFFFF_FF00 | code;
    at.cpu.d[5] = if (0x45..=0x47).contains(&code) { 0x45 } else { 0x40 };
    if status & 0x400 != 0 {
        if code != 3 {
            let (errors, _) = (at.w(0x40_83FC)?, at.w(0x40_83FA)?);
            if errors & 0x0780 != 0 {
                return Err(at.not("a bus error with a storage or parity error latched in 4083FC"));
            }
        }
        if status & 0x800 == 0 {
            return Err(at.not("a bus error with bit 10 of 4083FE set and bit 11 clear"));
        }
    }
    let on = at.l(SLOT_CONTINUE)?;
    at.cpu.a[0] = on;
    at.cpu.pc = on;
    Ok(Landed { waiting: false, instructions: 45 })
}

#[cfg(test)]
mod tests;
