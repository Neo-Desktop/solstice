//! **solstice-machine-impi** -- the CISC AS/400 machine (a 9402 F02 running V3R2): what is
//! particular to it, beside the IMPI system processor (`solstice_cpu_impi::system::SysImpi`).
//!
//! * [`ImpiModel`] -- `solstice_processor::MachineModel` for the IMPI processor: its halts handed
//!   back to the system, its wait state served by the machine's idle service, its external line
//!   (`model`).
//! * [`CiscBus`] -- the bus bridge: `solstice_cpu_impi::system::Bus` onto the machine's own units,
//!   the service processor as bus unit 0 ([`SpUnit`], over `solstice-sp`) and the MFIOP as bus
//!   unit 1 ([`Mfiop`], over `solstice-iop`'s controllers, `solstice-devices`' tape unit and
//!   disk) (`bridge`, `sp`, `mfiop`).
//! * [`handover`] -- the SP/HLIC hand-over: the IML loads and what the service processor and
//!   the horizontal microcode leave in main store and SP storage before VLIC's first
//!   instruction ([`Contract`], [`Bundle`]).
//! * [`Census`] -- the wait census: an observer of the processor's waits, wakes, dispatches,
//!   sends and exceptions, what a hang is read from (`census`).
//! * [`IdleNotes`], [`WALL_LEAD`] -- the machine's wall clock: the lead the time of day may take
//!   on the host's time, and the observer that describes a long wait under it (`idle`).
//! * [`snapshot`] -- the processor's state as the machine files it: the encoding, its mark and
//!   the offline reader.
//! * [`stop_dump`] -- the IMPI stop dump (`dump`).
//! * [`Modules`] -- the VLIC bundle's module map, the names code addresses print by (`modules`).
//! * [`s38`] -- the System/38 machine's channel ([`S38Channel`]): the SCA panel on OU 01 and the
//!   console on OU 02 behind the processor's S/38 OU tasks.
//! * [`Machine`] -- the machine a CISC system builds: `solstice_machine::Machine` over the IMPI
//!   processor with this bus and this model.

mod block;
pub mod card_clock;
pub mod census;
pub mod lan_card;
pub mod latency;
pub mod bridge;
pub mod debugger;
pub mod dump;
pub mod handover;
pub mod idle;
pub mod mfiop;
pub mod mfiop_2507;
pub mod model;
pub mod modules;
pub mod prestart;
pub mod s38;
pub mod s38_comm;
pub mod service_side;
pub mod s38_console;
pub mod s38_tape;
pub mod s38_3410;
pub mod s38_wsc;
pub mod s38_9332;
pub mod s38_3370;
pub mod s38_impl;
pub mod s38_state;
pub mod snapshot;
pub mod sp;
pub mod twinax_card;

pub use bridge::CiscBus;
pub use census::Census;
pub use debugger::Debugger;
pub use dump::stop_dump;
pub use handover::{Bundle, Contract, MainStoreCards, MainStoreError, ModelFeatureRecord, ModelFeatureTable, ModelTable, SystemVpd};
pub use idle::{IdleNotes, WALL_LEAD};
pub use mfiop::{Mfiop, MfiopDeclaration, MFIOP_PART};
pub use model::{ImpiModel, ImpiRecord};
pub use s38::S38Channel;
pub use service_side::ServiceSide;
pub use modules::{module_at, Modules};
pub use sp::{BusEvent, SpUnit, Takes};

/// What observes the processor's run: the wait census, the wall clock's notes, and `A`, the
/// observers a system adds beside the machine's own (none by default).
pub type Observers<A = ()> = (Census, (IdleNotes, A));

/// The observers of a run: the machine's own, then `added`.
pub fn observers<A>(added: A) -> Observers<A> {
    (Census::default(), (IdleNotes::default(), added))
}

/// The wait census among the observers.
pub fn census<A>(observers: &Observers<A>) -> &Census {
    &observers.0
}

/// The observers a system added, among the observers.
pub fn added<A>(observers: &mut Observers<A>) -> &mut A {
    &mut observers.1 .1
}

/// The IMPI system processor over the CISC bus (`A`: the observers a system adds).
pub type Processor<A = ()> = solstice_cpu_impi::system::SysImpi<CiscBus, Observers<A>>;
/// The CISC machine: the machine's laps, scheduler and idle service over the IMPI processor.
pub type Machine<A = ()> = solstice_machine::Machine<Processor<A>, ImpiModel>;

/// Every "not RISC" answer of the bridge: where VLIC wants another answer than the RISC units
/// give, and why (the SP's, then the MFIOP's).
pub fn not_risc() -> Vec<(&'static str, &'static str)> {
    sp::NOT_RISC.iter().copied().chain(mfiop::Translation::ALL.iter().map(|t| (t.what(), t.why()))).collect()
}
