//! The system-level IMPI processor: what the CISC AS/400's horizontal microcode (HLIC) gives the
//! vertical licensed internal code (VLIC) -- the task dispatcher, send/receive queues and
//! counters, supervisor linkage, the timers and time of day, address translation and the bus --
//! around the instruction set.
//!
//! **Concepts.**  A *task* is a 256-byte TDE (task
//! dispatching element) holding its IAR, condition code and B0-BF; the *prime TDQ* (CAT+0x50)
//! chains the TDEs that can run and the processor always runs the first.  Tasks talk through
//! *send/receive queues* (SRQ, holding keyed messages, SRMs) and *send/receive counters* (SRC);
//! a receive that finds nothing moves the TDE to the object's wait list without completing, and
//! the task re-executes the receive when a send moves it back (SC21-9037 ch.5).  A
//! *supervisor linkage* (SVL) calls through the 256-entry table at CAT+0x60, saving the caller in
//! a *call/return element* (CRE) from the ACQ at CAT+0x68; `SVX` returns; program exceptions are
//! SVL 0 (SC21 ch.6).  Addresses `8000_xxxx_xxxx` are *V=R* (real = the low 32 bits); others
//! go through HLIC's private hash table to the *primary directory* (PD), one 32-byte entry per
//! 512-byte frame; a miss is a nullifying page-fault exception VLIC serves itself.
//!
//! **Where the semantics come from.**  Each AS/400 form says where it is executed whether a
//! manual page gives its semantics or they are read from VLIC's use of it.  The time model: 1 µs of TOD per
//! instruction at the default rate, and the wait state jumps to the next event.
//!
//! **Where it lives.**  This file: the processor state, the lap and the trait impls.
//! `storage.rs`: translation, operand reads and writes, every store.  `queue.rs`: queues and
//! dispatching.  `linkage.rs`: SVL/SVX and the CRE chain.  `busio.rs`: the bus side of the lap.
//! `trace.rs`: the trace, names and observer plumbing.  `<family>.rs`: the instructions.

/// The machine as the observer sees it, borrowed beside `self.observer`.
macro_rules! view {
    ($s:ident) => {
        $crate::system::observe::View { cpu: &$s.cpu, ring: &$s.ring, at: $crate::address::VirtualAddress::new($s.ipc) }
    };
}

mod binary;
mod branch;
pub mod bus;
pub mod channel;
mod busio;
mod character;
mod clock;
mod compare;
mod convert;
mod decimal;
mod delegated;
mod float;
mod dispatch;
#[cfg(test)]
mod fragments;
mod hold;
mod linkage;
mod pointer;
mod s38;
#[cfg(test)]
mod speed;
pub mod s38vat;
mod queue;
mod storage;
pub mod tlb;
mod stored_pointer;
mod trace;
mod translate;
pub mod names;
pub mod observe;
pub mod ring;
pub mod view;
pub mod processor;
pub mod state;
mod persist;

use std::collections::HashMap;

use crate::address::{Arch, FrameSet, RealAddress, Step, Tde, VirtualAddress, PAGE_BYTES};
use crate::decode::types::{ByteReg, Cc, Reg};
use observe::Observer;

pub use channel::{Bstat, Channel, ChannelIo, ChannelStop, Fob, FobEnd, ObType, OperationBlock};
pub use bus::{Access, Bus, BusFault, BusIo, BusOp, Completion, DiskIo, Inbound, Issue, NoBus, Posted, Suspended, Transfer};
pub use delegated::{Delegated, DelegatedForms};
pub use hold::HoldLayout;
pub use linkage::FratEntry;
pub use storage::{FrameWord, HwaIo};
pub use processor::{HostPace, Mailbox, PaceNotes, RealMem, TaskTimer, TodClock};

/// A V=R address's high half: `8000_xxxx_xxxx` is real address `xxxx_xxxx`.
pub const VR: u64 = 0x8000 << 32;
/// 48-bit address mask.
pub const M48: u64 = (1 << 48) - 1;
/// The CRE's concurrent-exception bit for the task interval timer (+0x74 bit 4, SC21 p.6-4), as
/// the exception SVL's exception halfword carries it.
pub(crate) const TASK_INTERVAL_TIMER: u16 = 0x0800;
/// The TDE's exception code (bytes 98-99, laid out as the CRE's at +74; SC21 p.5-8): the
/// exceptions the task has yet to take.
pub(crate) const TDE_EXCEPTION_CODE: u32 = 0x98;
/// 32-bit mask.
pub const M32: u64 = 0xFFFF_FFFF;

/// The real address a number names (a link or pointer read from storage, a CAT offset, a sum
/// already checked against the main-store size): its low 32 bits.
#[inline]
pub(crate) const fn real(bits: u64) -> RealAddress {
    RealAddress::new(bits as u32)
}
/// TOD bit 51 = 1 microsecond (SC21 p.9-4: bit 41 = 1024 µs).
pub const TOD_US: u64 = 1 << 12;

/// The time one instruction takes while the time of day follows a reference time
/// ([`TodClock::reference`]), in µs; the instruction clock's rate is [`InsnClock`]'s
/// ([`TodClock::insn`]).  A modelling choice, not a measurement.
pub const INSN_US: u64 = 1;

/// How long the S/38 wait state waits, in TOD units, before it looks again for a device's
/// answer to a pending FOB: 10 ms (a modelling choice; the machine serves the wait).
pub const IO_LOOK: u64 = 10_000 * TOD_US;

/// The most of the machine's time a wait-state advance to one bus event carries under a
/// reference time ([`TodClock::carry`]): 10 ms, one disk access of the period (a modelling
/// choice, not a measurement).  The bus's delays in steps keep the events' order; carried
/// whole, an op-end posted 100,000 steps on would be 100 ms of the machine's time.
pub const CARRY_MAX: u64 = 10_000 * TOD_US;

/// The most the carried waits together may hold the machine's time ahead of the host's
/// ([`TodClock::skew`]): one second, so a burst of a hundred disk accesses passes its time in
/// the machine's timers, and the time of day the system shows and keeps in the battery clock
/// is never more than that (and the pace's lead) ahead of the host's.  A wait carried at the
/// bound carries no further: the machine's time then moves with the host's alone.  A modelling
/// choice, not a measurement (issue #407).
pub const SKEW_MAX: u64 = TOD_HZ;

/// TOD units per second: 4,096,000,000 (bit 51 = 1 µs).
pub const TOD_HZ: u64 = 1_000_000 * TOD_US;

/// The instruction clock's rate (no [`TodClock::reference`]): `rate` instructions retire per guest
/// second, so each advances the time of day TOD_HZ / rate units, the remainder carried --
/// `carry` accumulates TOD_HZ per instruction and gives up every whole multiple of `rate`, so N
/// instructions advance exactly floor(N * TOD_HZ / rate) units whatever the rate (no drift).
/// The default [`InsnClock::DEFAULT_RATE`] (1 M/s) is [`INSN_US`] = 1 µs an instruction
/// (chosen here).  A rate is a modelling choice, not a measurement of the 9402:
/// the guest sees time pass as fast as the declared rate says the processor runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InsnClock {
    rate: u64,
    carry: u64,
}

impl Default for InsnClock {
    fn default() -> Self {
        InsnClock { rate: Self::DEFAULT_RATE, carry: 0 }
    }
}

impl InsnClock {
    /// One instruction a microsecond.
    pub const DEFAULT_RATE: u64 = 1_000_000;

    /// `rate` instructions per guest second, taken within 1 ..= 2^48.
    pub fn at_rate(rate: u64) -> InsnClock {
        InsnClock { rate: rate.clamp(1, 1 << 48), carry: 0 }
    }

    /// Instructions per guest second.
    pub fn rate(&self) -> u64 {
        self.rate
    }

    /// The carry: TOD units times `rate` not yet given up (below `rate`).
    pub fn carry(&self) -> u64 {
        self.carry
    }

    /// The clock at `rate` with `carry` (a snapshot's).
    pub fn with_carry(rate: u64, carry: u64) -> InsnClock {
        let c = InsnClock::at_rate(rate);
        InsnClock { carry: carry % c.rate, ..c }
    }

    /// The TOD units `steps` more instructions advance from here (what `steps` calls of
    /// [`InsnClock::advance`] would add up to).
    pub fn units_in(&self, steps: u64) -> u128 {
        (steps as u128 * TOD_HZ as u128 + self.carry as u128) / self.rate as u128
    }

    /// The fewest instructions from here whose time is at least `units` TOD units (`units` <= 0:
    /// toward zero, as many back).
    pub fn steps_reaching(&self, units: i128) -> i128 {
        let (hz, n) = (TOD_HZ as i128, units * self.rate as i128 - self.carry as i128);
        if units <= 0 {
            n / hz
        } else {
            (n + hz - 1) / hz
        }
    }

    /// The TOD units one more instruction advances.
    #[inline]
    pub fn advance(&mut self) -> u64 {
        // carry < rate <= 2^48 before the add and TOD_HZ < 2^32: no overflow
        self.carry += TOD_HZ;
        let units = self.carry / self.rate;
        self.carry %= self.rate;
        units
    }
}

