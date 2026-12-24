//! The SCSI controller at `418000` and its 32 KB of shared storage at `410000`, with up to
//! seven targets.
//!
//! | register | what |
//! |---|---|
//! | `418000` | select: bit `0x40 >> n` starts the command block of window `n` (0-6), several at once if several are set; the bit reads 1 until that command ends |
//! | `418001` | control: bit 1 picks the second set of command windows; bit 2 resets the controller (all its registers but `41800C-D`); bit 3 resets it and the bus (all its registers, and every target takes the reset: [`Target::bus_reset`]); bit 4 gives shared-storage writes wrong parity; bits 5-6 enable the level-4 request |
//! | `418002` | a command ended, bit `0x40 >> n`; dropped by writing it |
//! | `418003` | its data phase ended, the same bits, dropped the same way |
//! | `418006-418007` | status: `418007` = the target that ended + 1; `418006` bit 3 = a parity error read from shared storage by the processor, bit 1 = one met by the controller's own data move; dropped by writing |
//! | `41800A` | bits 0-2 hold what is written; bit 4 is a pulse and reads 0 |
//! | `418040-418059` | the command block of the window an own operation serves (its first 0x1A bytes, below); otherwise they hold what is written under their masks ([`HELD_BITS`]); `41804A-B` is left 0 by every command |
//! | the others to `4180FF` | they hold what is written (a stand-in's choice: their functions are not known) |
//!
//! A target's command windows are 1 KB at `410600 + 0x400 n` (the second set `416600 + 0x400
//! n`): a 0x28-byte command block holding a SCSI command at `+0x1E` and, at `+0x14`, where in
//! shared storage the status byte goes.  The data move through DMA channel `n`.  A command ends
//! [`COMMAND_NS`] after its select, plus [`BYTE_NS`] for each byte moved once its channel has
//! been started; then the status byte is stored and the target's bits set.  A select of a
//! target that is not there ends [`SELECTION_TIMEOUT_NS`] later with the target's "command
//! ended" bit and the status word `0x0040 | (target + 1)`: no target answered.
//!
//! A command block's operation byte at `+0x18`: bit 3 = a target takes part (a SCSI command,
//! as above); bit 4 = there are data, their count in the word at `+0x06`; bit 2 clear = a
//! header goes with them, its count in the word at `+0x0E`; bit 0 = the data go from the DMA
//! channel into shared storage (clear: from shared storage to the channel).
//!
//! A target command with a header count moves whole blocks at the target (a disk's 520-byte
//! sector: its 8-byte header, then its 512 bytes of data) and regroups them at the channel the
//! way an own operation moves bytes: toward the channel (a read) all the data parts, then all
//! the headers ([`regroup_out`]); from the channel (a write) all the headers, then all the data
//! parts ([`regroup_in`]).  With no header count the bytes pass as the target moves them.
//!
//! **Own operations** (bit 3 clear) move data between DMA channel `n` and shared storage with
//! no target.  The controller serves one window at a time, the lowest selected first (the
//! order is a stand-in's choice: nothing read of the card's code so far says which a real
//! controller takes first): it
//! copies the block's first 0x1A bytes into `418040-418059` and moves the bytes through them:
//!
//! | block / register | what |
//! |---|---|
//! | `+0x00` / `418040` | where the block's SCSI command is |
//! | `+0x04` / `418044` | the data pointer in shared storage; it goes back to the ring's start (`418048`) when it reaches a 2 KB boundary |
//! | `+0x06` / `418046` | the data count, down to 0 |
//! | `+0x08` / `418048` | the start of the data ring |
//! | `+0x0C` / `41804C` | the header pointer |
//! | `+0x0E` / `41804E` | the header count, down to 0 |
//! | `+0x10` / `418050` | the start of the header area |
//! | `+0x14` / `418054` | where a target's status byte goes |
//! | `+0x18` / `418058` | the operation |
//!
//! Into shared storage the channel's bytes are the header, then the data; out of it, the data,
//! then the header.  The move takes [`BYTE_NS`] a byte; it waits for its channel to be started
//! or to hold bytes fetched ahead.  Then the window's "command ended" and "data phase ended"
//! bits are set and its select bit drops.  A data byte with bad parity read out of shared
//! storage is reported as it is met: the "command ended" bit with status bit 1 alone (no "data
//! phase ended"); the move goes on to its end, which is reported as usual.

use crate::dma::Dma;
use crate::{NotModelled, System, Time};
use solstice_cpu_m68k::Size;

pub const SHARED: std::ops::Range<u32> = 0x41_0000..0x41_8000;
pub const REGISTERS: std::ops::Range<u32> = 0x41_8000..0x41_8100;
pub const TARGETS: usize = 7;
const WINDOW_A: usize = 0x0600;
const WINDOW_B: usize = 0x6600;
/// From a select to the command's data phase or end: a stand-in's choice.
pub const COMMAND_NS: u64 = 50_000;
/// From a select of an address where no target answers to its end: a stand-in's choice of the
/// SCSI standard's recommended selection timeout.
pub const SELECTION_TIMEOUT_NS: u64 = 250_000_000;
/// The status word's bit for a selection no target answered.
pub const NO_TARGET: u8 = 0x40;
/// The rate of the data phase: a stand-in's choice of 5 MB/s.
pub const BYTE_NS: u64 = 200;

const SELECT: usize = 0x00;
const CONTROL: usize = 0x01;
const DONE: usize = 0x02;
const DATA_DONE: usize = 0x03;
const STATUS_HIGH: usize = 0x06;
const STATUS_LOW: usize = 0x07;
const KEPT_BY_RESET: [usize; 2] = [0x0C, 0x0D];
const RESIDUAL: usize = 0x4A;
/// The registers an own operation loads from its command block.
const BLOCK_REGS: usize = 0x40;
const BLOCK_LEN: usize = 0x1A;
const DATA_POINTER: usize = 0x44;
const DATA_COUNT: usize = 0x46;
const RING_START: usize = 0x48;
const HEADER_POINTER: usize = 0x4C;
const HEADER_COUNT: usize = 0x4E;
const OPERATION: usize = 0x58;
/// The data ring's pointer goes back to its start at a boundary of this size.  The size is a
/// stand-in's choice that the card's disk module's pattern writes fit (one 2 KB ring of data
/// for many blocks); no register of the controller's was found to set it.
const RING_BOUNDARY: u16 = 0x800;
/// Operation bits.
const OP_INTO_STORAGE: u8 = 1 << 0;
const OP_NO_HEADER: u8 = 1 << 2;
const OP_TARGET: u8 = 1 << 3;
const OP_DATA: u8 = 1 << 4;
/// The registers that hold only some of the bits written: (register, the bits that hold).
pub const HELD_BITS: [(usize, u8); 26] = [
    (0x0A, 0x07),
    (0x40, 0x7F), (0x41, 0xFF), (0x42, 0x00), (0x43, 0xFF), (0x44, 0x7F), (0x45, 0xFF), (0x46, 0xFF), (0x47, 0xFF),
    (0x48, 0x7F), (0x49, 0xFF), (0x4A, 0xFF), (0x4B, 0xFF), (0x4C, 0x7F), (0x4D, 0xFF), (0x4E, 0x03), (0x4F, 0xFF),
    (0x50, 0x7F), (0x51, 0xFF), (0x52, 0x03), (0x53, 0xFF), (0x54, 0x7F), (0x55, 0xFF), (0x56, 0xFF), (0x57, 0x80),
    (0x58, 0x1F),
];

const CONTROL_WINDOW_B: u8 = 1 << 1;
const CONTROL_RESET: u8 = 1 << 2;
const CONTROL_FULL_RESET: u8 = 1 << 3;
const CONTROL_BAD_PARITY: u8 = 1 << 4;
const CONTROL_INTERRUPTS: u8 = 3 << 5;
const STATUS_PARITY: u8 = 1 << 3;
const STATUS_MOVE_PARITY: u8 = 1 << 1;

