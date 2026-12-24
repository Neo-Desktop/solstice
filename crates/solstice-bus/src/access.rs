//! The bus's stores that change nothing, named, and what becomes of every other store the bus
//! does not act on.
//!
//! A direct-store write into the bus's window has three fates: it is acted on (the modelled
//! registers, `Iop::register_write` and the two doorbells), it is one of the registers in
//! [`NO_EFFECT`] (accepted and counted, its reason beside it), or it is UNHANDLED.  Under
//! [`UnhandledAccess::Stop`] (the hardware environment, whose bus is modelled register by
//! register) an unhandled store stops the run by name; under [`UnhandledAccess::Count`] (the
//! simulator environment) it is taken and counted.

use std::collections::BTreeMap;

/// What the bus does with a store it neither acts on nor names in [`NO_EFFECT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnhandledAccess {
    /// Taken without effect and counted (the simulator environment).
    #[default]
    Count,
    /// The run stops, naming the access (the hardware environment).
    Stop,
}

/// A register of the window the bus accepts stores at without acting on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoEffect {
    /// The address's `high` field (`a`), as [`crate::wire::VioAddress`] decodes it.
    pub high: u8,
    /// The register offset in the window.
    pub register: u32,
    pub name: &'static str,
    /// Why nothing needs doing, in one line.
    pub reason: &'static str,
}


/// The stores the bus takes and does nothing with.  Every row is a store the system's bus
/// set-up, its service-processor IPL or its slot walk makes, and none of them reads the register
/// back; the value is kept in the direct-store ledger.
pub const NO_EFFECT: &[NoEffect] = &[
    NoEffect { high: 0, register: 0x0001_0200, name: "XIVR (first)", reason: "interrupt routing to a processor ({0,0,cpu,5,..}); one processor, the bus raises at its own source" },
    NoEffect { high: 0, register: 0x0001_0220, name: "XIVR (second)", reason: "as the first XIVR" },
    NoEffect { high: 0, register: 0x0001_0400, name: "EOI", reason: "end of interrupt: the machine's interrupt controller takes the EOI; the bus re-raises from its ring, not from this store" },
    NoEffect { high: 0, register: 0x0001_0420, name: "EOI (second)", reason: "as EOI" },
    NoEffect { high: 0, register: 0x0001_0458, name: "EOI write", reason: "as EOI (wire::reg::EOI_WRITE)" },
    NoEffect { high: 0, register: 0x0003_0008, name: "bus init A", reason: "written once before the bus is created; nothing reads it back" },
    NoEffect { high: 0, register: 0x0003_0010, name: "bus init B", reason: "written once; nothing reads it back" },
    NoEffect { high: 0, register: 0x0011_0008, name: "Lbcr AND", reason: "local bus control, AND port; no read-back, the bus has no local-bus state to change" },
    NoEffect { high: 0, register: 0x0012_0008, name: "Lbcr OR", reason: "local bus control, OR port; as Lbcr AND" },
    NoEffect { high: 0, register: 0x0011_1500, name: "Lber AND", reason: "local bus error register, AND port (clears error bits): the bus never sets one" },
    NoEffect { high: 0, register: 0x0031_0008, name: "Rbcr AND", reason: "remote bus control, AND port; no read-back" },
    NoEffect { high: 0, register: 0x0032_0008, name: "Rbcr OR", reason: "remote bus control, OR port; no read-back" },
    NoEffect { high: 0, register: 0x0031_1500, name: "Rber AND", reason: "remote bus error register, AND port (clears error bits): the bus never sets one" },
    NoEffect { high: 0, register: 0x0031_0b00, name: "Sbsr AND", reason: "bus status, AND port: the processor's direct-store service keeps the Sbsr the read (0x300b00) answers, and applies the AND there; the bus keeps no copy" },
    NoEffect { high: 0, register: 0x0032_0b00, name: "Sbsr OR", reason: "bus status, OR port; as Sbsr AND" },
    NoEffect { high: 0, register: 0x0031_1708, name: "Sft AND", reason: "stuck-fault test register, AND port, stored by the bus time-out's recovery: the bus models no stuck fault, and the register's read (0x301708) answers 0" },
    NoEffect { high: 0, register: 0x0032_1708, name: "Sft OR", reason: "stuck-fault test register, OR port; as Sft AND" },
    NoEffect { high: 0, register: 0x0032_1710, name: "OR-store 321710", reason: "an OR store of the bus's set-up (value 0xffff000000000000); its error-interrupt slot is 0, nothing reads it" },
];