/// Why the system processor stopped: `Processor::Trap`.  (The machine model decides what each
/// means for the machine; the panel shows what VLIC posted before it.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Halt {
    /// An opcode or extender this processor does not implement (UNIMPLEMENTED):
    /// the instruction, what and the task.  IAR is at the instruction.
    Unknown {
        insn: crate::Insn,
        what: String,
        task: String,
    },
    /// `0D r,4` TI, terminate immediately, in machine check mode: the check stop state
    /// (SC21 p.10-417; out of that mode TI is a machine check, reported to VLIC's handler);
    /// `code` = R(r).
    Terminate { reg: u8, code: u16 },
    /// A state the hardware would take as a machine check, or a structure the processor cannot
    /// follow (a receive not satisfied while dispatching is disabled, SC21 p.5-17; a queue
    /// loop; an SVL to an HMC routine).
    Check(String),
    /// The TDQ is empty and no timer and no bus event is pending: nothing can ever run.
    WaitForever,
    /// An observer ended the run.
    Observed(observe::StopReason),
    /// The program reached a path the architecture followed does not have (an AS/400-only HLIC
    /// path on the S/38: a bus operation, a bus message, the CRE-generation counter) or that the
    /// processor does not model for it yet (S/38 address translation): `what` says which.
    NotInArch { arch: Arch, what: String },
}

impl std::fmt::Display for Halt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Halt::Unknown { insn: i, what, task } => {
                write!(
                    f,
                    "UNIMPLEMENTED {what} at {:012X} bytes {} task {task}",
                    i.addr,
                    hex(&i.raw[..i.len as usize])
                )
            }
            Halt::Terminate { reg, code } => {
                write!(
                    f,
                    "TI (0D e4) R{reg:X}={code:04X}: check stop (SC21 p.10-417)"
                )
            }
            Halt::Check(s) => write!(f, "{s}"),
            Halt::WaitForever => write!(f, "wait state: TDQ empty and no timer armed"),
            Halt::Observed(why) => write!(f, "{why}"),
            Halt::NotInArch { arch, what } => write!(f, "not on the {} machine modelled: {what}", arch.name()),
        }
    }
}

/// Where the horizontal microcode (HLIC) keeps its own tables in main store: the hand-over
/// tells the processor, and a snapshot carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HlicLayout {
    /// The hash table: 4-byte entries, [`HlicLayout::hash_entries`] of them, `0` = the end of
    /// a chain, else bytes 1-3 the chain's first frame.
    pub hash_table: RealAddress,
    /// The hash table's entries, a power of two.
    pub hash_entries: u64,
    /// The spare message area: the receive buffers HLIC fills when the pool at CAT+0xB8 is
    /// empty, [`HlicLayout::SPARE_SLOTS`] of 0x40 bytes.
    pub spare_messages: RealAddress,
    /// How far a frame word (a hash entry's or page link's bytes 1-3, the operand word of the
    /// instructions that name a frame) is its frame's real address shifted right: 0, the real
    /// address itself, unless the hand-over sets a unit for a main store above 16 MB.  OS/400
    /// V1's frame word (`FrameWord::DirectoryOffset`) takes none ([`Cpu::frame_word_shift`]).
    pub frame_word_shift: u32,
}

impl HlicLayout {
    /// The spare message area's slots.
    pub const SPARE_SLOTS: u64 = 0x200;

    /// The hash table's entry `h` (`h` below [`HlicLayout::hash_entries`]).
    #[inline]
    pub fn hash_entry(&self, h: u64) -> RealAddress {
        self.hash_table + (4 * h) as u32
    }

    /// The spare message slot a receive buffer counter `n` names.
    #[inline]
    pub fn spare_message(&self, n: u64) -> RealAddress {
        self.spare_messages + (0x40 * (n % Self::SPARE_SLOTS)) as u32
    }
}

/// The task at real `t`, as the unit tests make one current.
#[cfg(test)]
pub(crate) fn test_tde(t: u64) -> Option<Tde> {
    Some(Tde(real(t)))
}

/// A layout for the unit tests: the hash table at `hash_table`, the spare messages at `spare`.
#[cfg(test)]
pub(crate) fn test_hlic(hash_table: u32, hash_entries: u64, spare: u32) -> HlicLayout {
    HlicLayout { hash_table: RealAddress::new(hash_table), hash_entries, spare_messages: RealAddress::new(spare), frame_word_shift: 0 }
}

/// The processor machine check handler's mode (SC21 p.9-8): whether a machine check has been
/// reported to VLIC's handler and not yet reset by RMCM.  A machine check in that mode puts
/// the processor in the check stop state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MachineCheckMode {
    /// No machine check is being handled: the next one is logged and reported.
    #[default]
    Normal,
    /// A machine check was reported to the handler at CAT+0x40 (the log buffer is busy).
    Handling,
}

/// Who made a store into main store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreBy {
    /// An instruction, at the address it named; `from`, a move's source.
    Instruction { va: VirtualAddress, from: Option<VirtualAddress> },
    /// The processor on its own behalf: a page directory entry, a TDE field, a queue link.
    Processor,
    /// An IOP, transferring into main store.
    Dma,
    /// An observer, in a pause it asked for ([`observe::Trapped::write`]), at the address it
    /// named (`va`, when a virtual one).
    Observer { va: Option<VirtualAddress> },
}

/// How an instruction ended when it did not complete.
#[derive(Debug)]
pub(crate) enum Fault {
    /// A program exception (taken as SVL 0).
    Prog(Access),
    /// A receive not satisfied: the task was moved to a wait list; the instruction re-executes.
    Nullify,
    /// The instruction completed and its task waits for the bus (a synchronous request's end,
    /// [`BusIo::suspend`]): dispatched away, resumed past the instruction.
    Suspend,
    /// Not implemented.
    NotImpl(String),
    /// The run stops.
    Halt(Halt),
}

impl From<Access> for Fault {
    fn from(a: Access) -> Self {
        Fault::Prog(a)
    }
}

pub(crate) type R<T> = Result<T, Fault>;

pub(crate) fn prog<T>(code: u8, why: String) -> R<T> {
    Err(Fault::Prog(Access {
        code,
        why,
        nullify: false,
        va: None,
    }))
}

pub(crate) fn check<T>(why: String) -> R<T> {
    Err(Fault::Halt(Halt::Check(why)))
}

/// The stop of a path the architecture followed does not have ([`Halt::NotInArch`]).
pub(crate) fn not_in_arch<T>(arch: Arch, what: String) -> R<T> {
    Err(Fault::Halt(Halt::NotInArch { arch, what }))
}

/// One page directory entry a store covered ([`Cpu::pd_touches`]).
#[derive(Clone, Copy, Debug)]
pub struct PdTouch {
    /// The frame index (real >> 9) and the entry's real address.
    pub e: u64,
    pub at: u64,
    /// The page the VA field named before the store and names now (0: V=R or nothing).
    pub old_page: u64,
    pub new_page: u64,
    /// The store reached the VA field (+8..+E) / the hash-chain link (+5..+7).
    pub va_field: bool,
    pub link: bool,
}