/// Which way a command's data go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    None,
    /// From the target to the card.
    In,
    /// From the card to the target.
    Out,
}

/// SCSI status bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Good,
    CheckCondition,
}

impl Status {
    pub fn byte(self) -> u8 {
        match self {
            Status::Good => 0,
            Status::CheckCondition => 2,
        }
    }
}

/// A target's answer to a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: Status,
    pub data: Vec<u8>,
}

impl Reply {
    pub fn good(data: Vec<u8>) -> Reply {
        Reply { status: Status::Good, data }
    }
}

/// Fixed-format sense data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sense {
    pub key: u8,
    /// Byte 2's flags: 0x80 filemark, 0x40 end of medium, 0x20 incorrect length.
    pub flags: u8,
    pub information: Option<i32>,
    pub asc: u8,
    pub ascq: u8,
}

impl Sense {
    pub const ILLEGAL_REQUEST: Sense = Sense { key: 5, flags: 0, information: None, asc: 0x20, ascq: 0 };

    pub fn bytes(&self) -> [u8; 18] {
        let mut s = [0u8; 18];
        s[0] = 0x70;
        s[2] = (self.key & 0x0F) | self.flags;
        if let Some(i) = self.information {
            s[0] |= 0x80;
            s[3..7].copy_from_slice(&i.to_be_bytes());
        }
        s[7] = 10;
        s[12] = self.asc;
        s[13] = self.ascq;
        s
    }
}

/// The REQUEST SENSE answer: `sense` cut or padded to the allocation length (0 = 4 bytes).
pub fn sense_reply(sense: &Sense, allocation: u8) -> Reply {
    let n = if allocation == 0 { 4 } else { usize::from(allocation) };
    let mut d = sense.bytes().to_vec();
    d.resize(n.max(18), 0);
    d.truncate(n);
    Reply::good(d)
}

/// A device on the bus.
pub trait Target {
    fn flow(&self, cdb: &[u8; 10]) -> Flow;
    /// The command; `out` = the bytes the card sent for a [`Flow::Out`] command.
    fn execute(&mut self, cdb: &[u8; 10], out: &[u8]) -> Reply;
    /// The target as a tape unit, when it is one (its cartridge changed from outside).
    fn as_tape(&mut self) -> Option<&mut crate::tape::Tape> {
        None
    }
    /// The same, to look at.
    fn tape(&self) -> Option<&crate::tape::Tape> {
        None
    }
    /// The SCSI bus's reset condition ([`Controller`]'s control bit 3): the target drops what
    /// it was doing and takes up the parameters it has at power-on; by default it has none.
    fn bus_reset(&mut self) {}
    /// The target's own state for a snapshot (not its medium's contents when the medium is the
    /// caller's); by default none.
    fn save(&self, _w: &mut solstice_formats::state::Writer) {}
    fn load(&mut self, _r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        Ok(())
    }
}

impl solstice_formats::state::State for Sense {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&(self.key, self.flags, self.information, self.asc, self.ascq));
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let (key, flags, information, asc, ascq) = r.get()?;
        Ok(Sense { key, flags, information, asc, ascq })
    }
}

/// A target command's bytes toward the DMA channel when headers go with its data: the
/// target's whole blocks (each a header of `header / n` bytes, then its data) regrouped as the
/// controller's own operations move bytes out of its storage -- all the data parts, then all the
/// headers.  `n` blocks of equal length; with no header count, or bytes that are not `n` whole
/// blocks, the stream as the target gave it.
pub fn regroup_out(blocks: &[u8], header: usize) -> Vec<u8> {
    let Some((n, h, block)) = split(blocks.len(), header) else { return blocks.to_vec() };
    let mut out = Vec::with_capacity(blocks.len());
    for k in 0..n {
        out.extend_from_slice(&blocks[k * block + h..(k + 1) * block]);
    }
    for k in 0..n {
        out.extend_from_slice(&blocks[k * block..k * block + h]);
    }
    out
}

/// The DMA channel's bytes for a target when headers go with the data, as the controller's own
/// operations take bytes into its storage -- all the headers, then all the data parts --
/// regrouped into the target's whole blocks ([`regroup_out`]'s inverse).
pub fn regroup_in(stream: &[u8], header: usize) -> Vec<u8> {
    let Some((n, h, block)) = split(stream.len(), header) else { return stream.to_vec() };
    let d = block - h;
    let mut out = Vec::with_capacity(stream.len());
    for k in 0..n {
        out.extend_from_slice(&stream[k * h..(k + 1) * h]);
        out.extend_from_slice(&stream[n * h + k * d..n * h + (k + 1) * d]);
    }
    out
}

/// The blocks a stream of `len` bytes with `header` bytes of headers holds, at 8 bytes a
/// header: (blocks, header bytes each, block length); `None` when they do not divide.
fn split(len: usize, header: usize) -> Option<(usize, usize, usize)> {
    const HEADER: usize = 8;
    if header == 0 || header % HEADER != 0 || len < header {
        return None;
    }
    let n = header / HEADER;
    (len % n == 0 && len / n > HEADER).then_some((n, HEADER, len / n))
}