/// The bus controller's TCE table address register: where the system's translation-control
/// table is and how large, which the bus translates every I/O address through.
///
/// DECLARED from the stores of every release the machine runs: each writes the register once,
/// during the bus set-up and before its first IPCF open, with the table's real address in the
/// page-aligned bits and a size code `c` in the low bits, the table being `0x10 << c` pages
/// (512 eight-byte entries each).  V4R1 0x00c40002 (0xc40000, 0x40 pages), V4R3 0x02800002,
/// V4R4 0x03000003, V4R5 0x02800003 (128 MB) and 0x02800005 (512 MB), V5R1 0x02800003 and, under
/// the simulator environment, 0x03000003: each the table and size its own structures name.  The
/// codes run 0..7, the sizes V4R1's own table sizing picks from (0x10..0x800 pages).
pub struct TceAddress;

impl TceAddress {
    /// The register.
    pub const REGISTER: u32 = 0x0001_0098;
    /// The largest size code: 0x800 pages.
    pub const MAX_CODE: u64 = 7;

    /// The window the value names -- the table's real address, from entry 0, its size in pages
    /// -- or `None` for a value that names no table (a code past [`TceAddress::MAX_CODE`],
    /// other low bits set, or a null address).
    pub fn decode(value: u64) -> Option<crate::iommu::Window> {
        let (table, code) = (value & !0xfff, value & 0xfff);
        (table != 0 && code <= Self::MAX_CODE).then(|| crate::iommu::Window { table, start: 0, size: 0x10u32 << code })
    }
}

/// The system interval timer of the bus controller (the GSCU), which the hardware
/// environment's code uses for its high-accuracy timers: its register (`0x101608`) takes a set,
/// `(when - now) | 0x2` -- the interval in time-of-day units (2^-12 us), 0x2 armed (a 1 s timer
/// is `0xf4238002` = 999,992 us; `0x2` alone is due now).  The expiry is an external interrupt
/// of source 9 under the bus's unit id; the code takes a source-9 interrupt with no interrupt
/// stack behind it as the timer's, does the timer's work and ends it with a store to the
/// timer's EOI (`0x010448` = the EOI block `0x010400` + 9 x 8).  The deadline is the interval
/// after the set's step, at the declared rate.  Never silent: an expiry raised and not ended by its
/// EOI within [`Sit::UNTAKEN_SECONDS`] of guest time stops the run ("SIT EXPIRY NOT TAKEN"); a
/// LOAD of the register is not answered and stops the run as every unanswered direct-store
/// load does.
#[derive(Debug, Clone, Default)]
pub struct Sit {
    /// Every set: (step, value).
    pub sets: Vec<(u64, u64)>,
    /// The armed timer's deadline, in steps.
    pub deadline: Option<u64>,
    /// Expiries raised, and the step of the last one not yet ended by its EOI.
    pub expiries: u64,
    pub untaken_since: Option<u64>,
    /// EOIs taken.
    pub eois: u64,
    /// The owed expiry was reported (the run stopped).
    pub reported: bool,
}

impl Sit {
    /// The timer's register.
    pub const REGISTER: u32 = 0x0010_1608;
    /// Its EOI register: the EOI block plus source 9.
    pub const EOI: u32 = 0x0001_0400 + 8 * Self::SOURCE;
    /// The interrupt source nibble under the bus's BUID.
    pub const SOURCE: u32 = 9;
    /// The armed flag in a set's value.
    pub const ARMED: u64 = 0x2;
    /// Steps per guest second: the clock's default rate, 51.2 M, which the hardware
    /// environment's pacing holds the processor to.
    pub const STEPS_PER_SECOND: u64 = 51_200_000;
    /// Guest seconds an expiry may stand without its EOI before the run stops.
    pub const UNTAKEN_SECONDS: u64 = 60;

    /// The interval a set's value names, in microseconds.
    pub fn interval_us(value: u64) -> u64 {
        (value & !3) >> 12
    }

    /// The step a set made at `step` with `value` expires at.
    pub fn deadline_of(step: u64, value: u64) -> u64 {
        step + Self::interval_us(value) * Self::STEPS_PER_SECOND / 1_000_000
    }
}

/// The bus time-out a direct select to an empty card position ends in.  No card answers the
/// select, so the bus suppresses the request (the completion's status `0x80`,
/// [`crate::ring::DirectSelectStatus::Absent`]) and raises a bus exception: an interrupt on
/// source `0xb` that posts no stack record, with the time-out bit set in the bus status
/// register (Sbsr).  The system's recovery reads the Sbsr, clears it through its AND port,
/// polls the bus status word until it reads valid, reads the stuck-fault test register, and
/// completes the suppressed request with an error, which its card walk takes as "no card":
/// a unit reset, then the next position.  V3R6's walk needs it: it reads a completion with
/// neither `0x80` nor `0x40` as a card that answered.  Later releases read the status
/// themselves (`0x03` alone is a card) and recover from the exception the same way.
#[derive(Debug, Clone, Default)]
pub struct BusTimeout {
    /// A time-out is owed: raised at the bus's next tick.
    pub due: bool,
    /// Time-outs raised.
    pub raised: u64,
}