/// `b` as lowercase hex.
pub fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter().fold(String::with_capacity(2 * b.len()), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// The low `bits` bits of `v` (1 ..= 64) as a signed number.
#[inline]
pub(crate) fn sx(v: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((v << shift) as i64) >> shift
}



/// The trace: `[step TASK] event` lines.
pub struct Trace {
    /// What names code addresses.
    pub symbols: Box<dyn names::Symbols>,
    /// Every line, in order.
    pub lines: Vec<String>,
    names: HashMap<u64, String>,
    /// Address-translation exceptions met (the trace shows the first 8).
    faults: u64,
}

impl Trace {
    pub fn new(symbols: Box<dyn names::Symbols>) -> Self {
        Trace {
            symbols,
            lines: Vec::new(),
            names: HashMap::new(),
            faults: 0,
        }
    }
}

impl Cpu {
    /// Follow `arch`, with the System/38's table of operations when it is the System/38.
    pub(crate) fn set_arch(&mut self, arch: Arch) {
        self.arch = arch;
        self.s38_operations = (arch == Arch::S38).then(dispatch::S38Operations::new);
    }
}

/// The machine: what the processor's instructions read and change -- the registers, main
/// store, the clock, the task dispatched, address translation and the work posted to it.
/// An observer sees it, never changes it.
pub struct Cpu {
    /// The architecture the processor follows (set before the hand-over; never changes in a run).
    pub(crate) arch: Arch,
    /// The System/38's treatment of each operation code and extender, while `arch` is the
    /// System/38 ([`Cpu::set_arch`] keeps the two together).
    pub(crate) s38_operations: Option<dispatch::S38Operations>,
    /// Main store, by real address.
    pub mem: RealMem,
    /// Main store size.
    pub ms: u64,
    /// Base registers B0-BF (48 bits).
    pub b: [u64; 16],
    /// The floating-point registers F0..FF of the AS/400's 78 group (CSFRS..STRF
    /// 'Fn, X'xxx'(Bn)'), each holding a long float's bits; the short forms convert on the way
    /// in and out.  Not saved across a task switch: no TDE field for them is known.
    pub(crate) f: [u64; 16],
    pub cc: Cc,
    pub iar: u16,
    /// The current instruction's length (saved in TDEs and CREs).
    pub ilc: u8,
    /// The task running: its TDE, found by translating the TDQ link that dispatched it (the
    /// address VLIC knows it by is [`Cpu::tde_va`]'s).  `None` = the processor wait state.
    pub cur: Option<Tde>,
    /// The current TDE's control byte +0xC, latched at dispatch and DTDQ (SVLM/SVLM1 modes).
    pub(crate) ctl: u8,
    pub disp_enabled: bool,
    /// Whether the task interval timer stood at zero or above when last looked at (each time the
    /// time moves on, and when a quantum is loaded): passing below zero from there is the task
    /// interval timer exception.  Not kept in the state: a resume takes it from the timer.
    pub(crate) task_timer_above: bool,
    /// Whether the current task's TDE holds a task interval timer exception not yet taken
    /// ([`SysImpi::note_task_timer`]).  Not kept in the state: a resume takes it from the TDE.
    pub(crate) task_timer_owed: bool,
    /// Whether a machine check is being handled (TI's machine check, reset by RMCM).
    pub machine_check: MachineCheckMode,
    pub clock: TodClock,
    /// Steps retired: instructions, plus the steps the wait state skips to a pending bus event.
    pub steps: u64,
    /// Where HLIC keeps its own tables.
    pub hlic: HlicLayout,
    pub(crate) pending: Vec<Posted>,
    pub(crate) next_due: u64,
    /// The step after whose instruction the bus looks ([`Bus::look`]); `u64::MAX` = never.
    pub(crate) bus_look: u64,
    /// The tasks waiting in a synchronous bus operation (`0D r,8`) for its end, each by its op
    /// block ([`BusIo::suspend`]), and whether the licensed internal code has taken it off the
    /// prime TDQ since (a DQTDE, [`SysImpi::deq_tde`]).  A waiting task stays where it is --
    /// the dispatcher passes over it -- until [`Inbound::SynchronousEnd`] comes.
    pub(crate) bus_waits: Vec<(Tde, VirtualAddress, bool)>,
    /// The time of day the wait state takes `bus_look` at (`idle_wait`): set when a wait first
    /// meets the look and never moved later until the look is taken, so neither the naps that
    /// pass the time nor a wake-up that runs a few instructions move it.  Not saved: a resumed
    /// wait sets it anew.
    pub(crate) look_due: Option<u128>,
    /// The spare message slot the next receive buffer is taken from, counting up.
    pub(crate) hlic_next: u64,
    /// SRM real address -> the 6-byte address it was sent/enqueued with: RECM/DQM return that
    /// address (SC21 p.5-10; VLIC relies on it: it checks a DQM'd op block against its
    /// virtual pool range and fails when given the V=R alias).
    pub(crate) msg_va: HashMap<u64, u64>,
    /// Queue/counter real address -> the 6-byte address an instruction named it by: what a
    /// waiting or enqueued TDE holds at +0x16 (SC21 p.10-196: the second operand's address as
    /// given; needed: a task is left on a RECM wait list otherwise).
    pub(crate) q_va: HashMap<u64, u64>,
    /// A TDE's address as VLIC gave it to EQTDE (virtual for the tasks VLIC creates in their
    /// own segments), keyed by the TDE's real address.  SC21 p.10-196: the queue fields hold
    /// the operand address as given; the current-TDE address VLIC reads back ('0D r,9') is that
    /// address, and a TDE larger than a page is addressed through it.  Given the real address
    /// instead, VLIC would read the frame after the TDE's first page.
    pub(crate) tde_va: HashMap<u64, u64>,
    /// A busy SRQ's real address -> where its owner's suspended access resumes (`queue.rs`
    /// `Resume`): SC21 p.5-14, the processor records the instruction's interruption point when
    /// it sets the queue busy and restores it when the owner resumes.
    pub(crate) srq_resume: HashMap<u64, u8>,
    /// The processor's wait-state time for `6D eA` STWST, in TOD units: `wait_acc` summed over
    /// the stretches with no task, `wait_mark` the TOD the current stretch began.
    pub(crate) wait_acc: u64,
    pub(crate) wait_mark: Option<u64>,
    /// Instructions executed since power on: the steps but those the wait state passed over
    /// (the front panel's processor meter; not part of the saved state).
    pub executed: u64,
    /// The change bits (RRCRR and EPDE): the frames the processor has stored into since the
    /// IOP last filled them whole (a page-in).
    pub chg: FrameSet,
    /// The lookaside buffer's change bits: the frames stored into through a virtual address
    /// since their change was last merged into their PD entry (the lookaside buffer's copy).
    pub lbchg: FrameSet,
    /// The reference bits (SC21 p.10-199: PD entry bit 41): one per 512-byte frame, set by every
    /// access through a virtual address (`xlate`), reset by EPDE (RRCRR leaves them).  Where the
    /// AS/400 keeps the bit is not documented; kept aside here.
    pub(crate) refb: FrameSet,
    /// The translation cache (`tlb.rs`): pages the translator found present.
    pub tlb: tlb::Tlb,
    /// The pages past the faulting one that the access raising the last address-translation
    /// exception covers (set by `xlate`, loaded into R(C) by the exception SVL).
    pub(crate) fault_span: u16,
    /// The hold-record layout (hold.rs): V2R1 declared by the system (from the load source's LIC
    /// level), else decided at the first hold instruction.
    pub hold_layout: hold::HoldLayout,
    /// The FRAT's entry form (FNC2) on an AS/400: as the system declares it, else `Eight`.
    pub frat_entry: linkage::FratEntry,
    /// How a frame word names a frame (storage.rs): as the system declares it, else V2/V3's.
    /// Unlike `hold_layout` and `frat_entry` it is not carried in the processor's state, and
    /// that is deliberate: the state's version stays as it is, and the system declares the form
    /// again before the first instruction of every IPL, a resume's included (cisc.rs `ipl`).
    /// A restore by another path must declare it too, or it reads the chains in V2/V3's form.
    pub frame_word: storage::FrameWord,
    /// Which HWA immediate asks for the I/O form (storage.rs): as the system declares it.
    pub hwa_io: storage::HwaIo,
    /// EPDE of a V=R entry whose valid bit is set gives the entry the free form (OS/400 V1;
    /// translate.rs): as the system declares it.
    pub epde_frees_valid_vr: bool,
    /// The synchronous bus operation (0D r,8) enables task dispatching, as ETD does (OS/400
    /// V1; busio.rs): as the system declares it.
    pub io_enables_dispatching: bool,
    /// OS/400 V1 (declared): a signed result that overflows is the binary overflow exception
    /// when the task's exception mask allows it (TDE+14, 0x80), as on the System/38
    /// (SC21-9037-03 p.2-20, p.5-6).  Undeclared, the AS/400 takes no exception.
    pub binary_overflow_by_mask: bool,
    /// CAT+0x4A names the current TDE by the address it was enqueued with, as on the System/38
    /// (OS/400 V1); else by its V=R form (V2, V3).  As the system declares it.
    pub current_tde_virtual: bool,
    /// Where TI's code goes in the machine check log (the AS/400; the System/38 logs none):
    /// +0x44 (V2, V3); +0x22 where the system declares it (OS/400 V1, whose machine check
    /// handler tests +0x22 for FFFF/FFFE/FFFD after a TI).
    pub ti_code_at: u32,
    /// 80 e8 SETCA / e9 LCA: the computational-attributes word
    pub(crate) ca: u32,
    /// The address compare facility (SACM, RACM): the compare it holds, and the match the
    /// unit of operation running has met (compare.rs).
    pub(crate) compare: Option<compare::AddressCompare>,
    pub(crate) compare_matched: compare::Matched,
    /// The S/38's OU tasks whose FOB is pending at the device, each waiting on its QCT's SRC
    /// (`s38.rs`).  Saved in [`state::S38State`], beside [`state::State`].
    pub(crate) ou_waiting: Vec<(Tde, RealAddress)>,
    /// Each of those tasks' OU, for [`SysImpi::ou_work_behind`], which finds the IOMQ (B(A))
    /// where the IOM that issued the FOB takes its end when it asks: the queue's page may move
    /// to another frame while the FOB is pending.
    pub(crate) ou_queues: Vec<(Tde, u8)>,
    /// The S/38's I/O resolved address registers (SC21 p.7-34), as AOBs load them: the virtual
    /// address each holds.  Saved in [`state::S38State`].
    pub(crate) io_rars: Vec<Option<VirtualAddress>>,
    /// The S/38: the program exception a channel met in main storage while an OU task ran its
    /// FOB (a data page not resident), handed back to the OU task as its own (`s38.rs`).
    pub(crate) ou_fault: Option<Access>,
    /// The S/38's OU tasks whose pending FOB the device has ended but whose ORE a page fault
    /// kept from completing: the status, the task's checkpoint (SC21 p.6-10), taken up again
    /// when the task is dispatched after the page-in.  Saved in [`state::S38State`].
    pub(crate) ou_ended: Vec<(Tde, s38::Kept)>,
    /// The S/38: the exception SVL being taken is an OU task's, so its CRE is an HMC procedure
    /// CRE (SC21 p.6-4, status bit 1).
    pub(crate) hmc_cre: bool,
    /// The S/38 translator's tables, latched from the CAT at the hand-over (`s38vat.rs`).
    pub(crate) s38_vat: Option<s38vat::S38Vat>,
}

/// The system-level IMPI processor over a bus `B`, its run observed by `O`.
pub struct SysImpi<B: Bus, O: Observer = ()> {
    /// A halt raised between runs, taken at the next step (`halt_at_next_step`).
    pending_halt: Option<Halt>,
    /// The machine.
    pub cpu: Cpu,
    /// The instruments of the run.
    pub(crate) observer: O,
    pub(crate) switches: u64,
    /// The bus (taken out while it operates).
    /// Boxed: the bus is taken out to run with the processor beside it (`look`, `operate`) on
    /// most steps, and a box moves as a pointer where the bus would be copied whole.
    pub(crate) bus: Option<Box<B>>,
    pub(crate) host: Mailbox,
    pub(crate) trace: Option<Trace>,
    /// The address of the instruction executing.
    pub(crate) ipc: u64,
    /// The last instructions started, for a stop report and the observers.
    pub(crate) ring: ring::Ring,
    /// What the operator log says (the host takes them as events): findings the run goes on
    /// past, such as an unbalanced HWA pin count.
    pub(crate) operator_notes: Vec<String>,
    /// What is waking tasks now (told to the observer at each wake).
    waker: observe::Wake,
    /// The address the current send/receive instruction names its object by (`note_traffic`
    /// keys the traffic by it: a pageable queue moves between frames); 0 = none given.
    pub(crate) traffic_va: u64,
    /// Concurrent exception bits (CRE byte X'74', as the high byte of an exception code) that an
    /// instruction raised, presented with its program exception when it ends: on the S/38 an
    /// SVL0/1/2 suspended on a monitored CRE from the ACQ (X'0200', SC21 p.6-5, 2-19, 6-16).
    /// Never left set across instructions.
    pub(crate) pending_concurrent: u16,
    /// The delegated forms that take their implicit SVL instead of being computed.
    pub(crate) delegated: DelegatedForms,
}

impl Cpu {
    /// OS/400 V1's forms, all of them together: the system declares them before the first
    /// instruction of every IPL (cisc.rs `ipl`), a resume's too, since the processor's state
    /// carries only the hold layout and the FRAT's entry form.
    pub fn declare_v1(&mut self) {
        // a frame word is the frame's offset in the primary directory (frame x 32)
        self.frame_word = storage::FrameWord::DirectoryOffset;
        // HWA's I/O form is immediate bit 0x80, and HWA 32 stores word 2 (translate.rs)
        self.hwa_io = storage::HwaIo::Bit80;
        self.epde_frees_valid_vr = true;
        self.io_enables_dispatching = true;
        // a binary overflow is taken by the task's exception mask, as on the System/38: a sum
        // into a halfword that does not fit is the size exception, not the low halfword.  Seen
        // only where an install tape is damaged (a catalogue row's size reads as blanks and the
        // installer's page count overflows its halfword loop limit): the install then stops with
        // MCH1210 as the real machine does, where without it the installer grew a space to 16 MB.
        // The other sources of a binary overflow follow the System/38's rule; V1 has shown none
        self.binary_overflow_by_mask = true;
        // V1's FRAT (CAT+A2) has the System/38's 10-byte entries, as V2R1's and V2R2's
        self.frat_entry = linkage::FratEntry::Ten;
        // V1's holds are the System/38's: the hold hash table and the first available hold
        // record in the CAT (+8A, +92), the two-byte request block and the System/38's record
        self.hold_layout = hold::HoldLayout::S38;
        // its CAT+0x4A names the current TDE by its enqueued address, as the System/38's
        self.current_tde_virtual = true;
        // and its machine check handler reads a TI's code at log +0x22, not +0x44
        self.ti_code_at = 0x22;
    }

    /// R(n): B(n)'s low halfword.
    #[inline]
    pub fn r(&self, n: Reg) -> u64 {
        self.b[n.index()] & 0xFFFF
    }
    #[inline]
    pub fn set_r(&mut self, n: Reg, v: u64) {
        let n = n.index();
        self.b[n] = (self.b[n] & !0xFFFF & M48) | (v & 0xFFFF);
    }
    /// W(n): B(n)'s low word (the AS/400's word registers).
    #[inline]
    pub fn w(&self, n: Reg) -> u64 {
        self.b[n.index()] & M32
    }
    #[inline]
    pub fn set_w(&mut self, n: Reg, v: u64) {
        let n = n.index();
        self.b[n] = (self.b[n] & !M32 & M48) | (v & M32);
    }
    /// r(k): a byte of R(8 + k/2), r(2j) its high byte (SC21 p.2-1).
    #[inline]
    pub fn rb(&self, k: ByteReg) -> u64 {
        let k = k.index();
        let n = 8 + (k >> 1);
        if k % 2 == 0 {
            self.b[n] >> 8 & 0xFF
        } else {
            self.b[n] & 0xFF
        }
    }
    #[inline]
    pub fn set_rb(&mut self, k: ByteReg, v: u64) {
        let k = k.index();
        let n = 8 + (k >> 1);
        if k % 2 == 0 {
            self.b[n] = (self.b[n] & !0xFF00 & M48) | ((v & 0xFF) << 8);
        } else {
            self.b[n] = (self.b[n] & !0xFF & M48) | (v & 0xFF);
        }
    }
    /// The instruction address: `(B0 & ~0xFFFF) | IAR`.
    #[inline]
    pub fn pc(&self) -> u64 {
        (self.b[0] & !0xFFFF & M48) | self.iar as u64
    }
    /// The address B(r) holds: its low 48 bits.
    #[inline]
    pub fn va(&self, r: Reg) -> VirtualAddress {
        VirtualAddress::new(self.b[r.index()])
    }
    /// The V=R address of `real` in the architecture followed ([`Arch::vr`]).
    #[inline]
    pub fn vr(&self, real: RealAddress) -> VirtualAddress {
        self.arch.vr(real)
    }
    /// The real address a V=R address names in the architecture followed ([`Arch::as_vr`]).
    #[inline]
    pub fn as_vr(&self, va: VirtualAddress) -> Option<RealAddress> {
        self.arch.as_vr(va)
    }
    /// Whether `va` is V=R in the architecture followed.
    #[inline]
    pub fn is_vr(&self, va: VirtualAddress) -> bool {
        self.arch.is_vr(va)
    }
}

impl<B: Bus> SysImpi<B> {
    /// [`SysImpi::from_image_observed`] with nothing observing.
    pub fn from_image(img: Vec<u8>, hlic: HlicLayout, bus: B) -> Self {
        Self::from_image_observed(img, hlic, bus, ())
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// Over any main-store image (its length is the main store size), HLIC's tables where
    /// `hlic` places them.
    pub fn from_image_observed(img: Vec<u8>, hlic: HlicLayout, bus: B, observer: O) -> Self {
        let ms = img.len() as u64;
        let frames = img.len() / PAGE_BYTES as usize;
        SysImpi {
            cpu: Cpu {
                arch: Arch::As400,
                s38_operations: None,
                mem: RealMem::from_image(img),
                ms,
                b: [0; 16],
                f: [0; 16],
                cc: Cc::new(0),
                iar: 0,
                ilc: 0,
                cur: None,
                ctl: 0,
                disp_enabled: true,
                task_timer_above: true,
                task_timer_owed: false,
                machine_check: MachineCheckMode::Normal,
                clock: TodClock::default(),
                steps: 0,
                hlic,
                pending: Vec::new(),
                next_due: u64::MAX,
                bus_look: u64::MAX,
                bus_waits: Vec::new(),
                look_due: None,
                hlic_next: 0,
                msg_va: HashMap::new(),
                q_va: HashMap::new(),
                tde_va: HashMap::new(),
                srq_resume: HashMap::new(),
                wait_acc: 0,
                wait_mark: None,
                executed: 0,
                chg: FrameSet::new(frames),
                lbchg: FrameSet::new(frames),
                refb: FrameSet::new(frames),
                tlb: tlb::Tlb::default(),
                fault_span: 0,
                ca: 0,
                hold_layout: hold::HoldLayout::Undecided,
                frat_entry: linkage::FratEntry::Eight,
                frame_word: storage::FrameWord::RealAddress,
                hwa_io: storage::HwaIo::Bits81,
                epde_frees_valid_vr: false,
                io_enables_dispatching: false,
                binary_overflow_by_mask: false,
                current_tde_virtual: false,
                ti_code_at: 0x44,
                compare: None,
                compare_matched: compare::Matched::None,
                ou_waiting: Vec::new(),
                ou_queues: Vec::new(),
                io_rars: vec![None; s38::IO_RARS],
                ou_fault: None,
                ou_ended: Vec::new(),
                hmc_cre: false,
                s38_vat: None,
            },
            observer,
            pending_halt: None,
            switches: 0,
            bus: Some(Box::new(bus)),
            host: Mailbox::default(),
            trace: None,
            ipc: 0,
            ring: ring::Ring::default(),
            operator_notes: Vec::new(),
            waker: observe::Wake::Task,
            traffic_va: 0,
            pending_concurrent: 0,
            delegated: DelegatedForms::default(),
        }
    }

    /// The architecture the processor follows: the AS/400 unless the machine declares another
    /// before the hand-over ([`SysImpi::set_arch`]).
    pub fn arch(&self) -> Arch {
        self.cpu.arch
    }

    /// Follow `arch` from here on: before [`SysImpi::start`], once.
    pub fn set_arch(&mut self, arch: Arch) {
        self.cpu.set_arch(arch);
    }

    /// The bus, when it is not operating.
    pub fn bus(&self) -> Option<&B> {
        self.bus.as_deref()
    }

    pub fn bus_mut(&mut self) -> Option<&mut B> {
        self.bus.as_deref_mut()
    }

    /// The bus taken out (to give it the processor), [`SysImpi::put_bus`] to put it back.
    pub fn take_bus(&mut self) -> Option<Box<B>> {
        self.bus.take()
    }

    pub fn put_bus(&mut self, bus: Box<B>) {
        self.bus = Some(bus);
    }

    /// The observers of the run.
    pub fn observer(&self) -> &O {
        &self.observer
    }

    pub fn observer_mut(&mut self) -> &mut O {
        &mut self.observer
    }

    /// The ring of instructions started, from here on keeping the last `n`.
    pub fn keep_ring(&mut self, n: usize) {
        self.ring = ring::Ring::with_capacity(n);
    }

    /// What the operator log is to be told since the last look (findings the run goes on past).
    pub fn take_operator_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.operator_notes)
    }

    /// The task switches the dispatcher made.
    pub fn switches(&self) -> u64 {
        self.switches
    }

    // ------------------------------------------------------------------ registers
    #[inline]
    pub fn r(&self, n: Reg) -> u64 {
        self.cpu.r(n)
    }
    #[inline]
    pub fn set_r(&mut self, n: Reg, v: u64) {
        self.cpu.set_r(n, v)
    }
    #[inline]
    pub fn w(&self, n: Reg) -> u64 {
        self.cpu.w(n)
    }
    #[inline]
    pub fn set_w(&mut self, n: Reg, v: u64) {
        self.cpu.set_w(n, v)
    }
    #[inline]
    pub fn rb(&self, k: ByteReg) -> u64 {
        self.cpu.rb(k)
    }
    #[inline]
    pub fn set_rb(&mut self, k: ByteReg, v: u64) {
        self.cpu.set_rb(k, v)
    }
    /// B(b) + 12-bit displacement, a 48-bit add (the offset add carries into the SID: V=R images
    /// span segments; harmless, SC21 p.2-17 allows a carry or an exception).
    #[inline]
    pub fn ea(&self, b: Reg, d: u64) -> VirtualAddress {
        self.cpu.va(b) + d
    }
    /// The effective address of a storage operand.
    #[inline]
    pub(crate) fn ea_of(&self, s: crate::decode::types::Storage) -> VirtualAddress {
        self.ea(s.base, s.disp.bits() as u64)
    }
    /// The instruction address `(B0 & ~0xFFFF) | IAR`.
    #[inline]
    pub fn pc(&self) -> u64 {
        self.cpu.pc()
    }

    /// Main storage cleared, as a system reset from the panel leaves it.  For a processor that
    /// runs no further before its next IMPL: nothing derived from main storage (the lookaside
    /// buffers, the current task) is brought into step with it.
    pub fn clear_main_storage(&mut self) {
        self.cpu.mem.clear();
    }

    /// [`Cpu::vr`].
    #[inline]
    pub(crate) fn vr(&self, real: RealAddress) -> VirtualAddress {
        self.cpu.vr(real)
    }
    /// [`Cpu::as_vr`].
    #[inline]
    pub(crate) fn as_vr(&self, va: VirtualAddress) -> Option<RealAddress> {
        self.cpu.as_vr(va)
    }
    /// [`Cpu::is_vr`].
    #[inline]
    pub(crate) fn is_vr(&self, va: VirtualAddress) -> bool {
        self.cpu.is_vr(va)
    }

    /// The TDE of the task running.  Only an instruction asks, and every instruction runs in
    /// a task: the wait state executes none.
    #[inline]
    pub(crate) fn task(&self) -> RealAddress {
        self.cpu.cur.expect("an instruction runs in a task").address()
    }

    /// The HLIC hand-over: dispatch the first TDE on the prime TDQ.
    pub fn start(&mut self) -> Result<(), Halt> {
        if self.cpu.arch == Arch::S38 {
            // the S/38 processor latches the hash table and the primary directory at IMPL
            // (SC21 p.8-4)
            self.cpu.s38_vat = s38vat::S38Vat::latch(&self.cpu);
            self.cpu.tlb_latched();
        }
        let r = (|| -> R<()> {
            let p = self.prime()?;
            let top = self.tde_list(p)?;
            if self.tracing() {
                let names: Vec<String> = top.iter().map(|&t| self.tname_of(Some(t.into()))).collect();
                self.emit(&format!(
                    "HLIC hand-over: prime TDQ {:06X} = {}",
                    p,
                    names.join(" ")
                ));
            }
            self.cpu.cur = None;
            self.dispatch("IPL: first TDE on the prime TDQ")
        })();
        r.map_err(halt_of)
    }

    /// Deliver every posted event due by now (the machine's external line, `MachineModel::
    /// external_line`: what `tick` does after each instruction).
    pub fn deliver_due(&mut self) -> Result<(), Halt> {
        self.take_due().map_err(halt_of)
    }

    /// [`not_in_arch`], told to the trace first.
    pub(crate) fn stop_not_in_arch<T>(&mut self, what: String) -> R<T> {
        if self.tracing() {
            self.emit(&format!("NOT IN ARCH ({}): {what}", self.cpu.arch.name()));
        }
        not_in_arch(self.cpu.arch, what)
    }

    /// `h` stops the run at its next step, as a halt of that step would.
    pub fn halt_at_next_step(&mut self, h: Halt) {
        self.pending_halt = Some(h);
    }

    /// The next timer the wait state waits for (interval timer 2, the clock comparator), in
    /// TOD units.
    pub fn next_timer(&self) -> Option<u128> {
        // an S/38 OU task waiting on its device: the wait state looks again after IO_LOOK (the
        // device's answer is the machine's to give, between laps: `channel_event`)
        let io = (!self.cpu.ou_waiting.is_empty()).then(|| self.cpu.clock.time as u128 + IO_LOOK as u128);
        [self.cpu.clock.it2, self.cpu.clock.clkcmp_due(), io].into_iter().flatten().min()
    }

    /// The wait state the machine serves: no task, no bus event pending, and a timer not yet
    /// reached -- `Some(deadline)` in TOD units.  A look the bus asked for is a wake-up too: its
    /// deadline is the time its step would come at the instruction clock's rate (the wire's
    /// look, 50,000 steps, is 50 ms), after which the wait state runs to the step.
    /// `Processor::run` returns it as `Exit::Idle`; the machine's idle service raises the clock
    /// (or passes the time, under a reference time) and the next lap finds the deadline
    /// reached, or offers the wait again.  Following a reference, the machine's time stands up
    /// to [`TodClock::lead`] past it, the wait state's as the instructions': the wait is only the
    /// part of it beyond that, so the machine's time stays within the lead of the reference
    /// whether the guest computes or waits.
    pub(crate) fn idle_wait(&mut self) -> Option<u64> {
        if self.cpu.cur.is_some() || !self.cpu.pending.is_empty() {
            return None;
        }
        let look = (self.cpu.bus_look != u64::MAX).then(|| {
            let steps = self.cpu.bus_look.saturating_sub(self.cpu.steps);
            let (tod, insn) = (self.cpu.clock.time as u128, &self.cpu.clock.insn);
            // the earlier of the time a wait first set and the time the steps left come at now:
            // under a reference the steps left are as many after a wake-up that ran a few
            // instructions, and the look must not move on with the time of day
            let due = (tod + insn.units_in(steps)).min(self.cpu.look_due.unwrap_or(u128::MAX));
            *self.cpu.look_due.insert(due)
        });
        let t = [self.next_timer(), look].into_iter().flatten().min()?;
        if self.cpu.wait_mark.is_none() {
            self.cpu.wait_mark = Some(self.cpu.clock.time);
        }
        if let Some(h) = self.cpu.clock.reference {
            // the reference time is the clock's, and the wait state carries the machine's time
            // as far as the instructions may: to the deadline, but no further than the lead past
            // the reference.  A lead the instructions took is kept, not slept off: the machine
            // passes only the time from there to the deadline
            let lead_end = h.saturating_add(self.cpu.clock.lead) as u128;
            self.cpu.clock.time = self.cpu.clock.time.max(h).max(t.min(lead_end) as u64);
        }
        if t <= self.cpu.clock.time as u128 || t > u64::MAX as u128 {
            return None;
        }
        // the machine passes the time: the interval running measures no pace, and the time
        // moves on with the reference to the deadline
        self.cpu.clock.pace.waited(t as u64);
        Some(t as u64)
    }

    /// Queue an inbound event (Processor::post).
    pub fn post(&mut self, p: Posted) {
        self.cpu.next_due = self.cpu.next_due.min(p.due.get());
        self.cpu.pending.push(p);
    }

    /// The step the earliest posted event is due at (`u64::MAX`: none).
    pub fn next_due(&self) -> u64 {
        self.cpu.next_due
    }

    /// What is pending, in posting order.
    pub fn pending(&self) -> &[Posted] {
        &self.cpu.pending
    }

    fn take_due(&mut self) -> R<()> {
        if self.cpu.next_due > self.cpu.steps {
            return Ok(());
        }
        let steps = self.cpu.steps;
        let (due, keep): (Vec<Posted>, Vec<Posted>) = std::mem::take(&mut self.cpu.pending)
            .into_iter()
            .partition(|p| p.due.get() <= steps);
        self.cpu.pending = keep;
        self.cpu.next_due = self.cpu.pending.iter().map(|p| p.due.get()).min().unwrap_or(u64::MAX);
        if self.cpu.arch == Arch::S38 {
            if let Some(p) = due.first() {
                return self.stop_not_in_arch(format!("a bus event delivered ({:?}): the S/38 has no bus; its I/O completes through OU tasks (SC21 ch.7)", p.what));
            }
        }
        for p in due {
            match p.what {
                Inbound::Message {
                    unit,
                    function,
                    src,
                    ua,
                    data,
                } => self.deliver_bus_msg(unit, function, src, ua, data)?,
                Inbound::RequestEnd {
                    va,
                    id,
                    blob,
                    status,
                } => self.post_reqend(va, id, blob, status, true)?,
                Inbound::SynchronousEnd { va, id, blob, status } => self.complete_sync(va, id, blob, status)?,
                Inbound::Request { queue, bus, ua, src, data } => self.deliver_request(queue, bus, ua, src, data)?,
            }
        }
        Ok(())
    }

    /// After every instruction (and every wait-state skip): TOD advances one instruction's time
    /// ([`InsnClock`]; 1 µs by default; following a reference time, by the host pace,
    /// [`HostPace`]: never nothing); due bus events are delivered; interval timer 2 and the
    /// clock comparator are checked.
    fn tick(&mut self) -> R<()> {
        match self.cpu.clock.reference {
            None => self.cpu.clock.time = self.cpu.clock.time.wrapping_add(self.cpu.clock.insn.advance()),
            Some(h) => {
                let c = &mut self.cpu.clock;
                c.time = c.pace.advance(c.time, h, c.lead);
            }
        }
        self.cpu.clock.synced = self.cpu.steps;
        // before the events and timers below, which can switch the task away
        self.note_task_timer()?;
        self.waker = observe::Wake::Bus;
        if self.cpu.steps >= self.cpu.bus_look {
            self.cpu.bus_look = u64::MAX;
            self.cpu.look_due = None;
            self.bus_looks()?;
        }
        if !self.cpu.pending.is_empty() {
            self.take_due()?;
        }
        self.waker = observe::Wake::Timer;
        self.fire_timers()
    }

    /// Every timer the time of day has reached fires: interval timer 2 ([`Self::timer_pop`])
    /// and the clock comparator, which SENDCs the counter at CAT+0x82 once (SC21 p.9-5).
    fn fire_timers(&mut self) -> R<()> {
        if self.cpu.clock.it2.is_some_and(|t| self.cpu.clock.time as u128 >= t) {
            self.timer_pop()?;
        }
        let tod = self.cpu.clock.tod() as u128;
        if self.cpu.clock.clkcmp.is_some_and(|t| tod >= t) {
            if self.cpu.arch == Arch::S38 && self.tracing() {
                let t = self.cpu.clock.clkcmp.unwrap_or(0);
                self.emit(&format!("S38 CLOCK COMPARATOR fires: TOD {tod:016X} >= {t:016X}, SENDC CAT+82"));
            }
            self.cpu.clock.clkcmp = None;
            let s = self.obj(self.va6(real(0x82)))?;
            self.send_count(s, queue::Sender::Hlic { why: "clock comparator", noswitch: false })?;
        }
        Ok(())
    }

    /// Interval timer 2 passed zero: reload it when repeating (the doubleword at CAT+0x70) and
    /// SENDC the counter at CAT+0x7A (SC21 p.9-5).
    fn timer_pop(&mut self) -> R<()> {
        let src = self.obj(self.va6(real(0x7A)))?;
        if self.cpu.clock.it2_rep {
            let dw = self.obj(self.va6(real(0x72)))?;
            self.cpu.clock.it2 = Some(self.cpu.clock.time as u128 + self.cpu.mem.u64(dw) as u128);
        } else {
            self.cpu.clock.it2 = None;
        }
        self.send_count(src, queue::Sender::Hlic { why: "interval timer 2", noswitch: false })?;
        Ok(())
    }

    // ------------------------------------------------------------------ run loop
    /// Run until `steps` reaches `limit`, or the processor stops, with no machine to serve the
    /// wait state: it advances to the next pending bus event, else TOD jumps to the next timer
    /// (`Processor::run` hands that wait to the machine instead).
    pub fn run_to(&mut self, limit: u64) -> Result<(), Halt> {
        while self.cpu.steps < limit {
            self.lap_one().map_err(halt_of)?;
        }
        Ok(())
    }

    /// One trip of the run loop: one instruction, or one wait-state advance.
    #[inline]
    pub(crate) fn lap_one(&mut self) -> R<()> {
        if self.cpu.cur.is_none() {
            if self.cpu.wait_mark.is_none() {
                self.cpu.wait_mark = Some(self.cpu.clock.time);
            }
            if !self.cpu.pending.is_empty() || self.cpu.bus_look != u64::MAX {
                // under a reference time the advance to a bus event carries the machine's time
                // by the event's latency (`carry`); a timer due first is served first
                if self.cpu.clock.reference.is_some() && !self.cpu.pending.is_empty() && self.cpu.next_due <= self.cpu.bus_look && self.cpu.next_due > self.cpu.steps {
                    let c = &self.cpu.clock;
                    let now = c.time.max(c.reference.unwrap_or(0));
                    // no further than the skew's bound: there the advance carries nothing
                    let room = SKEW_MAX.saturating_sub(c.skew);
                    let units = c.insn.units_in(self.cpu.next_due - self.cpu.steps).min(CARRY_MAX.min(room) as u128) as u64;
                    let to = now.saturating_add(units);
                    match self.next_timer() {
                        Some(t) if t <= to as u128 => {
                            let d = (t as u64).saturating_sub(now);
                            self.cpu.clock.carry(d);
                            return self.fire_timers();
                        }
                        _ => self.cpu.clock.carry(units),
                    }
                }
                // the next bus event, or the look the bus asked for: the wait state runs to its
                // step.  Jumping the time of day to the next timer instead would carry it past
                // the reference the machine reports under the host clock; there it then stands
                // while the tasks run, and VLIC's timer task, whose clock comparator is due within
                // the time of day's unchanged bits 0-41, would spin until the wall caught up
                self.cpu.steps = self.cpu.steps.max(self.cpu.next_due.min(self.cpu.bus_look));
                return self.tick();
            }
            let Some(t) = self.next_timer() else {
                return Err(Fault::Halt(Halt::WaitForever));
            };
            if self.cpu.arch == Arch::S38 && self.tracing() && (t > u64::MAX as u128 || (t as u64) < self.cpu.clock.time) {
                let (a, b) = (self.cpu.clock.it2, self.cpu.clock.clkcmp);
                self.emit(&format!("S38 WAIT SKIP to {t:X} from time {:016X} (it2 {a:X?}, clkcmp {b:X?} at TOD {:016X})", self.cpu.clock.time, self.cpu.clock.tod()));
            }
            // (following a reference time the clock may already be past the timer: never lower it)
            self.cpu.clock.time = if self.cpu.clock.reference.is_some() { self.cpu.clock.time.max(t as u64) } else { t as u64 };
            return self.fire_timers();
        }
        self.cpu.executed += 1;
        if let Some(t) = self.hmc_task() {
            return self.ou_step(t);
        }
        self.step()
    }

    /// The exception SVL (SVL 0) of a fault taken outside an instruction's own execution: an
    /// instruction-fetch fault, an address compare, a program exception.  `true` when it was
    /// taken.  `false` when the task now waits on the ACQ: no CRE was available on its list or
    /// the ACQ, and an SVL then puts its task in a wait on the ACQ (SC21 ch.6, as `svl` does
    /// for the SVL instructions; inferred for the exception SVL, which is an SVL) -- the task is
    /// dispatched away with its IAR at the faulting instruction and ILC 0, so that the fetch or
    /// the instruction, and its exception, come again when a CRE is returned.  The SVL's own
    /// failure otherwise is a machine check.
    fn exception_svl(&mut self, va: Option<u64>, code: u16, what: &str) -> R<bool> {
        match self.svl(0, linkage::SvlOperands { b1: va.map(VirtualAddress::new), ..Default::default() }, code) {
            Ok(()) => Ok(true),
            Err(Fault::Halt(h)) => Err(Fault::Halt(h)),
            Err(Fault::Nullify) => {
                let c = self.cpu.cur.expect("an exception SVL in a task").address();
                self.save_state(c)?;
                self.dispatch(&format!("{what} exception SVL: no CRE, the task waits on the ACQ"))?;
                Ok(false)
            }
            Err(e) => check(format!("{what} exception SVL failed: {e:?}")),
        }
    }

    /// The task interval timer looked at as the time moves on: when it has passed below zero
    /// while the current timed task runs (it counts only then: stopped while dispatching is
    /// disabled, and for an untimed task), the exception is put in the task's TDE (the exception
    /// code, +98), as pending.  It is taken before the task's next instruction, whether that comes
    /// now or, the task switched away first, when it is dispatched again: "if the exception code
    /// is nonzero in the new task TDE, the exception is presented via an exception SVL" (SC21
    /// p.5-16).
    fn note_task_timer(&mut self) -> R<()> {
        let above = self.cpu.clock.task.at_or_above_zero(self.cpu.clock.time);
        let was = std::mem::replace(&mut self.cpu.task_timer_above, above);
        if above || !was || !matches!(self.cpu.clock.task, TaskTimer::Running { .. }) {
            return Ok(());
        }
        match self.cpu.cur.map(Tde::address) {
            Some(t) if self.timed(t) => self.set_task_timer_owed(t, true),
            _ => Ok(()),
        }
    }

    /// The task interval timer bit of the current task `t`'s exception code (TDE+98 bit 4), and
    /// the processor's own note of it.
    fn set_task_timer_owed(&mut self, t: RealAddress, owed: bool) -> R<()> {
        let code = self.cpu.mem.u16(t + TDE_EXCEPTION_CODE) & !TASK_INTERVAL_TIMER;
        let code = if owed { code | TASK_INTERVAL_TIMER } else { code };
        self.w16(self.vr(t + TDE_EXCEPTION_CODE), code as u64)?;
        self.cpu.task_timer_owed = owed;
        Ok(())
    }

    fn step(&mut self) -> R<()> {
        if let Some(m) = self.cpu.wait_mark.take() {
            self.cpu.wait_acc = self.cpu.wait_acc.wrapping_add(self.cpu.clock.time.saturating_sub(m));
        }
        self.waker = observe::Wake::Task;
        let flow = self.observer.before(&view!(self), VirtualAddress::new(self.pc()));
        self.observed(flow, false)?;
        let pc = self.pc();
        self.ipc = pc;
        if self.cpu.task_timer_owed && self.cpu.disp_enabled {
            // the task interval timer passed zero in a timed task (SC21 p.5-17, 6-26): the
            // instruction nullified, the exception taken before it with the ILC 0 and the IAR at
            // it; no step is retired
            let t = self.task();
            if self.tracing() {
                let w = self.where_(pc);
                self.emit(&format!("TASK INTERVAL TIMER EXCEPTION at {w} ({pc:012X})"));
            }
            self.cpu.ilc = 0;
            // no CRE to take it with: the task waits on the ACQ, the exception still in its TDE
            if self.exception_svl(None, TASK_INTERVAL_TIMER, "task interval timer")? {
                self.set_task_timer_owed(t, false)?;
            }
            return self.tick();
        }
        // the instruction's bytes: an instruction that crosses a 512-byte page of a pageable
        // segment continues in ANOTHER frame (the page's own), translated -- and faulted -- as an
        // operand would be (needed: a 6-byte ALC whose second half lies in a frame
        // holding another page; reading on in real storage takes the wrong bytes)
        // the fetch is not a data access for the address compare facility
        let matched = self.cpu.compare_matched;
        let fetched = self.xlate(VirtualAddress::new(pc), 2).and_then(|r| {
            let n = crate::decode::ilen(self.cpu.mem.bytes[r.index()]) as u64;
            if !self.is_vr(VirtualAddress::new(pc)) && (pc & 0x1FF) + n > 0x200 {
                if self.tracing() {
                    let w = self.where_(pc);
                    self.emit(&format!("FETCH across a page at {w} ({pc:012X}, {n} bytes)"));
                }
                let mut raw = [0u8; 6];
                self.rd_into(VirtualAddress::new(pc), &mut raw[..n as usize])?;
                Ok((r, Some(raw)))
            } else {
                Ok((r, None))
            }
        });
        self.cpu.compare_matched = matched;
        let (r, crossing) = match fetched {
            Ok(x) => x,
            Err(Fault::Prog(x)) => {
                // an INSTRUCTION FETCH from a page not in main storage (VLIC code in a pageable
                // segment).  As an operand fault (SC21 p.6-9): nullified, B(1) = the faulting
                // address, the exception SVL; the pager brings the page in and the instruction is
                // fetched again.  No step is retired.
                self.trace_fault(x.code);
                if self.tracing() {
                    self.emit(&format!("PROGRAM EXCEPTION {x} (instruction fetch) at {pc:012X}"));
                }
                self.cpu.ilc = 0;
                let flow = self.observer.exception(&view!(self), &observe::Exception { code: x.code, why: &x.why, at: VirtualAddress::new(pc), va: x.va, fetch: true, nullify: x.nullify });
                if self.observed(flow, true)? == observe::Resume::Retry {
                    return self.tick();
                }
                if !self.exception_svl(x.va.map(u64::from), x.code as u16, "instruction-fetch")? {
                    return self.tick();
                }
                if x.code == 0x12 {
                    self.set_r(Reg::new(0xC), self.cpu.fault_span as u64);
                }
                return self.tick();
            }
            Err(e) => return Err(e),
        };
        let op = self.cpu.mem.bytes[r.index()];
        let n = crate::decode::ilen(op);
        if self.cpu.compare.is_some() && self.compare_fetch(r, n) {
            // an instruction-fetch address compare (SC21 p.9-41): the instruction nullified,
            // the exception taken before it executes; no step is retired
            if self.tracing() {
                self.emit(&format!("ADDRESS COMPARE (instruction fetch) at {pc:012X}"));
            }
            self.cpu.ilc = 0;
            self.exception_svl(None, compare::ADDRESS_COMPARE, "address compare")?;
            return self.tick();
        }
        let raw = match crossing {
            Some(raw) => raw,
            None => {
                let mut raw = [0u8; 6];
                raw[..n].copy_from_slice(&self.cpu.mem.bytes[r.index()..r.index() + n]);
                raw
            }
        };
        self.cpu.steps += 1;
        let old_iar = self.cpu.iar;
        self.cpu.iar = self.cpu.iar.wrapping_add(n as u16);
        self.cpu.ilc = n as u8;
        let cur = self.cpu.cur;
        let task = cur;
        self.ring.record(ring::RingEntry::new(Step(self.cpu.steps), VirtualAddress::new(pc), task, raw));
        let insn = observe::Instruction { step: Step(self.cpu.steps), at: VirtualAddress::new(pc), bytes: &raw[..n], task };
        self.observer.executing(&view!(self), &insn);
        let decoded = crate::decode::Instruction::of(crate::decode::Insn { addr: pc, raw, len: n as u8 });
        let res = self.execute_insn(&decoded);
        let flow = self.observer.retired(&view!(self), &insn);
        self.observed(flow, false)?;
        // a data address compare the instruction met is taken once it ends (SC21 p.9-41): with
        // its own exception, or alone when it completed; a wait leaves it to the next one
        let compared = match res {
            Ok(()) | Err(Fault::Prog(_)) if self.cpu.compare.is_some() => self.compare_taken()?,
            _ => 0,
        } | match res {
            Ok(()) | Err(Fault::Prog(_)) => std::mem::take(&mut self.pending_concurrent),
            _ => 0,
        };
        match res {
            Ok(()) if compared != 0 => {
                // completed: the IAR past the instruction, the ILC 0 (SC21 p.6-23)
                if self.tracing() {
                    let w = self.where_(pc);
                    self.emit(&format!("ADDRESS COMPARE (data) after {w} {}", hex(&raw[..n])));
                }
                self.cpu.ilc = 0;
                self.exception_svl(None, compared, "address compare")?;
                self.tick()
            }
            Ok(()) => self.tick(),
            Err(Fault::Nullify) => {
                self.cpu.iar = old_iar;
                let c = cur.expect("nullified in a task").address();
                self.save_state(c)?;
                self.cpu.cur = cur;
                self.dispatch("receive wait")?;
                self.tick()
            }
            Err(Fault::Suspend) => {
                // completed (the IAR past the instruction); the task waits for the bus
                let c = cur.expect("suspended in a task").address();
                self.save_state(c)?;
                self.cpu.cur = cur;
                self.dispatch("bus wait")?;
                self.tick()
            }
            Err(Fault::Prog(x)) => {
                if x.nullify {
                    self.cpu.iar = old_iar;
                }
                // SC21 p.6-23: for an address translation exception the IAR stored in the
                // CRE points at the instruction and ZERO is stored into its ILC field.  VLIC
                // relies on it: when a missing segment's fault becomes exception 80 (invalid
                // segment, suppressed), its handler finds ILC 0, sizes the instruction from its
                // opcode and steps the saved IAR past it (with the length left in the ILC a
                // probe of a missing segment would be retried for ever)
                if x.code == 0x12 {
                    self.cpu.ilc = 0;
                }
                if self.trace_fault(x.code) {
                    let w = self.where_(pc);
                    self.emit(&format!("PROGRAM EXCEPTION {x} at {w} {}", hex(&raw[..n])));
                }
                let flow = self.observer.exception(&view!(self), &observe::Exception { code: x.code, why: &x.why, at: VirtualAddress::new(pc), va: x.va, fetch: false, nullify: x.nullify });
                if self.observed(flow, true)? == observe::Resume::Retry {
                    self.cpu.iar = old_iar;
                    self.cpu.ilc = 0;
                    return self.tick();
                }
                // SC21 p.6-9: an address translation exception loads B(1) with the address.  It
                // also loads R(12) = R(C) (not documented): the number of pages past the faulting
                // one that the access covers, 0 when it ends in that page.  VLIC relies on it: an
                // index fault outside the node's used part (a node growing into a tail page that
                // was paged out) prefetches fault .. fault + R(C)*512 with PPR; left at the
                // faulter's value the range would run past the index segment.
                // (loaded after the status is saved in the CRE, as B(1) is: SVX restores the
                // faulter's own R(C))
                if !self.exception_svl(x.va.map(u64::from), compared | x.code as u16, "program")? {
                    return self.tick();
                }
                if x.code == 0x12 {
                    self.set_r(Reg::new(0xC), self.cpu.fault_span as u64);
                }
                self.tick()
            }
            Err(Fault::NotImpl(what)) => {
                self.cpu.iar = old_iar;
                let task = self.tname();
                let insn = crate::decode::Insn {
                    addr: pc,
                    raw,
                    len: n as u8,
                };
                Err(Fault::Halt(Halt::Unknown { insn, what, task }))
            }
            Err(h @ Fault::Halt(_)) => Err(h),
        }
    }

    /// A stop report: task, IAR, registers, the last instructions.
    pub fn report(&mut self) -> String {
        let mut s = String::new();
        let t = self.tname();
        let w = self.where_(self.pc());
        s.push_str(&format!(
            "task {t} IAR {w} ({:012X}) cc{} dispatch {}\n",
            self.pc(),
            self.cpu.cc.bits(),
            if self.cpu.disp_enabled { "on" } else { "OFF" }
        ));
        // where the IAR's page lives: its frame and that frame's PD entry (a code page whose
        // bytes changed under a task is told apart from one translated elsewhere)
        let pc = self.pc() & M48;
        if !self.is_vr(VirtualAddress::new(pc)) && self.cpu.arch == Arch::As400 {
            match self.cpu.vat_lookup(VirtualAddress::new(pc)) {
                Ok((h, Some(e))) => {
                    let b = &self.cpu.mem.bytes[e.address().index()..e.address().index() + 0x20];
                    s.push_str(&format!(
                        "  IAR page {:012X}: hash {h:#x}, frame {} (real {:06X}), PD entry {:06X}: {}\n",
                        pc & !0x1FF,
                        e.frame(),
                        e.frame().base() + VirtualAddress::new(pc).page_offset(),
                        e.address(),
                        hex(b)
                    ));
                }
                Ok((h, None)) => s.push_str(&format!("  IAR page {:012X}: hash {h:#x}, NOT in the PD\n", pc & !0x1FF)),
                Err(_) => s.push_str("  IAR page: the hash chain cannot be walked\n"),
            }
        }
        for i in (0..16).step_by(4) {
            let row: Vec<String> = (i..i + 4)
                .map(|j| format!("B{j:X}={:012X}", self.cpu.b[j]))
                .collect();
            s.push_str(&format!("  {}\n", row.join("  ")));
        }
        for e in self.ring.iter() {
            let (st, pc, raw) = (e.step, e.at.bits(), e.bytes());
            let t = e.task.map_or(0, |t| t.0.bits());
            let n = raw.len();
            let text = crate::decode::decode(raw, pc & 0xFFFF)
                .map(|i| crate::disasm::text(&i, crate::disasm::Style::Architected))
                .unwrap_or_else(|| "?".into());
            s.push_str(&format!(
                "  {st:9} {:06X} {:06X} {:<12} {text}\n",
                t & 0xFF_FFFF,
                pc & M32,
                hex(&raw[..n])
            ));
        }
        s
    }
}