impl solstice_formats::state::State for Command {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&(self.cdb, self.status_at, self.header));
        match &self.phase {
            Phase::Selected { until } => w.put(&(0u8, *until)),
            Phase::WaitingForChannel => w.put(&(1u8, Time::ZERO)),
            Phase::Moving { until, reply } => {
                w.put(&(2u8, *until));
                w.put(&reply.as_ref().map(|r| (r.status == Status::CheckCondition, r.data.clone())));
            }
            Phase::NoAnswer { until } => w.put(&(3u8, *until)),
            Phase::FromShared { until } => w.put(&(6u8, *until)),
            Phase::OwnWaiting => w.put(&(4u8, Time::ZERO)),
            Phase::Own { until, parity, data } => {
                w.put(&(5u8, *until));
                w.put(&(*parity, *data));
            }
        }
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let (cdb, status_at, header) = r.get()?;
        let (kind, until): (u8, Time) = r.get()?;
        let phase = match kind {
            0 => Phase::Selected { until },
            1 => Phase::WaitingForChannel,
            2 => {
                let reply: Option<(bool, Vec<u8>)> = r.get()?;
                Phase::Moving { until, reply: reply.map(|(check, data)| Reply { status: if check { Status::CheckCondition } else { Status::Good }, data }) }
            }
            3 => Phase::NoAnswer { until },
            6 => Phase::FromShared { until },
            4 => Phase::OwnWaiting,
            5 => {
                let (parity, data) = r.get()?;
                Phase::Own { until, parity, data }
            }
            _ => return Err(r.error("not a phase of a SCSI command")),
        };
        Ok(Command { cdb, status_at, header, phase })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Selected { until: Time },
    WaitingForChannel,
    Moving { until: Time, reply: Option<Reply> },
    /// Nothing answers the selection.
    NoAnswer { until: Time },
    /// A target command whose data out come from shared storage, not a channel (operation bit
    /// 4 clear): its data and headers are taken from the block's areas at `until`.
    FromShared { until: Time },
    /// An own operation waiting for its turn or its channel.
    OwnWaiting,
    /// An own operation whose bytes have moved: it ends at `until`; a parity error met is
    /// reported at `parity`; `data` = it had a data phase.
    Own { until: Time, parity: Option<Time>, data: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Command {
    cdb: [u8; 10],
    status_at: u16,
    /// A target command's header count (the block's `+0x0E`, with operation bit 2 clear): the
    /// headers that go with its data ([`regroup_out`], [`regroup_in`]); 0 for none.
    header: u16,
    phase: Phase,
}

pub struct Controller {
    regs: [u8; 0x100],
    shared: Vec<u8>,
    bad_parity: std::collections::BTreeSet<u16>,
    targets: [Option<Box<dyn Target>>; TARGETS],
    commands: [Option<Command>; TARGETS],
    /// Every command given to a target: (when it ended, target, command).
    pub commands_done: Vec<(Time, usize, [u8; 10])>,
}

impl Default for Controller {
    fn default() -> Controller {
        Controller { regs: [0; 0x100], shared: vec![0; (SHARED.end - SHARED.start) as usize], bad_parity: Default::default(), targets: Default::default(), commands: Default::default(), commands_done: Vec::new() }
    }
}

impl Controller {
    /// A target on the bus at `id` (0-6).
    pub fn attach(&mut self, id: usize, target: Box<dyn Target>) {
        self.targets[id] = Some(target);
    }

    /// The target at `id`, to look at.
    pub fn target(&self, id: usize) -> Option<&(dyn Target + 'static)> {
        self.targets.get(id).and_then(|t| t.as_deref())
    }

    pub fn target_mut(&mut self, id: usize) -> Option<&mut (dyn Target + 'static)> {
        self.targets[id].as_deref_mut()
    }

    /// The commands logged so far, taken from the log.
    pub fn take_commands_done(&mut self) -> Vec<(Time, usize, [u8; 10])> {
        std::mem::take(&mut self.commands_done)
    }

    /// Target `id` has a command under way.
    pub fn busy_at(&self, id: usize) -> bool {
        self.commands.get(id).is_some_and(Option::is_some)
    }

    pub fn next_event(&self) -> Option<Time> {
        self.commands.iter().flatten().filter_map(|c| match c.phase {
            Phase::Selected { until } | Phase::Moving { until, .. } | Phase::NoAnswer { until } | Phase::FromShared { until } => Some(until),
            Phase::Own { until, parity, .. } => Some(parity.map_or(until, |p| p.min(until))),
            Phase::WaitingForChannel | Phase::OwnWaiting => None,
        }).min()
    }

    /// The level-4 request.
    pub fn requesting(&self) -> bool {
        (self.regs[DONE] & 0x7F != 0 && self.regs[CONTROL] & CONTROL_INTERRUPTS != 0) || self.regs[STATUS_HIGH] & STATUS_PARITY != 0
    }

    fn reg(addr: u32) -> Result<usize, NotModelled> {
        if REGISTERS.contains(&addr) {
            Ok((addr - REGISTERS.start) as usize)
        } else {
            Err(NotModelled)
        }
    }

    pub fn read(&mut self, addr: u32, size: Size) -> Result<u32, NotModelled> {
        let n = size.bytes() as usize;
        if SHARED.contains(&addr) {
            let o = (addr - SHARED.start) as usize;
            let bytes = self.shared.get(o..o + n).ok_or(NotModelled)?;
            let v = bytes.iter().fold(0, |v, &b| v << 8 | u32::from(b));
            if (o..o + n).any(|k| self.bad_parity.contains(&(k as u16))) {
                self.regs[STATUS_HIGH] |= STATUS_PARITY;
            }
            return Ok(v);
        }
        let r = Self::reg(addr)?;
        Self::reg(addr + n as u32 - 1)?;
        Ok(self.regs[r..r + n].iter().fold(0, |v, &b| v << 8 | u32::from(b)))
    }

    pub fn write(&mut self, addr: u32, size: Size, value: u32, now: Time) -> Result<(), NotModelled> {
        let n = size.bytes() as usize;
        let bytes = &value.to_be_bytes()[4 - n..];
        if SHARED.contains(&addr) {
            let o = (addr - SHARED.start) as usize;
            self.shared.get_mut(o..o + n).ok_or(NotModelled)?.copy_from_slice(bytes);
            for k in o..o + n {
                if self.regs[CONTROL] & CONTROL_BAD_PARITY != 0 {
                    self.bad_parity.insert(k as u16);
                } else {
                    self.bad_parity.remove(&(k as u16));
                }
            }
            return Ok(());
        }
        let r = Self::reg(addr)?;
        Self::reg(addr + n as u32 - 1)?;
        for (k, &b) in bytes.iter().enumerate() {
            match r + k {
                SELECT => self.select(b, now),
                DONE | DATA_DONE | STATUS_HIGH | STATUS_LOW => self.regs[r + k] &= !b,
                CONTROL if b & (CONTROL_RESET | CONTROL_FULL_RESET) != 0 => {
                    for (i, reg) in self.regs.iter_mut().enumerate() {
                        if b & CONTROL_FULL_RESET != 0 || !KEPT_BY_RESET.contains(&i) {
                            *reg = 0;
                        }
                    }
                    self.regs[CONTROL] = b;
                    self.commands = Default::default();
                    if b & CONTROL_FULL_RESET != 0 {
                        for t in self.targets.iter_mut().flatten() {
                            t.bus_reset();
                        }
                    }
                }
                i => self.regs[i] = b & HELD_BITS.iter().find(|h| h.0 == i).map_or(0xFF, |h| h.1),
            }
        }
        Ok(())
    }

    fn window(&self, t: usize) -> usize {
        (if self.regs[CONTROL] & CONTROL_WINDOW_B != 0 { WINDOW_B } else { WINDOW_A }) + 0x400 * t
    }

    fn select(&mut self, bits: u8, now: Time) {
        for t in (0..TARGETS).filter(|t| bits & 0x40 >> t != 0) {
            let block = &self.shared[self.window(t)..self.window(t) + 0x28];
            if block[0x18] & OP_TARGET == 0 {
                self.commands[t] = Some(Command { cdb: [0; 10], status_at: 0, header: 0, phase: Phase::OwnWaiting });
                continue;
            }
            if self.targets[t].is_none() {
                self.commands[t] = Some(Command { cdb: [0; 10], status_at: 0, header: 0, phase: Phase::NoAnswer { until: now.after(SELECTION_TIMEOUT_NS) } });
                continue;
            }
            let mut cdb = [0u8; 10];
            cdb.copy_from_slice(&block[0x1E..0x28]);
            let status_at = u16::from_be_bytes([block[0x14], block[0x15]]) & 0x7FFF;
            let header = if block[0x18] & OP_NO_HEADER == 0 { u16::from_be_bytes([block[0x0E], block[0x0F]]) } else { 0 };
            let from_shared = block[0x18] & OP_DATA == 0 && self.targets[t].as_ref().is_some_and(|g| g.flow(&cdb) == Flow::Out);
            let phase = if from_shared { Phase::FromShared { until: now.after(COMMAND_NS) } } else { Phase::Selected { until: now.after(COMMAND_NS) } };
            self.commands[t] = Some(Command { cdb, status_at, header, phase });
        }
        self.regs[SELECT] = (0..TARGETS).filter(|&t| self.commands[t].is_some()).fold(0, |s, t| s | 0x40 >> t);
    }

    fn word(&self, r: usize) -> u16 {
        u16::from_be_bytes([self.regs[r], self.regs[r + 1]])
    }

    fn set_word(&mut self, r: usize, v: u16) {
        let held = |i: usize| HELD_BITS.iter().find(|h| h.0 == i).map_or(0xFF, |h| h.1);
        self.regs[r] = (v >> 8) as u8 & held(r);
        self.regs[r + 1] = v as u8 & held(r + 1);
    }

    /// Window `t`'s command ended: its bits set, its select bit dropped.
    fn ended(&mut self, t: usize, data: bool) {
        self.regs[STATUS_HIGH] = 0;
        self.regs[STATUS_LOW] = t as u8 + 1;
        self.regs[DONE] |= 0x40 >> t;
        if data {
            self.regs[DATA_DONE] |= 0x40 >> t;
        }
        self.regs[SELECT] &= !(0x40 >> t);
        self.commands[t] = None;
    }

    /// Own operations: reports due, then the next window's move if none is under way.
    fn advance_own(&mut self, now: Time, dma: &mut Dma, ram: &mut [u8], buffers: &[u8]) {
        for t in 0..TARGETS {
            if let Some(Command { phase: Phase::Own { until, parity, data }, .. }) = &mut self.commands[t] {
                let (until, data) = (*until, *data);
                if parity.is_some_and(|p| p <= now) {
                    *parity = None;
                    self.regs[STATUS_HIGH] |= STATUS_MOVE_PARITY;
                    self.regs[DONE] |= 0x40 >> t;
                }
                if until <= now && self.commands[t].as_ref().is_some_and(|c| matches!(c.phase, Phase::Own { parity: None, .. })) {
                    self.ended(t, data);
                }
            }
        }
        if self.commands.iter().flatten().any(|c| matches!(c.phase, Phase::Own { .. })) {
            return;
        }
        if let Some(t) = (0..TARGETS).find(|&t| self.commands[t].as_ref().is_some_and(|c| c.phase == Phase::OwnWaiting)) {
            let base = crate::dma::buffer_at(t);
            self.own_move(t, now, &mut dma.channels[t], ram, &buffers[base..base + crate::dma::BUFFER_LEN]);
        }
    }

    fn store_shared(&mut self, at: u16, b: u8) {
        let at = at & 0x7FFF;
        self.shared[usize::from(at)] = b;
        if self.regs[CONTROL] & CONTROL_BAD_PARITY != 0 {
            self.bad_parity.insert(at);
        } else {
            self.bad_parity.remove(&at);
        }
    }

    /// Window `t`'s target command whose data out come from shared storage: the block's header
    /// area (`+0x0C`, `+0x12` bytes) and its data ring (`+0x04`, `+0x0A` bytes, going back to
    /// the ring's start `+0x08` at each 2 KB boundary) go to the target, headers then data, and
    /// the command ends.  A stand-in's reading of the block's words `+0x0A` and `+0x12` (the
    /// card's disk module writes a pattern over a unit this way: one 2 KB ring of data for many
    /// blocks).
    fn write_from_shared(&mut self, t: usize, now: Time) {
        let w = self.window(t);
        let word = |at: usize| u16::from_be_bytes([self.shared[w + at], self.shared[w + at + 1]]);
        let (data_at, ring, count, header_at, header_count) = (word(0x04) & 0x7FFF, word(0x08) & 0x7FFF, usize::from(word(0x0A)), word(0x0C) & 0x7FFF, usize::from(word(0x12)));
        let count = if count == 0 { 0x1_0000 } else { count };
        let mut stream: Vec<u8> = (0..header_count).map(|k| self.shared[(usize::from(header_at) + k) & 0x7FFF]).collect();
        let mut p = data_at;
        for _ in 0..count {
            stream.push(self.shared[usize::from(p)]);
            let next = p.wrapping_add(1) & 0x7FFF;
            p = if next % RING_BOUNDARY == 0 { ring } else { next };
        }
        let Some(c) = self.commands[t].take() else { return };
        let header = if header_count > 0 { header_count } else { usize::from(c.header) };
        let reply = match self.targets[t].as_mut() {
            Some(target) => target.execute(&c.cdb, &regroup_in(&stream, header)),
            None => return,
        };
        self.shared[usize::from(c.status_at)] = reply.status.byte();
        crate::log(&mut self.commands_done, (now, t, c.cdb));
        self.regs[RESIDUAL] = 0;
        self.regs[RESIDUAL + 1] = 0;
        self.commands[t] = Some(c);
        self.ended(t, true);
    }

    fn ring_next(&self, p: u16) -> u16 {
        let next = p.wrapping_add(1) & 0x7FFF;
        if next % RING_BOUNDARY == 0 {
            self.word(RING_START)
        } else {
            next
        }
    }

    /// Window `t`'s own operation, if its channel is ready: its block loaded, its bytes moved.
    fn own_move(&mut self, t: usize, now: Time, channel: &mut crate::dma::Channel, ram: &mut [u8], buffer: &[u8]) {
        let win = self.window(t);
        for k in 0..BLOCK_LEN {
            let b = self.shared[win + k];
            self.regs[BLOCK_REGS + k] = b & HELD_BITS.iter().find(|h| h.0 == BLOCK_REGS + k).map_or(0xFF, |h| h.1);
        }
        let op = self.regs[OPERATION];
        let data = if op & OP_DATA != 0 { self.word(DATA_COUNT) } else { 0 };
        let header = if op & OP_NO_HEADER == 0 { self.word(HEADER_COUNT) } else { 0 };
        if data as usize + header as usize > 0 && !channel.ready() {
            return;
        }
        let (mut p, mut h) = (self.word(DATA_POINTER), self.word(HEADER_POINTER));
        let (mut data_moved, mut header_moved, mut parity) = (0u16, 0u16, None);
        if op & OP_INTO_STORAGE != 0 {
            let stream = if data as usize + header as usize > 0 { channel.from_storage(ram, buffer) } else { Vec::new() };
            let mut s = stream.into_iter();
            while header_moved < header {
                let Some(b) = s.next() else { break };
                self.store_shared(h, b);
                h = h.wrapping_add(1) & 0x7FFF;
                header_moved += 1;
            }
            while data_moved < data {
                let Some(b) = s.next() else { break };
                self.store_shared(p, b);
                p = self.ring_next(p);
                data_moved += 1;
            }
        } else {
            let mut stream = Vec::with_capacity(data as usize + header as usize);
            for k in 0..data {
                if parity.is_none() && self.bad_parity.contains(&p) {
                    parity = Some(u64::from(k) + 1);
                }
                stream.push(self.shared[usize::from(p)]);
                p = self.ring_next(p);
            }
            for _ in 0..header {
                stream.push(self.shared[usize::from(h)]);
                h = h.wrapping_add(1) & 0x7FFF;
            }
            let room = channel.capacity().min(stream.len());
            if !stream.is_empty() {
                channel.to_storage(&stream, ram);
            }
            data_moved = room.min(data as usize) as u16;
            header_moved = (room - data_moved as usize) as u16;
        }
        self.set_word(DATA_POINTER, p);
        self.set_word(DATA_COUNT, data - data_moved);
        self.set_word(HEADER_POINTER, h);
        self.set_word(HEADER_COUNT, header - header_moved);
        let bytes = u64::from(data_moved) + u64::from(header_moved);
        let phase = Phase::Own { until: now.after(bytes * BYTE_NS), parity: parity.map(|k| now.after(k * BYTE_NS)), data: op & OP_DATA != 0 };
        if let Some(c) = self.commands[t].as_mut() {
            c.phase = phase;
        }
    }

    /// What is due at or before `now`; `dma` = the channels, which the data move through.
    /// `buffers` = the bus adapter's buffer storage, where the channels keep bytes fetched ahead.
    pub fn advance(&mut self, now: Time, dma: &mut Dma, ram: &mut [u8], buffers: &[u8]) {
        self.advance_with(now, dma, ram, buffers, &mut crate::Absent);
    }

    /// [`Controller::advance`] with the system on the bus: a channel whose control says its
    /// address is a list of the system's storage ([`crate::dma::Channel::through_list`]) moves
    /// its target's bytes to and from the system's storage.
    pub fn advance_with(&mut self, now: Time, dma: &mut Dma, ram: &mut [u8], buffers: &[u8], system: &mut dyn System) {
        self.advance_own(now, dma, ram, buffers);
        for t in 0..TARGETS {
            if let Some(Command { phase: Phase::NoAnswer { until }, .. }) = self.commands[t] {
                if until <= now {
                    self.regs[STATUS_HIGH] = 0;
                    self.regs[STATUS_LOW] = NO_TARGET | (t as u8 + 1);
                    self.regs[DONE] |= 0x40 >> t;
                    self.regs[SELECT] &= !(0x40 >> t);
                    self.commands[t] = None;
                }
                continue;
            }
            if let Some(Command { phase: Phase::FromShared { until }, .. }) = self.commands[t] {
                if until <= now {
                    self.write_from_shared(t, now);
                }
                continue;
            }
            while let (Some(c), Some(target)) = (self.commands[t].as_mut(), self.targets[t].as_mut()) {
                let channel = &mut dma.channels[t];
                match &mut c.phase {
                    Phase::Selected { until } if *until <= now => {
                        let at = *until;
                        c.phase = match target.flow(&c.cdb) {
                            Flow::None => Phase::Moving { until: at, reply: None },
                            _ => Phase::WaitingForChannel,
                        };
                    }
                    Phase::WaitingForChannel if channel.ready() => {
                        let (reply, bytes) = match target.flow(&c.cdb) {
                            Flow::In => {
                                let r = target.execute(&c.cdb, &[]);
                                let n = r.data.len().min(channel.capacity());
                                (Some(r), n)
                            }
                            _ => (None, channel.capacity()),
                        };
                        c.phase = Phase::Moving { until: now.after(bytes as u64 * BYTE_NS), reply };
                    }
                    Phase::Moving { until, reply } if *until <= now => {
                        let header = usize::from(c.header);
                        let reply = match (target.flow(&c.cdb), reply.take()) {
                            (Flow::In, Some(r)) => {
                                let stream = regroup_out(&r.data, header);
                                if channel.through_list() {
                                    channel.to_system(&stream, ram, system);
                                } else {
                                    channel.to_storage(&stream, ram);
                                }
                                r
                            }
                            (Flow::Out, _) => {
                                let out = if channel.through_list() {
                                    channel.from_system(ram, system)
                                } else {
                                    let base = crate::dma::buffer_at(t);
                                    channel.from_storage(ram, &buffers[base..base + crate::dma::BUFFER_LEN])
                                };
                                target.execute(&c.cdb, &regroup_in(&out, header))
                            }
                            _ => target.execute(&c.cdb, &[]),
                        };
                        self.shared[usize::from(c.status_at)] = reply.status.byte();
                        crate::log(&mut self.commands_done, (now, t, c.cdb));
                        self.regs[RESIDUAL] = 0;
                        self.regs[RESIDUAL + 1] = 0;
                        self.ended(t, true);
                    }
                    _ => break,
                }
            }
        }
    }

    /// The controller, its commands under way and its targets' own state.
    pub fn save(&self, w: &mut solstice_formats::state::Writer) {
        w.raw(&self.regs);
        w.bytes(&self.shared);
        w.put(&self.bad_parity);
        w.put(&self.commands);
        for t in &self.targets {
            w.bool(t.is_some());
            if let Some(t) = t {
                t.save(w);
            }
        }
    }

    pub fn load(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.regs.copy_from_slice(r.take(0x100)?);
        let shared = r.bytes()?;
        if shared.len() != self.shared.len() {
            return Err(r.error("the controller's shared storage is not this board's size"));
        }
        self.shared.copy_from_slice(shared);
        self.bad_parity = r.get()?;
        self.commands = r.get()?;
        for t in self.targets.iter_mut() {
            match (r.bool()?, t) {
                (true, Some(t)) => t.load(r)?,
                (false, None) => {}
                _ => return Err(r.error("the snapshot's targets are not the ones attached")),
            }
        }
        Ok(())
    }

    /// Whether a command is in progress on any target (a snapshot is refused meanwhile).
    pub fn busy(&self) -> bool {
        self.commands.iter().any(|c| c.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUFFERS: [u8; 0x3F0] = [0; 0x3F0];

    /// A target that answers INQUIRY with its bytes and takes TEST UNIT READY.
    struct Echo(Vec<u8>, Vec<Vec<u8>>);

    impl Target for Echo {
        fn flow(&self, cdb: &[u8; 10]) -> Flow {
            match cdb[0] {
                0x12 => Flow::In,
                0x0A => Flow::Out,
                _ => Flow::None,
            }
        }
        fn execute(&mut self, cdb: &[u8; 10], out: &[u8]) -> Reply {
            match cdb[0] {
                0x12 => Reply::good(self.0.clone()),
                0x0A => {
                    self.1.push(out.to_vec());
                    Reply::good(vec![])
                }
                _ => Reply { status: Status::CheckCondition, data: vec![] },
            }
        }
    }

    fn block(c: &mut Controller, t: usize, cdb: &[u8], status_at: u16) {
        let win = SHARED.start + (WINDOW_A + 0x400 * t) as u32;
        c.write(win + 0x14, Size::Word, u32::from(status_at), Time::ZERO).unwrap();
        c.write(win + 0x18, Size::Byte, 0x1C, Time::ZERO).unwrap();
        for (k, &b) in cdb.iter().enumerate() {
            c.write(win + 0x1E + k as u32, Size::Byte, u32::from(b), Time::ZERO).unwrap();
        }
    }

    #[test]
    fn whole_blocks_are_regrouped_data_first_toward_the_channel_and_headers_first_from_it() {
        // two 12-byte blocks: an 8-byte header, 4 bytes of data
        let blocks = [1, 1, 1, 1, 1, 1, 1, 1, 0xA, 0xA, 0xA, 0xA, 2, 2, 2, 2, 2, 2, 2, 2, 0xB, 0xB, 0xB, 0xB];
        let out = regroup_out(&blocks, 16);
        assert_eq!(&out[..8], &[0xA, 0xA, 0xA, 0xA, 0xB, 0xB, 0xB, 0xB], "the data parts first");
        assert_eq!(&out[8..], &[1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2], "then the headers");
        assert_eq!(regroup_in(&[&out[8..], &out[..8]].concat(), 16), blocks.to_vec(), "headers first from the channel");
        assert_eq!(regroup_out(&blocks, 0), blocks.to_vec(), "no header count: as the target moves them");
        assert_eq!(regroup_in(&blocks[..21], 16), blocks[..21].to_vec(), "not whole blocks: untouched");
    }

    #[test]
    fn a_read_with_a_header_count_reaches_the_channel_data_first() {
        use crate::disk::{Disk, Identity, MemoryStore, SECTOR};
        let mut c = Controller::default();
        let mut d = Disk::new(Box::new(MemoryStore::new(8)), Identity::new("IBM", "0671", ""));
        // 520-byte blocks; sectors 2 and 3 with headers 0x22/0x33 and data 0xD2/0xD3
        d.execute(&[0x15, 0, 0, 0, 12, 0, 0, 0, 0, 0], &[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 2, 8]);
        let mut blocks = Vec::new();
        for (h, x) in [(0x22u8, 0xD2u8), (0x33, 0xD3)] {
            blocks.extend_from_slice(&[h; 8]);
            blocks.extend_from_slice(&[x; 512]);
        }
        d.execute(&[0x2A, 0, 0, 0, 0, 2, 0, 0, 2, 0], &blocks);
        c.attach(0, Box::new(d));
        let mut dma = Dma::default();
        let mut ram = vec![0u8; 0x1000];
        block(&mut c, 0, &[0x28, 0, 0, 0, 0, 2, 0, 0, 2, 0], 0x10);
        // operation 0x18: a target, data, a header (bit 2 clear), 2 x 8 header bytes
        let win = SHARED.start + WINDOW_A as u32;
        c.write(win + 0x18, Size::Byte, 0x18, Time::ZERO).unwrap();
        c.write(win + 0x0E, Size::Word, 16, Time::ZERO).unwrap();
        c.write(0x41_8000, Size::Byte, 0x40, Time::ZERO).unwrap();
        dma.channels[0] = crate::dma::Channel { address: 0x100, count: 2 * SECTOR as u16, control: crate::dma::LOCAL, active: true, ..Default::default() };
        let mut t = Time::ZERO.after(COMMAND_NS);
        for _ in 0..4 {
            c.advance(t, &mut dma, &mut ram, &BUFFERS);
            t = c.next_event().unwrap_or(t);
        }
        assert!(ram[0x100..0x300].iter().all(|&b| b == 0xD2) && ram[0x300..0x500].iter().all(|&b| b == 0xD3), "the data parts first");
        assert_eq!((&ram[0x500..0x508], &ram[0x508..0x510]), (&[0x22u8; 8][..], &[0x33u8; 8][..]), "then the headers");
    }

    #[test]
    fn a_command_with_data_in_ends_after_its_channel_moved_them() {
        let mut c = Controller::default();
        c.attach(1, Box::new(Echo(vec![1, 2, 3], vec![])));
        let mut dma = Dma::default();
        let mut ram = vec![0u8; 0x1000];
        block(&mut c, 1, &[0x12, 0, 0, 0, 3, 0], 0x10);
        c.write(0x41_8000, Size::Byte, 0x20, Time::ZERO).unwrap();
        let t1 = Time::ZERO.after(COMMAND_NS);
        c.advance(t1, &mut dma, &mut ram, &BUFFERS);
        assert_eq!(c.next_event(), None, "waiting for its channel");
        dma.channels[1].address = 0x100;
        dma.channels[1].count = 0x10;
        dma.channels[1].control = crate::dma::LOCAL;
        dma.write(crate::dma::START, Size::Word, 0x4000).unwrap();
        c.advance(t1, &mut dma, &mut ram, &BUFFERS);
        let end = c.next_event().unwrap();
        assert_eq!(end, t1.after(3 * BYTE_NS));
        c.write(0x41_8001, Size::Byte, 0x60, end).unwrap();
        assert!(!c.requesting());
        c.advance(end, &mut dma, &mut ram, &BUFFERS);
        assert_eq!(&ram[0x100..0x103], &[1, 2, 3]);
        assert_eq!((c.read(0x41_8002, Size::Byte), c.read(0x41_8007, Size::Byte)), (Ok(0x20), Ok(2)));
        assert_eq!(c.read(SHARED.start + 0x10, Size::Byte), Ok(0));
        assert!(c.requesting());
        c.write(0x41_8002, Size::Byte, 0x20, end).unwrap();
        assert!(!c.requesting());
    }

    /// The system's storage, for a channel that moves through a list: what it was given and
    /// what it gives.
    struct Storage(Vec<u8>);

    impl crate::System for Storage {
        fn send(&mut self, _: crate::Send) -> crate::Answer {
            crate::Answer::NoUnit
        }
        fn fetch(&mut self, addr: u32, into: &mut [u8]) -> bool {
            let a = addr as usize;
            match self.0.get(a..a + into.len()) {
                Some(b) => {
                    into.copy_from_slice(b);
                    true
                }
                None => false,
            }
        }
        fn store(&mut self, addr: u32, from: &[u8]) -> bool {
            let a = addr as usize;
            match self.0.get_mut(a..a + from.len()) {
                Some(b) => {
                    b.copy_from_slice(from);
                    true
                }
                None => false,
            }
        }
    }

    #[test]
    fn a_channel_with_a_list_moves_its_targets_bytes_to_and_from_the_systems_storage() {
        let mut c = Controller::default();
        c.attach(1, Box::new(Echo((1..=12).collect(), vec![])));
        let mut dma = Dma::default();
        let mut ram = vec![0u8; 0x1000];
        // the list at 0x200: 8 bytes to 0x500, then (the last) 4 to 0x300
        ram[0x200..0x210].copy_from_slice(&[0x48, 0, 0, 8, 0, 0, 0x05, 0, 0x49, 0, 0, 4, 0, 0, 0x03, 0]);
        let mut system = Storage(vec![0; 0x1000]);
        block(&mut c, 1, &[0x12, 0, 0, 0, 12, 0], 0x10);
        c.write(0x41_8000, Size::Byte, 0x20, Time::ZERO).unwrap();
        dma.channels[1] = crate::dma::Channel { address: 0x200, count: 12, control: 0x03, ..Default::default() };
        assert!(dma.channels[1].through_list());
        dma.write(crate::dma::START, Size::Word, 0x4000).unwrap();
        let mut t = Time::ZERO.after(COMMAND_NS);
        for _ in 0..4 {
            c.advance_with(t, &mut dma, &mut ram, &BUFFERS, &mut system);
            t = c.next_event().unwrap_or(t);
        }
        assert_eq!(&system.0[0x500..0x508], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&system.0[0x300..0x304], &[9, 10, 11, 12]);
        assert_eq!(dma.channels[1].status, crate::dma::ENDED);
        assert!(ram[0x500..0x510].iter().all(|&b| b == 0), "nothing in the card's storage");
        // and out of it: the list's areas in order
        let mut ch = crate::dma::Channel { address: 0x200, count: 12, control: 0x13, active: true, ..Default::default() };
        assert_eq!(ch.from_system(&ram, &mut system), (1..=12).collect::<Vec<u8>>());
        // an area the system refuses: the channel ends in error
        ram[0x20C..0x210].copy_from_slice(&[0xFF, 0xFF, 0xF0, 0]);
        let mut ch = crate::dma::Channel { address: 0x200, count: 12, control: 0x13, active: true, ..Default::default() };
        ch.from_system(&ram, &mut system);
        assert_eq!(ch.status, crate::dma::ENDED | crate::dma::ERROR);
    }

    #[test]
    fn a_command_without_data_ends_on_its_own_and_reports_its_status() {
        let mut c = Controller::default();
        c.attach(0, Box::new(Echo(vec![], vec![])));
        let mut dma = Dma::default();
        let mut ram = vec![0u8; 0x100];
        block(&mut c, 0, &[0x01, 0, 0, 0, 0, 0], 0x20);
        c.write(0x41_8000, Size::Byte, 0x40, Time::ZERO).unwrap();
        c.advance(Time::ZERO.after(COMMAND_NS), &mut dma, &mut ram, &BUFFERS);
        assert_eq!(c.read(SHARED.start + 0x20, Size::Byte), Ok(2));
        assert_eq!(c.read(0x41_8003, Size::Byte), Ok(0x40));
        // nobody at target 5: the selection times out
        block(&mut c, 5, &[0x00], 0);
        c.write(0x41_8000, Size::Byte, 0x02, Time::ZERO).unwrap();
        assert_eq!(c.next_event(), Some(Time::from_ns(SELECTION_TIMEOUT_NS)));
    }

    /// A target that keeps what WRITE(6) sends it where the test can see it.
    struct Kept(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

    impl Target for Kept {
        fn flow(&self, cdb: &[u8; 10]) -> Flow {
            if cdb[0] == 0x0A { Flow::Out } else { Flow::None }
        }
        fn execute(&mut self, _: &[u8; 10], out: &[u8]) -> Reply {
            *self.0.borrow_mut() = out.to_vec();
            Reply::good(vec![])
        }
    }

    #[test]
    fn a_write_whose_data_bit_is_clear_takes_its_headers_and_its_ring_from_shared_storage() {
        let mut c = Controller::default();
        let got = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        c.attach(0, Box::new(Kept(got.clone())));
        let mut dma = Dma::default();
        let mut ram = vec![0u8; 0x100];
        block(&mut c, 0, &[0x0A, 0, 0, 0, 4, 0], 0x20);
        let win = SHARED.start + WINDOW_A as u32;
        // operation 0x09: a target, data not on a channel; ring at 0x2000, 0x800 data bytes
        // from 0x2400 (four 512-byte blocks), headers at 0x0400, 0x20 bytes
        for (at, w) in [(0x04, 0x2400), (0x08, 0x2000), (0x0A, 0x0800), (0x0C, 0x0400), (0x12, 0x0020)] {
            c.write(win + at, Size::Word, w, Time::ZERO).unwrap();
        }
        c.write(win + 0x18, Size::Byte, 0x09, Time::ZERO).unwrap();
        for k in 0..0x20u32 {
            c.write(SHARED.start + 0x400 + k, Size::Byte, 0xE0 + k / 8, Time::ZERO).unwrap();
        }
        c.write(SHARED.start + 0x2000, Size::Byte, 0x11, Time::ZERO).unwrap();
        c.write(SHARED.start + 0x2400, Size::Byte, 0x22, Time::ZERO).unwrap();
        c.write(0x41_8000, Size::Byte, 0x40, Time::ZERO).unwrap();
        c.advance(Time::ZERO.after(COMMAND_NS), &mut dma, &mut ram, &BUFFERS);
        let out = got.borrow().clone();
        assert_eq!(out.len(), 4 * 520, "four whole sectors");
        assert_eq!((out[0], out[8]), (0xE0, 0x22), "the first header, then its data from the pointer");
        assert_eq!((out[2 * 520], out[2 * 520 + 8]), (0xE2, 0x11), "past the 2 KB boundary the ring starts again");
        assert_eq!(c.read(SHARED.start + 0x20, Size::Byte), Ok(0));
        assert_eq!(c.read(0x41_8002, Size::Byte), Ok(0x40), "the command ended");
    }

    #[test]
    fn a_reset_clears_the_controller_but_its_id_and_parity_is_reported() {
        let mut c = Controller::default();
        c.write(0x41_800C, Size::Word, 0x1234, Time::ZERO).unwrap();
        c.write(0x41_8008, Size::Byte, 7, Time::ZERO).unwrap();
        c.write(0x41_8001, Size::Byte, 4, Time::ZERO).unwrap();
        assert_eq!((c.read(0x41_8008, Size::Byte), c.read(0x41_800C, Size::Word)), (Ok(0), Ok(0x1234)));
        c.write(0x41_8001, Size::Byte, 0x10, Time::ZERO).unwrap();
        c.write(0x41_0040, Size::Byte, 0x55, Time::ZERO).unwrap();
        c.write(0x41_8001, Size::Byte, 0, Time::ZERO).unwrap();
        assert_eq!(c.read(0x41_0040, Size::Byte), Ok(0x55));
        assert!(c.requesting());
        assert_eq!(c.read(0x41_8006, Size::Byte), Ok(8));
        assert_eq!(c.read(0x41_8100, Size::Byte), Err(NotModelled));
    }

    #[test]
    fn a_bus_reset_reaches_every_target_and_a_controller_reset_none() {
        struct Resets(std::rc::Rc<std::cell::Cell<u32>>);
        impl Target for Resets {
            fn flow(&self, _: &[u8; 10]) -> Flow {
                Flow::None
            }
            fn execute(&mut self, _: &[u8; 10], _: &[u8]) -> Reply {
                Reply::good(vec![])
            }
            fn bus_reset(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let n = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut c = Controller::default();
        c.attach(0, Box::new(Resets(n.clone())));
        c.attach(3, Box::new(Resets(n.clone())));
        c.write(0x41_8001, Size::Byte, 4, Time::ZERO).unwrap();
        assert_eq!(n.get(), 0, "the controller's own reset leaves the bus alone");
        c.write(0x41_8001, Size::Byte, 8, Time::ZERO).unwrap();
        assert_eq!(n.get(), 2, "the bus reset: both targets");
    }

    #[test]
    fn registers_hold_only_their_bits() {
        let mut c = Controller::default();
        let t0 = Time::ZERO;
        c.write(0x41_800A, Size::Byte, 0xFF, t0).unwrap();
        assert_eq!(c.read(0x41_800A, Size::Byte), Ok(0x07));
        c.write(0x41_800A, Size::Byte, 0x10, t0).unwrap();
        assert_eq!(c.read(0x41_800A, Size::Byte), Ok(0));
        for r in 0x40..0x59u32 {
            c.write(0x41_8000 + r, Size::Byte, 0xFF, t0).unwrap();
        }
        assert_eq!(c.read(0x41_8040, Size::Word), Ok(0x7FFF));
        assert_eq!(c.read(0x41_8042, Size::Word), Ok(0x00FF));
        assert_eq!(c.read(0x41_804E, Size::Word), Ok(0x03FF));
        assert_eq!(c.read(0x41_8056, Size::Word), Ok(0xFF80));
        assert_eq!(c.read(0x41_8058, Size::Byte), Ok(0x1F));
        assert_eq!(c.read(0x41_8046, Size::Word), Ok(0xFFFF));
        c.write(0x41_800C, Size::Byte, 0x40, t0).unwrap();
        c.write(0x41_8001, Size::Byte, 0x04, t0).unwrap();
        assert_eq!((c.read(0x41_800C, Size::Byte), c.read(0x41_8040, Size::Word)), (Ok(0x40), Ok(0)), "the id is kept");
        c.write(0x41_8001, Size::Byte, 0x08, t0).unwrap();
        assert_eq!(c.read(0x41_800C, Size::Byte), Ok(0), "not by the bus's reset");
    }

    #[test]
    fn a_select_of_an_empty_address_ends_with_no_target_after_the_timeout() {
        let mut c = Controller::default();
        let mut dma = Dma::default();
        let mut ram = vec![0u8; 0x100];
        c.write(0x41_8001, Size::Byte, 0x60, Time::ZERO).unwrap();
        block(&mut c, 1, &[0x00], 0);
        c.write(0x41_8000, Size::Byte, 0x20, Time::ZERO).unwrap();
        assert_eq!(c.next_event(), Some(Time::from_ns(SELECTION_TIMEOUT_NS)));
        c.advance(Time::from_ns(SELECTION_TIMEOUT_NS - 1), &mut dma, &mut ram, &BUFFERS);
        assert!(!c.requesting());
        c.advance(Time::from_ns(SELECTION_TIMEOUT_NS), &mut dma, &mut ram, &BUFFERS);
        assert!(c.requesting());
        assert_eq!(c.read(0x41_8002, Size::Byte), Ok(0x20));
        assert_eq!(c.read(0x41_8006, Size::Word), Ok(0x0042), "no target, target 1");
        assert!(!c.busy());
    }

    /// Window `t`'s command block for an own operation: data pointer and ring start `ring`,
    /// `count` data bytes, header pointer `header` with `header_count` bytes.
    fn own_block(c: &mut Controller, t: usize, op: u8, ring: u16, count: u16, header: u16, header_count: u16) {
        let win = SHARED.start + (WINDOW_A + 0x400 * t) as u32;
        for (off, v) in [(0x00, 0x061E), (0x04, ring), (0x06, count), (0x08, ring), (0x0C, header), (0x0E, header_count), (0x10, header)] {
            c.write(win + off, Size::Word, u32::from(v), Time::ZERO).unwrap();
        }
        c.write(win + 0x18, Size::Byte, u32::from(op), Time::ZERO).unwrap();
    }

    fn run(c: &mut Controller, dma: &mut Dma, ram: &mut [u8]) -> Time {
        let mut now = Time::ZERO;
        c.advance(now, dma, ram, &BUFFERS);
        while let Some(t) = c.next_event() {
            now = t;
            c.advance(now, dma, ram, &BUFFERS);
        }
        now
    }

    #[test]
    fn an_own_operation_into_shared_storage_takes_the_header_then_the_data() {
        let mut c = Controller::default();
        let mut dma = Dma::default();
        let mut ram: Vec<u8> = (0..0x400).map(|k| k as u8).collect();
        own_block(&mut c, 0, 0x11, 0x2000, 0x20, 0x0400, 8);
        dma.channels[0] = crate::dma::Channel { address: 0x100, count: 0x28, control: 0x33, active: true, ..Default::default() };
        c.write(0x41_8001, Size::Byte, 0x40, Time::ZERO).unwrap();
        c.write(0x41_8000, Size::Byte, 0x40, Time::ZERO).unwrap();
        assert_eq!(c.read(0x41_8000, Size::Byte), Ok(0x40), "under way");
        let end = run(&mut c, &mut dma, &mut ram);
        assert_eq!(end, Time::ZERO.after(0x28 * BYTE_NS));
        assert_eq!(c.read(0x41_0400, Size::Long), Ok(0x0001_0203));
        assert_eq!(c.read(0x41_2000, Size::Long), Ok(0x0809_0A0B));
        assert_eq!((c.read(0x41_8002, Size::Byte), c.read(0x41_8003, Size::Byte), c.read(0x41_8000, Size::Byte)), (Ok(0x40), Ok(0x40), Ok(0)));
        assert!(c.requesting());
        let regs: Vec<_> = [0x40, 0x44, 0x46, 0x48, 0x4C, 0x4E, 0x50].iter().map(|r| c.read(0x41_8000 + r, Size::Word).unwrap()).collect();
        assert_eq!(regs, [0x061E, 0x2020, 0, 0x2000, 0x0408, 0, 0x0400]);
        assert_eq!(dma.channels[0].status, crate::dma::ENDED);
    }

    #[test]
    fn an_own_operation_out_of_shared_storage_goes_round_its_ring_and_sends_the_header_last() {
        let mut c = Controller::default();
        let mut dma = Dma::default();
        let mut ram = vec![0u8; 0x2000];
        for k in 0..0x800u32 {
            c.write(0x41_2000 + k, Size::Byte, k / 0x100 + 1, Time::ZERO).unwrap();
        }
        c.write(0x41_0400, Size::Long, 0xAABB_CCDD, Time::ZERO).unwrap();
        own_block(&mut c, 0, 0x10, 0x2000, 0xC00, 0x0400, 4);
        dma.channels[0] = crate::dma::Channel { address: 0x0, count: 0xC04, control: 0x23, active: true, ..Default::default() };
        c.write(0x41_8000, Size::Byte, 0x40, Time::ZERO).unwrap();
        run(&mut c, &mut dma, &mut ram);
        assert_eq!((ram[0x7FF], ram[0x800], ram[0xBFF]), (8, 1, 4), "the ring wraps after 2 KB");
        assert_eq!(&ram[0xC00..0xC04], &[0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!((c.read(0x41_8044, Size::Word), c.read(0x41_8046, Size::Word), c.read(0x41_804C, Size::Word)), (Ok(0x2400), Ok(0), Ok(0x0404)));
    }

    #[test]
    fn a_bad_byte_in_an_own_operation_is_reported_before_its_end() {
        let mut c = Controller::default();
        let mut dma = Dma::default();
        let mut ram = vec![0u8; 0x400];
        c.write(0x41_8001, Size::Byte, 0x50, Time::ZERO).unwrap();
        c.write(0x41_2100, Size::Byte, 0xAA, Time::ZERO).unwrap();
        c.write(0x41_8001, Size::Byte, 0x40, Time::ZERO).unwrap();
        own_block(&mut c, 0, 0x14, 0x2000, 0x200, 0, 0);
        dma.channels[0] = crate::dma::Channel { address: 0x0, count: 0x200, control: 0x23, active: true, ..Default::default() };
        c.write(0x41_8000, Size::Byte, 0x40, Time::ZERO).unwrap();
        c.advance(Time::ZERO, &mut dma, &mut ram, &BUFFERS);
        let t = c.next_event().unwrap();
        assert_eq!(t, Time::ZERO.after(0x101 * BYTE_NS));
        c.advance(t, &mut dma, &mut ram, &BUFFERS);
        assert_eq!((c.read(0x41_8002, Size::Byte), c.read(0x41_8003, Size::Byte), c.read(0x41_8006, Size::Byte)), (Ok(0x40), Ok(0), Ok(2)));
        assert!(c.requesting());
        c.write(0x41_8006, Size::Byte, 2, t).unwrap();
        c.write(0x41_8002, Size::Byte, 0x40, t).unwrap();
        let end = c.next_event().unwrap();
        assert_eq!(end, Time::ZERO.after(0x200 * BYTE_NS), "the move goes on");
        c.advance(end, &mut dma, &mut ram, &BUFFERS);
        assert_eq!((c.read(0x41_8002, Size::Byte), c.read(0x41_8003, Size::Byte), c.read(0x41_8006, Size::Byte)), (Ok(0x40), Ok(0x40), Ok(0)));
        assert_eq!(c.read(0x41_8044, Size::Word), Ok(0x2200));
    }

    #[test]
    fn windows_selected_together_are_served_lowest_first_and_wait_for_their_channels() {
        let mut c = Controller::default();
        let mut dma = Dma::default();
        let mut ram = vec![0u8; 0x400];
        own_block(&mut c, 0, 0x14, 0x2000, 0x10, 0, 0);
        own_block(&mut c, 2, 0x14, 0x3000, 0x10, 0, 0);
        dma.channels[2] = crate::dma::Channel { address: 0x80, count: 0x10, control: 0x23, active: true, ..Default::default() };
        c.write(0x41_8000, Size::Byte, 0x50, Time::ZERO).unwrap();
        c.advance(Time::ZERO, &mut dma, &mut ram, &BUFFERS);
        assert_eq!(c.next_event(), None, "window 0 waits for its channel; window 2 waits its turn");
        dma.channels[0] = crate::dma::Channel { address: 0x40, count: 0x10, control: 0x23, active: true, ..Default::default() };
        let end = run(&mut c, &mut dma, &mut ram);
        assert_eq!(end, Time::ZERO.after(0x20 * BYTE_NS));
        assert_eq!((c.read(0x41_8002, Size::Byte), c.read(0x41_8007, Size::Byte), c.read(0x41_8000, Size::Byte)), (Ok(0x50), Ok(3), Ok(0)));
        assert_eq!(c.read(0x41_8048, Size::Word), Ok(0x3000), "the registers show the last window served");
    }

    #[test]
    fn a_channel_hands_its_device_the_bytes_it_fetched_ahead_first() {
        let mut c = Controller::default();
        let mut dma = Dma::default();
        let ram: Vec<u8> = (0..0x200).map(|k| k as u8).collect();
        let mut buffers = [0u8; 0x3F0];
        dma.channels[1] = crate::dma::Channel { address: 0x100, count: 0x50, control: 0x33, ..Default::default() };
        dma.write(crate::dma::START, Size::Word, 0x4000).unwrap();
        struct Good;
        impl crate::dma::Fetch for Good {
            fn good(&mut self, _: &[u8], _: u32, _: usize) -> bool {
                true
            }
        }
        let mut ram2 = ram.clone();
        dma.buffer_only(1, &mut ram2, &mut buffers, &mut Good);
        assert_eq!((dma.channels[1].ahead, dma.channels[1].count, dma.channels[1].active), (0x40, 0x10, false));
        own_block(&mut c, 1, 0x15, 0x2000, 0x50, 0, 0);
        c.write(0x41_8000, Size::Byte, 0x20, Time::ZERO).unwrap();
        let mut now = Time::ZERO;
        loop {
            c.advance(now, &mut dma, &mut ram2, &buffers);
            match c.next_event() {
                Some(t) => now = t,
                None => break,
            }
        }
        let moved: Vec<u8> = (0..0x50).map(|k| c.read(0x41_2000 + k, Size::Byte).unwrap() as u8).collect();
        assert_eq!(moved, ram[0x100..0x150]);
        assert_eq!(dma.channels[1].status, crate::dma::ENDED);
    }
}
