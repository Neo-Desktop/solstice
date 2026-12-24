//! The system bus as the processor sees it.
//!
//! **Concepts.** On the CISC AS/400 the processor reaches the bus (the SPD bus: the service
//! processor, the IOPs) through one instruction the S/38 manual does not have, `0D r,8`: B(r)
//! names a 0x40-byte *bus operation block* the code builds like a message (`7000` descriptor),
//! with the command at +0xC, the port at +0xD, the unit at +0xE, the requesting task or queue at
//! +0x12 and the command's operands at +0x20..+0x3F; the completion comes back synchronously in
//! the block's status byte +0xF (where VLIC's bus manager reads it).
//! `0D r,7` starts the same kind of operation *asynchronously* (IPCF
//! requests): its end arrives later on the queue the block names at +0x12.
//!
//! What arrives from the bus without being asked for -- an IOP's or the SP's message -- is the
//! horizontal microcode's (HLIC's) to deliver: it takes a free receive buffer from the pool at
//! CAT+0xB8, fills it, `EQM`s it on the I/O register table's queue (table at CAT+0x2A, queue at
//! +0x82) and sends a count to the counter at +0x8A, which the licensed internal code's
//! bus-message task waits on.  That half is the processor's
//! ([`Inbound::Message`]); the request end of an asynchronous operation likewise
//! ([`Inbound::RequestEnd`]).
//!
//! So the processor needs two things of a bus: [`Bus::operate`] for the instruction, and a way to
//! post what arrives later, with the step it is due ([`BusIo::post`], the same queue the machine
//! reaches through `Processor::post`).  The bus reaches the processor's storage through
//! [`BusIo`]: guest-like accesses (translated, page by page, watched like a store of the
//! instruction) and raw real-storage access (DMA).
//!
//! The machine's implementation is a bridge onto its bus and IOP models (in the machine crate);
//! [`NoBus`] here is for unit tests.

use crate::address::{RealAddress, Step, VirtualAddress};

/// A program exception raised by an access the bus made through [`BusIo`] (code as SC21-9037
/// numbers them: 0x12 address translation, 0x1A addressing, ...).  `nullify` = the instruction
/// is re-executed after the exception is served; `va` = the faulting address loaded into B1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    pub code: u8,
    pub why: String,
    pub nullify: bool,
    pub va: Option<VirtualAddress>,
}

impl std::fmt::Display for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:02X} {}", self.code, self.why)
    }
}

/// Why a bus operation did not complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BusFault {
    /// A program exception of the instruction (the block or an operand did not translate):
    /// the processor takes it like any other.
    Program(Access),
    /// The bus model cannot go on (a responder's own access failed): the run stops.
    Stop(String),
}

impl From<Access> for BusFault {
    fn from(a: Access) -> Self {
        BusFault::Program(a)
    }
}

/// How the instruction waits for a bus operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issue {
    /// `0D r,8`: the completion is in the block's status byte when the instruction ends.
    Synchronous,
    /// `0D r,7`: the end arrives later, on the queue the block names.
    Asynchronous,
}

/// A bus operation as the instruction issued it.
#[derive(Clone, Debug)]
pub struct BusOp {
    /// B(r): the block's (virtual or V=R) address.
    pub va: VirtualAddress,
    /// The block's real address.
    pub real: RealAddress,
    /// The block as it was when the instruction started.
    pub block: [u8; 0x40],
    pub issue: Issue,
}

/// What the bus did with an operation: the status it left at +0xF (for the trace and the
/// machine's records; the bus has already stored it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    pub status: u8,
}