pub(crate) fn halt_of(f: Fault) -> Halt {
    match f {
        Fault::Halt(h) => h,
        Fault::Prog(a) => Halt::Check(format!("program exception outside an instruction: {a}")),
        Fault::Nullify => Halt::Check("receive wait outside an instruction".into()),
        Fault::Suspend => Halt::Check("bus wait outside an instruction".into()),
        Fault::NotImpl(s) => Halt::Check(format!("not implemented outside an instruction: {s}")),
    }
}

impl<B: Bus, O: Observer> BusIo for SysImpi<B, O> {
    fn steps(&self) -> Step {
        Step(self.cpu.steps)
    }
    fn time(&self) -> u64 {
        self.cpu.clock.time
    }
    fn translate(&mut self, va: VirtualAddress) -> Result<RealAddress, Access> {
        self.xlate(va, 1).map_err(access_of)
    }
    fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, Access> {
        self.rd(va, n).map_err(access_of)
    }
    fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), Access> {
        self.wr(va, data).map_err(access_of)
    }
    fn real(&self) -> &[u8] {
        &self.cpu.mem.bytes[..self.cpu.ms as usize]
    }
    fn disk_io(&mut self, io: &DiskIo<'_>) {
        self.observer.disk(&view!(self), io);
    }
    fn dma(&mut self, at: RealAddress, data: &[u8]) {
        // The IOP stores at a real address and no address is translated, so no frame's
        // reference bit is set: reference recording is done by the processor as part of
        // virtual address translation (SC21-9037-03 p.8-10); the I/O case of p.8-7 is an I/O
        // that uses a virtual address.  A page read in is referenced once the processor uses
        // it; one read in and never used can go at EPDE's first look (SC21 p.10-200).  Were a
        // page-in to set the bit, a pool filled by page-ins since the frame scan's last pass
        // would be referenced throughout, and one pass of the scan would free no frame.
        self.store(at, data, StoreBy::Dma);
        if at.page_offset() == 0 && data.len() == PAGE_BYTES as usize {
            // a whole frame filled by the IOP (a page-in): its contents are clean
            self.cpu.chg.remove(at.frame());
            self.cpu.lbchg.remove(at.frame());
        }
    }
    fn complete(&mut self, what: Inbound) -> Result<(), Access> {
        match what {
            Inbound::RequestEnd { va, id, blob, status } | Inbound::SynchronousEnd { va, id, blob, status } => self.post_reqend(va, id, blob, status, false).map_err(access_of),
            Inbound::Message { .. } | Inbound::Request { .. } => Err(Access { code: 0, why: "a bus message cannot complete an operation in place".into(), nullify: false, va: None }),
        }
    }
    fn suspend(&mut self, block: VirtualAddress) -> Result<Suspended, Access> {
        self.bus_wait(block).map_err(access_of)
    }
    fn post(&mut self, due: Step, what: Inbound) {
        SysImpi::post(self, Posted { due, what });
    }
    fn look_at(&mut self, at: Step) {
        // the earliest look asked stands until it is taken (`tick`): a later ask never
        // postpones it, and the time a wait set for it stays
        self.cpu.bus_look = self.cpu.bus_look.min(at.get());
    }
    fn step_at(&self, time: u64) -> Step {
        use solstice_processor::ProcessorClock;
        let step = self.cpu.clock.step_reaching(time as i128).max(0) as u64;
        Step(step.max(self.cpu.steps + 1))
    }
    fn end_lap(&mut self) {
        self.host.stop = true;
    }
    fn tracing(&self) -> bool {
        self.trace.is_some()
    }
    fn event(&mut self, text: &str) {
        self.emit(text);
    }
}