impl BusTimeout {
    /// The interrupt source nibble under the bus's BUID.  Its EOI register is the EOI block
    /// plus `8 * 0xb`, [`crate::wire::reg::EOI_WRITE`].
    pub const SOURCE: u32 = 0xb;
    /// The time-out bit of the Sbsr.
    pub const SBSR_TIME_OUT: u64 = 0x0800_0000;
}

/// The processor-capacity signal window -- E=DS `0x8018...` (top 12 bits `0x801` = E=DS, I/O
/// address `0x8_0000_0000_0000 + n`), a region of its own, not the SPD bus.  The system signals
/// its processors by storing one byte into it and reads nothing back.  It addresses the window in
/// three forms, each in a 64 KiB span of its own, and which ones a run uses follows the processor
/// feature, not the model:
///
/// * the first span, at a byte index the processor feature's record keeps, shifted by 8: one
///   byte at `0x8018000000000000 + (index << 8)`, every feature;
/// * the second span, the same form at `0x8018000000010000`, for the features whose record
///   signals the processors directly;
/// * the third span, for the features whose record signals them through the firmware: the
///   address names the processor signalled, its low 16 bits the complement of a tag the system
///   gives each processor when it starts it (a time base sample with its low 8 bits clear).  The
///   tag differs from IPL to IPL and its low byte reads `ff`, so the stores fall anywhere in
///   `0x8018000000020000..0x8018000000030000`, and the 16-bit tag never leaves the span, however
///   many processors there are.
///
/// What the hardware does with the byte is not modelled: the machine has one processor, so no
/// other processor waits for it.  The store is accepted without effect, named and counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapacitySignalWindow;

impl CapacitySignalWindow {
    /// The window's spans, each `SPAN` bytes: the indexed signal's, the direct signal's and the
    /// tagged signal's.  Together they cover `0x8018000000000000..0x8018000000030000` without a
    /// gap.
    pub const BASES: [u64; 3] = [
        0x8018_0000_0000_0000,
        0x8018_0000_0001_0000,
        0x8018_0000_0002_0000,
    ];
    /// Each span: an index of at most `0xff` shifted by 8, or a 16-bit tag, stays within it.
    pub const SPAN: u64 = 0x1_0000;
    pub const NAME: &'static str = "processor-capacity signal";
    pub const GLOSS: &'static str = "accepted without effect";

    /// The base and offset of a store at `ea`, when it is in the window.
    pub fn of(ea: u64) -> Option<(u64, u64)> {
        Self::BASES.iter().find(|b| (**b..**b + Self::SPAN).contains(&ea)).map(|b| (*b, ea - b))
    }
}

/// The row naming `(high, register)`, if any.
pub fn no_effect(high: u8, register: u32) -> Option<&'static NoEffect> {
    NO_EFFECT.iter().find(|r| r.high == high && r.register == register)
}

/// Where an unhandled store went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unhandled {
    /// The effective address is in the direct-store segment but not the bus's I/O band.
    NotInBand,
    /// The address decodes, but names no unit of this bus (its `high` field or bus number).
    NoUnit,
    /// A unit's window, at a register the unit does not act on and [`NO_EFFECT`] does not name.
    Register,
}

impl Unhandled {
    pub fn describe(self) -> &'static str {
        match self {
            Unhandled::NotInBand => "not in the bus's I/O band (0x8010...)",
            Unhandled::NoUnit => "no unit of the bus at this address (high field or bus number)",
            Unhandled::Register => "a register the unit does not act on and the no-effect table does not name",
        }
    }
}

/// The instruction that made the store, as the machine hands it over before the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Origin {
    /// The real address of the storing instruction.
    pub pc: u64,
    /// The store's width in bytes.
    pub size: u8,
}