/// Something the bus delivers to the processor later (HLIC's side of the bus).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inbound {
    /// A unit's message: a receive buffer from the CAT+0xB8 pool (or, when that is empty, the
    /// processor's own overflow area, [`super::HlicLayout::spare_messages`]) filled as `60.. +0xC F0 +0xE unit +0x11 unit address
    /// +0x12 src +0x14 the 12 message bytes, +0x17 = function`, EQM'd on I/O register table
    /// +0x82, and a SENDC of +0x8A.
    Message {
        unit: u8,
        function: u8,
        src: u8,
        ua: u8,
        data: Option<[u8; 12]>,
    },
    /// The end of an asynchronous (`0D r,7`) request whose block is at `va`: the 16-byte reply
    /// blob goes to the request slot +0x18 (the block 0x40 below), the 12-byte op-end
    /// `0000 8002 <id> <status>` to the block +0x34, +0xF = 02, and the block is enqueued on the
    /// SRQ its +0x12 names, waking its waiters (the RISC op-end, byte for byte).
    RequestEnd {
        va: VirtualAddress,
        id: u32,
        blob: [u8; 16],
        status: u32,
    },
    /// The end of a SYNCHRONOUS (`0D r,8`) request whose issuing task waits in the instruction
    /// ([`BusIo::suspend`]): [`Inbound::RequestEnd`]'s bytes into the block (`+0xF` = 02),
    /// nothing enqueued (the block names the task at +0x12, not a queue), and the task made
    /// ready again, past the instruction.
    SynchronousEnd {
        va: VirtualAddress,
        id: u32,
        blob: [u8; 16],
        status: u32,
    },
    /// A unit's IOP-originated IPCF request: an F0 message as
    /// [`Inbound::Message`] builds it (`+0x10` `bus`, `+0x11` `ua`, `+0x12` `src`, `+0x14` the 12
    /// bytes: `+0x17` function 01/81, `+0x18` the request record's REAL address, `+0x1C` the
    /// system's connection id), enqueued not on the I/O register table's queue but on `queue`
    /// (the SRQ, virtual, of the router task that owns the connection: its `RECM`'s F0 path
    /// reads the record) and its waiters woken.  The routing is HLIC's and not documented
    /// (inferred from the licensed internal code's use: the I/O register table's queue is not
    /// where it expects an IOP's request).
    Request {
        queue: VirtualAddress,
        bus: u8,
        ua: u8,
        src: u8,
        data: [u8; 12],
    },
}

/// Whether a synchronous request's issuing task waits for the operation's end
/// ([`BusIo::suspend`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suspended {
    /// The task waits in the instruction; the end comes as [`Inbound::SynchronousEnd`].
    Waiting,
    /// The task runs on: the operation is completed in place.
    Running,
}

/// An [`Inbound`] with the step it is due: the processor's posted event
/// (`Processor::Event`).  Due events are taken after an instruction, in the order they were
/// posted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Posted {
    pub due: Step,
    pub what: Inbound,
}