fn access_of(f: Fault) -> Access {
    match f {
        Fault::Prog(a) => a,
        other => Access {
            code: 0,
            why: format!("{other:?}"),
            nullify: false,
            va: None,
        },
    }
}

#[cfg(test)]
mod insn_clock_tests {
    use super::*;
    use solstice_processor::ProcessorClock;

    /// N instructions advance exactly floor(N * TOD_HZ / rate) TOD units at every rate, each
    /// one floor or ceiling of TOD_HZ / rate, and the default is the 1 µs (4096 units) step.
    #[test]
    fn the_instruction_clock_advances_exactly_at_any_rate() {
        assert_eq!(InsnClock::default().rate(), 1_000_000);
        let mut d = InsnClock::default();
        assert!((0..10_000).all(|_| d.advance() == INSN_US * TOD_US));
        for rate in [1u64, 3, 999_999, 1_000_000, 16_384_000, 17_000_000, 17_123_457, 51_200_000, TOD_HZ, 3 * TOD_HZ + 1] {
            let mut c = InsnClock::at_rate(rate);
            let (lo, hi) = (TOD_HZ / rate, (TOD_HZ + rate - 1) / rate);
            let mut sum: u128 = 0;
            for n in 1..=200_000u128 {
                assert_eq!(c.units_in(1), (TOD_HZ as u128 + c.carry() as u128) / rate as u128);
                let u = c.advance();
                assert!(u == lo || u == hi, "rate {rate}: {u} not {lo} or {hi}");
                sum += u as u128;
                if n % 1_000 == 0 || n < 10 {
                    assert_eq!(sum, n * TOD_HZ as u128 / rate as u128, "rate {rate}, {n} instructions");
                    assert_eq!(c.carry() as u128, n * TOD_HZ as u128 % rate as u128);
                }
            }
        }
        // a whole guest second at 17 M/s is exactly one second of TOD
        let mut c = InsnClock::at_rate(17_000_000);
        let s: u64 = (0..17_000_000).map(|_| c.advance()).sum();
        assert_eq!((s, c.carry()), (TOD_HZ, 0));
    }