/// The ledger: every no-effect store and every unhandled one, by address.
#[derive(Debug, Clone, Default)]
pub struct AccessLedger {
    pub policy: UnhandledAccess,
    /// The store being made now (set by the machine before each store).
    pub origin: Origin,
    /// No-effect stores by `(high, register)`: count.
    pub no_effect: BTreeMap<(u8, u32), u64>,
    /// Stores into the processor-capacity signal window, by effective address: count.
    pub capacity_signal: BTreeMap<u64, u64>,
    /// The GSCU's system interval timer.
    pub sit: Sit,
    /// The bus time-out after a direct select to an empty card position.
    pub time_out: BusTimeout,
    /// Unhandled stores by effective address: why, count, the last value, the first origin.
    pub unhandled: BTreeMap<u64, (Unhandled, u64, u64, Origin)>,
    /// DMAs to the service processor: count and bytes.  Each is taken by the service processor
    /// as the simulator environment's interface takes it: kept for the CE message that follows
    /// (a VPD write's record), else not interpreted.
    pub sp_dmas_to: (u64, u64),
    /// DMAs from the service processor: count and bytes (the SP communication area's read).
    pub sp_dmas_from: (u64, u64),
}

/// How the end-of-run report names the DMAs to the service processor.
pub const SP_DMA_TO_GLOSS: &str = "taken by the service processor (kept for the CE message that follows)";
/// How the end-of-run report names the DMAs from the service processor.
pub const SP_DMA_FROM_GLOSS: &str = "supplied by the service processor (zeros where it keeps nothing, named per request)";

impl AccessLedger {
    /// Count a no-effect store.
    pub fn took(&mut self, row: &NoEffect) {
        *self.no_effect.entry((row.high, row.register)).or_insert(0) += 1;
    }

    /// Ledger an unhandled store; the halt text when the policy stops the run.
    pub fn unhandled(&mut self, why: Unhandled, ea: u64, value: u64, step: u64) -> Option<String> {
        let origin = self.origin;
        let e = self.unhandled.entry(ea).or_insert((why, 0, value, origin));
        e.1 += 1;
        e.2 = value;
        (self.policy == UnhandledAccess::Stop).then(|| {
            let a = crate::wire::VioAddress::decode(ea);
            let decoded = match a {
                Some(a) => format!("high {} bus {} register {:#08x}", a.high, a.bus, a.register),
                None => "not a bus I/O address".to_string(),
            };
            format!(
                "UNHANDLED BUS ACCESS: store ea {ea:#018x} size {} value {value:#018x} ({decoded}): {} -- at step {step}, by the instruction at real pc {:#x}",
                origin.size,
                why.describe(),
                origin.pc
            )
        })
    }

    /// The end-of-run lines.
    pub fn report_lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "   stores without effect: {} kind(s), {} store(s); unhandled stores: {} address(es), {} store(s) ({})",
            self.no_effect.len(),
            self.no_effect.values().sum::<u64>(),
            self.unhandled.len(),
            self.unhandled.values().map(|v| v.1).sum::<u64>(),
            match self.policy {
                UnhandledAccess::Count => "counted",
                UnhandledAccess::Stop => "each stops the run",
            }
        )];
        if self.sp_dmas_to.0 != 0 {
            out.push(format!("      DMA to the service processor x{} ({:#x} bytes): {SP_DMA_TO_GLOSS}", self.sp_dmas_to.0, self.sp_dmas_to.1));
        }
        if self.sp_dmas_from.0 != 0 {
            out.push(format!("      DMA from the service processor x{} ({:#x} bytes): {SP_DMA_FROM_GLOSS}", self.sp_dmas_from.0, self.sp_dmas_from.1));
        }
        if self.time_out.raised > 0 {
            out.push(format!(
                "      bus time-out after a direct select to an empty card position: {} raised (source {:#x})",
                self.time_out.raised,
                BusTimeout::SOURCE
            ));
        }
        if !self.sit.sets.is_empty() {
            out.push(format!(
                "      GSCU system interval timer: {} set(s), {} expiry interrupt(s) raised (source {}), {} EOI(s); first sets {:?}",
                self.sit.sets.len(),
                self.sit.expiries,
                Sit::SOURCE,
                self.sit.eois,
                self.sit.sets.iter().take(4).map(|(s, v)| format!("step {s} {v:#x} = {} us", Sit::interval_us(*v))).collect::<Vec<_>>()
            ));
        }
        for (ea, n) in &self.capacity_signal {
            out.push(format!("      {} x{n} at ea {ea:#018x}: {}", CapacitySignalWindow::NAME, CapacitySignalWindow::GLOSS));
        }
        for ((high, reg), n) in &self.no_effect {
            let name = no_effect(*high, *reg).map_or("?", |r| r.name);
            out.push(format!("      no effect x{n:<6} {name:<14} high {high} register {reg:#08x}"));
        }
        for (ea, (why, n, last, o)) in &self.unhandled {
            out.push(format!(
                "      UNHANDLED x{n:<5} ea {ea:#018x} last value {last:#x} first by real pc {:#x} size {}: {}",
                o.pc,
                o.size,
                why.describe()
            ));
        }
        out
    }
}