/// The processor as a bus reaches it during [`Bus::operate`].
pub trait BusIo {
    /// The steps retired (the current instruction counted).
    fn steps(&self) -> Step;
    /// The machine's time, in TOD units (bit 51 = 1 µs, SC21-9037-03 p.9-4) from an origin of no
    /// meaning: the wall's time under `[clock] source = host`, the instructions' and the wait
    /// state's under `instructions`.  Not the time of day: a SETTOD does not move it.  For a unit with a
    /// clock of its own (a card that runs its own code): the steps pass faster than time beside
    /// a busy processor and with it beside a waiting one.
    fn time(&self) -> u64;
    /// Translate a (virtual or V=R) address of one byte.
    fn translate(&mut self, va: VirtualAddress) -> Result<RealAddress, Access>;
    /// Read `n` bytes at `va` as an instruction operand reads them (translated page by page).
    fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, Access>;
    /// Write at `va` as an instruction operand writes (translated page by page, all pages
    /// checked first; watched).
    fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), Access>;
    /// Main store by real address, read raw.
    fn real(&self) -> &[u8];
    /// Write main store at real `real`, raw (a DMA: no translation, no watch).
    fn dma(&mut self, real: RealAddress, data: &[u8]);
    /// A disk read or write the IOP has just done (its data already moved), for an observer's
    /// page log (the default ignores it).
    fn disk_io(&mut self, _io: &DiskIo<'_>) {}
    /// Post something due at step `due` (the processor takes it after that step's instruction).
    fn post(&mut self, due: Step, what: Inbound);
    /// Complete the operation now, in its block, as the instruction ends: a
    /// [`Inbound::RequestEnd`]'s bytes (reply blob, the 12-byte response at `+0x34`, `+0xF` = 02)
    /// without enqueueing the block -- the SYNCHRONOUS IOP request of the disk VLIC (`0D r,8`
    /// command 01).
    fn complete(&mut self, what: Inbound) -> Result<(), Access>;
    /// The issuing task of a synchronous (`0D r,8`) request waits in the instruction until the
    /// operation's end ([`Inbound::SynchronousEnd`]) comes: the other ready tasks run meanwhile,
    /// as they do on a machine whose IOP takes milliseconds to answer.  `Suspended::Running`
    /// when the task cannot wait (task dispatching disabled, or no task): the caller then
    /// completes the operation in place ([`BusIo::complete`]).
    fn suspend(&mut self, block: VirtualAddress) -> Result<Suspended, Access>;
    /// Whether the trace is on (format event text only then).
    fn tracing(&self) -> bool;
    /// One trace line, `[step TASK] text`.
    fn event(&mut self, text: &str);
    /// Have the bus look ([`Bus::look`]) no later than after the instruction of step `at`
    /// (before that step's due events are taken).  The bus is shared by its units, so one
    /// look is kept for all: the earliest asked.  A later ask never postpones or cancels it;
    /// it is used up when the look comes, and every unit that wants another asks again then
    /// (a unit looked at before its own time finds nothing due and asks again).  For a bus
    /// whose units act on their own after some time -- the scripted operator at the control
    /// panel of the SP unit, a card that runs its own code.
    fn look_at(&mut self, at: Step);
    /// The step the clock reaches the machine's time `time` ([`BusIo::time`]) at, as it runs
    /// now -- and no later: beside a busy processor whose steps pass faster than time (under the
    /// host's clock) the step comes early.  Never a step already retired: a time already here
    /// is the next step.
    fn step_at(&self, time: u64) -> Step;
    /// [`BusIo::look_at`] by the machine's time: the look comes at [`BusIo::step_at`] of `at`,
    /// so never later than `at`, and a unit that finds its time not yet come asks again.
    /// The earliest look asked stands, as for [`BusIo::look_at`]: the look is kept as a step,
    /// and once the wait state meets it, also as the time it would come at; it comes at
    /// whichever is first.  For a unit that acts after a time, not after so many of the
    /// processor's instructions.
    fn look_at_time(&mut self, at: u64) {
        let step = self.step_at(at);
        self.look_at(step);
    }
    /// End the run's lap after this instruction, so the host takes what the units said at
    /// this step and not at the lap's end.  The machine's state is the same either way: only
    /// when the host looks changes.
    fn end_lap(&mut self);
}

/// Which way a disk transfer moves the data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    /// From the disk into main store.
    Read,
    /// From main store onto the disk.
    Write,
}

/// A disk transfer as the IOP saw it ([`BusIo::disk_io`]): the command, its run of sectors,
/// the request's buffers (real address, length, in the request's order), its id and when its
/// op-end is due.
#[derive(Clone, Copy, Debug)]
pub struct DiskIo<'a> {
    pub transfer: Transfer,
    pub code: u16,
    pub start: u64,
    pub count: u64,
    pub buffers: &'a [(RealAddress, u64)],
    pub request: u32,
    pub due: Step,
}

/// A system bus.
pub trait Bus {
    /// `0D r,8` / `0D r,7`: perform the operation, store its completion into the block (through
    /// `io`), and post what will arrive later.
    fn operate(&mut self, op: &BusOp, io: &mut dyn BusIo) -> Result<Completion, BusFault>;

    /// The step a [`BusIo::look_at`] asked for has come: the bus may post what is now due
    /// (with `io.post(io.steps(), ..)` it is taken in this very step, after the events posted
    /// before it).  The default looks at nothing.
    fn look(&mut self, _io: &mut dyn BusIo) -> Result<(), BusFault> {
        Ok(())
    }

    /// The S/38 channel behind this bus, whose adapters carry out the operation blocks of the
    /// OU tasks (`Arch::S38`); the default, an AS/400 bus, has none.
    fn channel(&mut self) -> Option<&mut dyn super::channel::Channel> {
        None
    }
}

/// A bus with nothing on it: every operation completes with status 01 and nothing ever
/// answers: for unit tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoBus;

impl Bus for NoBus {
    fn operate(&mut self, op: &BusOp, io: &mut dyn BusIo) -> Result<Completion, BusFault> {
        io.write(op.va + 0xF, &[0x01])?;
        Ok(Completion { status: 0x01 })
    }
}