    /// The trait's projections agree with what the instructions will add, and at the default
    /// rate they are the 4096-a-step ones.
    #[test]
    fn the_tod_clock_projects_at_the_declared_rate() {
        let mut k = TodClock { time: 1 << 40, synced: 1000, ..Default::default() };
        assert_eq!(k.time(1003) - k.time(1000), 3 * 4096);
        assert_eq!(k.step_reaching(k.time as i128 + 4097), 1002);
        assert_eq!(k.time_in(5), 5 * 4096);
        assert_eq!(k.added(), (1u64 << 40) - 1000 * 4096);
        k.insn = InsnClock::at_rate(17_000_000);
        for _ in 0..7 {
            k.insn.advance();
        }
        let mut ahead = k.insn;
        for n in [1u64, 2, 17, 1000, 123_457] {
            let t = k.time(k.synced + n);
            let mut sim = ahead;
            let want = k.time + (0..n).map(|_| sim.advance()).sum::<u64>();
            assert_eq!(t, want, "{n} steps ahead");
            // the step reaching that time is the n-th (or an earlier one landing there too)
            let s = k.step_reaching(t as i128) as u64;
            assert!(s <= k.synced + n && k.time(s) >= t && (s == k.synced || k.time(s - 1) < t), "{n}: step {s}");
        }
        ahead.advance();
        assert_eq!(k.time_in(17_000_000), TOD_HZ as i128);
    }
}
