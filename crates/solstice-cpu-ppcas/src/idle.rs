//! The hint-spin idle: the hardware idle loop recognised by what it does, never by where it is.
//!
//! Under the hardware environment the system's wait-state task does not ask the machine to idle
//! (the simulator environment's reserved-opcode word is skipped there): it spins, polling a few
//! words and comparing the time base against its deadlines, at the low-priority hint.  Over one
//! complete iteration of that loop -- a backward branch cycle -- the processor executes no `sc`,
//! no `attn`, no reserved-opcode word, no SPR or MSR write, no barrier, no reservation and no
//! I/O; its only varying input other than its registers is `mftb`; and the cycle contains the
//! hint `or 1,1,1`.  The loop may store a time stamp (below).
//!
//! **How it is recognised** -- by the instructions' properties alone, no image address:
//!
//! 1. The hint `or 1,1,1` executed at some address A starts a *recording* anchored there; an
//!    *iteration* is everything from A back to A.
//! 2. Every instruction of an iteration is classified ([`classify`]).  Anything with an effect
//!    the guest or the machine could observe -- a store other than the two kinds below, a barrier, a cache or translation
//!    operation, `sc`, `attn`, an escape, an SPR or MSR write, a reservation, a memory-mapped
//!    I/O load, an interrupt return, the exit hint `or 2,2,2` -- abandons the recording, and so
//!    does any instruction this classifier does not model (named in the ledger: the pattern
//!    is never widened silently).  So does an SPR read whose value varies on its own (the
//!    decrementer, the time of day, the interval timer): `mftb` is the one varying input.
//!    Two kinds of plain store (no update form) are allowed, because skipping iterations of
//!    them changes nothing observable: a CLEAN value to a clean address (the same value to the
//!    same place every iteration: idempotent), and a TIME STAMP -- a `Tb` value (below) to a
//!    clean address -- which after a service is moved on by the ticks the service added, before
//!    anything else runs ([`Cpu::watch_resume`]), as if the loop had gone on storing it.  A loop
//!    that read a stamp back would see a varying load and never agree.  (A wait-state loop may
//!    store its processor area's interrupt-coalescing deadline, the time base plus a period,
//!    on every polling iteration.)
//! 3. Every general register carries a *tag*: `Clean` (a function of memory and constants),
//!    `Tb` (the time base read this iteration plus a constant: `mftb` and adds/subtracts of
//!    clean values onto it), `TbOther` (any other function of the time base), `Stale` (a
//!    time-base value left by an earlier iteration).  A `Stale` register read, a `TbOther`
//!    value compared, recorded or branched on, a time-base value used as an address: abandon.
//!    The difference of two `Tb` values is `Clean` (an elapsed time within one iteration).
//! 4. Every compare of a `Tb` value against a `Clean` one (and a record form of a `Tb`
//!    result) is a *crossing*: the number of ticks after which its outcome first changes
//!    ([`next_change`], for the compare's width and signedness).  The iteration's crossing is
//!    the smallest.
//! 5. The recognition is CONFIRMED when two consecutive iterations agree: the same
//!    instruction count, the same path (every address), the same loads (address, width,
//!    value), the same tags, the same values in every `Clean` register, and the same CR, XER,
//!    CTR, LR and MSR.  The iteration is then a fixed point of everything but the time base,
//!    and every outcome it computes stays as it is until the time base advances by its
//!    crossing.  An agreeing iteration with no crossing (store-free and time-free: a halted
//!    processor) is counted and never served.
//! 6. At the anchor, before the hint executes again, the processor returns
//!    [`crate::Exit`]`::Idle` with the deadline `time base at the iteration's anchor +
//!    crossing`: the machine serves it as it serves the idle escape (jump or nap, the same
//!    clock policy) and the next iteration runs at the advanced time base.  That iteration is
//!    checked against the last one again before any further service; the loop's own exit (the
//!    deadline reached, or work appeared) shows as a store or the exit hint, and is counted as
//!    the recognition's end.
//!
//! **Re-arming polls.**  A loop may gate a poll on a period: it compares the time base with a
//! stamp it keeps plus a period, and when the period has passed it stores the time base into
//! the stamp and polls (a wait-state loop restamps its last-poll time every few microseconds).
//! That compare's crossing is the loop's own bookkeeping, not the end of the wait, and a
//! service that stops at it is a micro-nap.  So:
//!
//! 7. An iteration that disagrees with the one before it is *a poll's iteration* when every
//!    time stamp it stores that the one before it does not goes into a cell from which an
//!    earlier compare of it -- one the iteration before it executed too -- computed its clean
//!    operand (the provenance: up to two loaded cells, carried through `add` and moves), and
//!    at most one of those cells is not a poll already learned in this recording.  A loop may
//!    keep polls of different periods, and the slower one's iteration comes when the faster
//!    one's stamp is overdue too: it restamps both, and the learned poll's restamp is that
//!    poll's own re-arm.  Each cell it restamps is learned (again) from it: the compare that
//!    read the cell, and that compare's place in the loop.  Every other stamp and every clean
//!    store of it is one the iteration before makes too, with the same value (a poll that
//!    counts its polls in memory is never learned).  A recording keeps at most [`MAX_POLLS`]
//!    polls.  An iteration that stores two new stamps, a new one beyond the most kept, a stamp
//!    no earlier compare read, or a clean store the one before does not make forgets them all
//!    (`rearms_unlearned`, by reason).  A poll's bounds are its iteration's other compares'
//!    changes (absolute time bases), each kept with its compare's address and cells.
//! 8. The next agreement *verifies* each poll learned: the iteration after the poll has the
//!    instruction count and path of the iteration before it, and its end state agrees but for
//!    the clean registers computed from the cells the poll's iteration restamped.  Otherwise
//!    that poll is forgotten (`rearms_refused`).
//! 9. A confirmed iteration that executes a verified poll's compare *passes* that poll, and
//!    with it every verified poll whose compare is among a passed poll's bounds (a slow poll
//!    the fast one's iteration gates).  It is served to the nearest of its compares' changes
//!    and the passed polls' bounds, leaving out every passed poll's compare -- past every poll
//!    in between (`past_polls`; `past_polls_two` counts the services past two or more).  A
//!    passed poll's bound that changes no later than the iteration's own crossing means the
//!    poll's iteration would no longer be the one learned: that poll is not passed, its
//!    compare is a deadline like any other, and its iteration, when the service ends there,
//!    is learned again.  So a poll whose iteration goes on to compare a real deadline (a
//!    task's) is passed only up to that deadline: the compare is among its bounds.  The polls
//!    skipped would each have read the same memory (nothing else runs during a service: the
//!    machine caps it at the decrementer and the bus) and found the same; the stamps are left
//!    as they are, so the first iteration after the service is the passed polls' own, at the
//!    time the service ends.  A new recording starts with none.
//!
//! **Selects.**
//!
//! 10. A select (opcode 30's MDS-form `selii`, `selir`, `selri`, `selrr`, and their record
//!     forms) whose operands are all clean is clean, as it always was.  One with a `Tb`
//!     operand that chooses by the fixed-point compare condition -- XER `LT`, `GT` or `EQ`,
//!     the `sellt`, `selgt` and `seleq` forms -- takes the tag of the operand it chooses
//!     (`Tb`, or `Clean` with that register's cells) when the condition was set earlier in the
//!     same iteration by a compare of two clean values (it never changes) or of a `Tb` value
//!     with a clean one, or by a record form of a clean or `Tb` result: a crossing (item 4),
//!     which ends a service before the choice can change.  Set by anything else -- a compare
//!     of two `Tb` values, an iteration before -- or chosen by any other XER bit, the result
//!     is `TbOther`, as before.  A store of its result is so, iteration by iteration, a time
//!     stamp or a clean store.  (A wait-state loop may re-arm a poll with the nearer of a
//!     task's deadline and the time base plus a period.)  The ledger counts the selects that
//!     chose each way (`selects_tb`, `selects_clean`).
//!
//! Any return of the processor to the machine mid-recording (a callout, a trap, the budget)
//! and any asynchronous interrupt restarts the recognition: the machine may have changed what
//! the loop polls.
//!
//! [`IdleRecognition::Off`] (the simulator environment) costs one compare per instruction and
//! changes nothing.

use crate::cpu::Cpu;
use crate::regs::spr;
use crate::word::Word;

/// `or 1,1,1` (`mr r1,r1`): the low-priority hint at the head of the idle loop.
pub const HINT_LOW: u32 = 0x7C21_0B78;
/// `or 2,2,2` (`mr r2,r2`): the hint back to normal priority, before the dispatcher.
pub const HINT_NORMAL: u32 = 0x7C42_1378;
/// The longest iteration recorded, in instructions.
pub const MAX_ITERATION: u32 = 4096;
/// The most time stamps one iteration may store.
pub const MAX_STAMPS: usize = 4;

/// The time stamps a served iteration stored -- `(address, width)` each, `count` of them -- and
/// the time base at the service: `(time base, stamps, count)`.
type OwedStamps = (u64, [(u64, u8); MAX_STAMPS], usize);

/// Whether the processor recognises the hardware idle loop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IdleRecognition {
    /// Never (the simulator environment: the guest asks for idle by its escape word).
    #[default]
    Off,
    /// The hint spin of [this module](self).
    HintSpin,
}

impl IdleRecognition {
    pub fn describe(self) -> &'static str {
        match self {
            IdleRecognition::Off => "off",
            IdleRecognition::HintSpin => "hint spin (the low-priority hint's store-free, time-gated cycle, by its properties)",
        }
    }
}

/// Why a recording was abandoned (before it was confirmed) or ended (after it was served).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Abandon {
    Store,
    Barrier,
    CacheOp,
    Translation,
    SystemCall,
    Attn,
    Escape,
    SprWrite,
    InterruptReturn,
    Reservation,
    VaryingSpr,
    Io,
    ExitHint,
    Unmodeled,
    TbUse,
    TbAddress,
    StaleTb,
    Mismatch,
    Overlong,
    Interrupt,
    Machine,
}

impl Abandon {
    pub const COUNT: usize = 21;
    pub const ALL: [Abandon; Abandon::COUNT] = [
        Abandon::Store,
        Abandon::Barrier,
        Abandon::CacheOp,
        Abandon::Translation,
        Abandon::SystemCall,
        Abandon::Attn,
        Abandon::Escape,
        Abandon::SprWrite,
        Abandon::InterruptReturn,
        Abandon::Reservation,
        Abandon::VaryingSpr,
        Abandon::Io,
        Abandon::ExitHint,
        Abandon::Unmodeled,
        Abandon::TbUse,
        Abandon::TbAddress,
        Abandon::StaleTb,
        Abandon::Mismatch,
        Abandon::Overlong,
        Abandon::Interrupt,
        Abandon::Machine,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Abandon::Store => "a store that is not a plain one of a clean value or a time stamp",
            Abandon::Barrier => "a barrier (sync/isync/eieio)",
            Abandon::CacheOp => "a cache operation",
            Abandon::Translation => "a translation operation",
            Abandon::SystemCall => "sc",
            Abandon::Attn => "attn",
            Abandon::Escape => "an op-60 word",
            Abandon::SprWrite => "an SPR or MSR write",
            Abandon::InterruptReturn => "an interrupt return",
            Abandon::Reservation => "a reservation",
            Abandon::VaryingSpr => "a varying SPR read (not the time base)",
            Abandon::Io => "a memory-mapped I/O load",
            Abandon::ExitHint => "the exit hint or 2,2,2",
            Abandon::Unmodeled => "an instruction the classifier does not model",
            Abandon::TbUse => "the time base used other than plus a constant",
            Abandon::TbAddress => "the time base used as an address",
            Abandon::StaleTb => "an earlier iteration's time base read",
            Abandon::Mismatch => "two iterations disagree",
            Abandon::Overlong => "no cycle within the longest iteration",
            Abandon::Interrupt => "an interrupt delivered",
            Abandon::Machine => "the processor returned to the machine",
        }
    }
}

/// What the recogniser saw, for the end-of-run report.
#[derive(Clone, Debug, Default)]
pub struct HintSpinLedger {
    /// Recordings begun (each `or 1,1,1` seen while watching).
    pub recordings: u64,
    /// Recordings confirmed (two agreeing iterations with a crossing).
    pub confirmed: u64,
    /// Services asked of the machine.
    pub served: u64,
    /// Recordings abandoned before their first service, and ended after one, by reason.
    pub abandoned: [u64; Abandon::COUNT],
    pub ended: [u64; Abandon::COUNT],
    /// Agreeing iterations with no time-base compare: a halted (time-free) spin, never served.
    pub halted: u64,
    pub halted_at: Option<u64>,
    /// The unmodelled instructions met, `(pc, word, times)`, the first sixteen distinct words.
    pub unmodeled: Vec<(u64, u32, u64)>,
    /// The anchors served, `(pc, services)`, the first eight distinct.
    pub anchors: Vec<(u64, u64)>,
    /// Time stamps moved on after a service, and the stores that failed to (none expected).
    pub stamps_moved: u64,
    pub stamps_failed: u64,
    /// Re-arming polls learned, and the services that passed one (served past the poll's own
    /// crossing, to the loop's other deadlines).
    pub rearms: u64,
    pub past_polls: u64,
    /// Learned polls whose next iteration did not come back to the iteration before them.
    pub rearms_refused: u64,
    /// The services that passed two polls or more.
    pub past_polls_two: u64,
    /// Iterations whose new stamps taught no poll (every poll learned forgotten), by reason.
    pub rearms_unlearned: [u64; Unlearned::COUNT],
    /// Selects of a time-base operand by a compare's outcome: the `Tb` operand chosen, and the
    /// clean one ([the module doc](self), item 10).
    pub selects_tb: u64,
    pub selects_clean: u64,
}

/// Why an iteration's new time stamps taught no re-arming poll ([the module doc](self), item 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Unlearned {
    TwoNew,
    Full,
    NoCompare,
    CleanStore,
    Untracked,
}

impl Unlearned {
    pub const COUNT: usize = 5;
    pub const ALL: [Unlearned; Unlearned::COUNT] =
        [Unlearned::TwoNew, Unlearned::Full, Unlearned::NoCompare, Unlearned::CleanStore, Unlearned::Untracked];

    pub fn name(self) -> &'static str {
        match self {
            Unlearned::TwoNew => "two new stamps",
            Unlearned::Full => "a new poll beyond the most kept",
            Unlearned::NoCompare => "a stamp no earlier compare read",
            Unlearned::CleanStore => "a clean store the iteration before does not make",
            Unlearned::Untracked => "an iteration before without a crossing, or a table overflowed",
        }
    }
}

impl HintSpinLedger {
    fn note_unmodeled(&mut self, pc: u64, word: u32) {
        if let Some(e) = self.unmodeled.iter_mut().find(|e| e.1 == word) {
            e.2 += 1;
        } else if self.unmodeled.len() < 16 {
            self.unmodeled.push((pc, word, 1));
        }
    }

    fn note_anchor(&mut self, pc: u64) {
        if let Some(e) = self.anchors.iter_mut().find(|e| e.0 == pc) {
            e.1 += 1;
        } else if self.anchors.len() < 8 {
            self.anchors.push((pc, 1));
        }
    }
}

/// The cells a clean register's value was computed from: up to two loaded addresses (a stamp
/// plus a period, say; 0 = none), [`SRC_MANY`] past that.
type Srcs = [u64; 2];
const NO_SRC: Srcs = [0, 0];
const SRC_MANY: Srcs = [u64::MAX, u64::MAX];

fn merge_srcs(a: Srcs, b: Srcs) -> Srcs {
    if a == SRC_MANY || b == SRC_MANY {
        return SRC_MANY;
    }
    let mut out = NO_SRC;
    let mut n = 0;
    for x in a.into_iter().chain(b) {
        if x == 0 || out[..n].contains(&x) {
            continue;
        }
        if n == 2 {
            return SRC_MANY;
        }
        out[n] = x;
        n += 1;
    }
    out
}

fn has_src(s: Srcs, cell: u64) -> bool {
    s != SRC_MANY && cell != 0 && s.contains(&cell)
}

/// The most time-base compares one iteration keeps ([`Iteration::cmps`]).
pub const MAX_COMPARES: usize = 8;
/// The most clean stores one iteration keeps ([`Iteration::cstores`]).
const MAX_CLEAN_STORES: usize = 4;

/// One compare of a time-base value with a clean one: where, when its outcome first changes (an
/// absolute time base, from the iteration's anchor), the cells its clean operand came from, and
/// its place in the iteration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Cmp {
    pc: u64,
    at: u64,
    srcs: Srcs,
    seq: u32,
}

/// The most re-arming polls one recording keeps ([the module doc](self), item 7).
pub const MAX_POLLS: usize = 2;

/// A re-arming poll learned in this recording ([the module doc](self), "Re-arming polls"): the
/// compare at `pc` of the time base with a value computed from `cell`, whose crossing iteration
/// stored the time base into `cell` -- and into the learned polls' cells in `also`, their own
/// re-arm -- and changed nothing else; `bounds` are that iteration's other compares (their
/// changes absolute time bases); `before` the iteration before it, which the iteration after it
/// must equal (`verified`) before a service passes the poll.
#[derive(Clone, Debug)]
struct Rearm {
    pc: u64,
    cell: u64,
    also: [u64; MAX_POLLS],
    bounds: [Cmp; MAX_COMPARES],
    nbounds: usize,
    before: (u32, u64, EndState),
    verified: bool,
}

impl Rearm {
    /// Whether `k` is this poll's compare.
    fn is_compare(&self, k: &Cmp) -> bool {
        k.pc == self.pc && has_src(k.srcs, self.cell)
    }

    /// Whether the clean register computed from `s` was computed from a cell this poll's
    /// iteration restamped.
    fn restamped(&self, s: Srcs) -> bool {
        has_src(s, self.cell) || self.also.iter().any(|&c| has_src(s, c))
    }
}

/// A general register's relation to the time base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tag {
    Clean,
    Tb,
    TbOther,
    Stale,
}

/// One iteration's account.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Iteration {
    count: u32,
    path: u64,
    loads: u64,
    tb_anchor: u64,
    crossing: Option<u64>,
    /// The time stamps stored: `(address, width)`, a time-base value plus a constant each.
    stamps: [(u64, u8); MAX_STAMPS],
    nstamps: usize,
    /// Each stamp's place in the iteration (its instruction's number).
    stamp_seq: [u32; MAX_STAMPS],
    /// The time-base compares, in order (`cmps_over`: more than [`MAX_COMPARES`]).
    cmps: [Cmp; MAX_COMPARES],
    ncmps: usize,
    cmps_over: bool,
    /// The clean stores, `(address, width, value)` (`cstores_over`: more than kept).
    cstores: [(u64, u8, u64); MAX_CLEAN_STORES],
    ncstores: usize,
    cstores_over: bool,
}

impl Iteration {
    fn new() -> Iteration {
        Iteration {
            count: 0,
            path: 0xcbf2_9ce4_8422_2325,
            loads: 0x8422_2325_cbf2_9ce4,
            tb_anchor: 0,
            crossing: None,
            stamps: [(0, 0); MAX_STAMPS],
            nstamps: 0,
            stamp_seq: [0; MAX_STAMPS],
            cmps: [Cmp::default(); MAX_COMPARES],
            ncmps: 0,
            cmps_over: false,
            cstores: [(0, 0, 0); MAX_CLEAN_STORES],
            ncstores: 0,
            cstores_over: false,
        }
    }

    fn cross(&mut self, pc: u64, d: Option<u64>, srcs: Srcs) {
        if let Some(d) = d {
            if self.ncmps == MAX_COMPARES {
                self.cmps_over = true;
            } else {
                self.cmps[self.ncmps] = Cmp { pc, at: self.tb_anchor.saturating_add(d), srcs, seq: self.count };
                self.ncmps += 1;
            }
            if self.crossing.map_or(true, |c| d < c) {
                self.crossing = Some(d);
            }
        }
    }
}

#[inline(always)]
fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x0000_0100_0000_01B3).rotate_left(23)
}

/// The architected state at an iteration's end, for the agreement test.
#[derive(Clone, Debug, PartialEq, Eq)]
struct EndState {
    gpr: [u64; 32],
    tags: [Tag; 32],
    cr: u32,
    xer: u64,
    ctr: u64,
    lr: u64,
    msr: u64,
}

impl EndState {
    /// Agreement: the same tags, the same value in every clean register, the same CR, XER,
    /// CTR, LR, MSR.
    fn agrees(&self, o: &EndState) -> bool {
        self.agrees_but(o, |_| false)
    }

    /// Agreement but for the clean registers `skip` names (those computed from a re-armed
    /// stamp).
    fn agrees_but(&self, o: &EndState, skip: impl Fn(usize) -> bool) -> bool {
        self.tags == o.tags
            && (0..32).all(|r| self.tags[r] != Tag::Clean || self.gpr[r] == o.gpr[r] || skip(r))
            && (self.cr, self.xer, self.ctr, self.lr, self.msr) == (o.cr, o.xer, o.ctr, o.lr, o.msr)
    }
}

/// What an iteration that disagrees with the one before it teaches about re-arming polls.
enum Learned {
    /// It stored no new stamp: whatever was learned stands.
    Keep,
    /// Its new stamps are no poll's: forget every poll learned.
    Forget(Unlearned),
    /// The polls whose cells it restamped (at most one not learned before), learned from it.
    Polls(Vec<Rearm>),
}

/// Whether `c`, disagreeing with `r` (ending `e`), is a re-arming poll's iteration, the polls
/// `polls` learned: every stamp it stores that `r` does not goes into a cell from which an
/// earlier compare of `c` -- one `r` executed too -- computed its clean operand, and at most one
/// of those cells is not a poll's in `polls` (and then `polls` has room); every other stamp and
/// every clean store of `c` is one `r` makes too (the same value for a clean store); no table
/// overflowed.
fn learn_rearm(r: &Iteration, e: &EndState, c: &Iteration, polls: &[Rearm]) -> Learned {
    let in_r = |ea: u64| r.stamps[..r.nstamps].iter().any(|&(a, _)| a == ea);
    let mut new = [(0u64, 0u32); MAX_STAMPS];
    let mut nnew = 0;
    for (&(a, _), &seq) in c.stamps[..c.nstamps].iter().zip(&c.stamp_seq) {
        if !in_r(a) {
            new[nnew] = (a, seq);
            nnew += 1;
        }
    }
    let new = &new[..nnew];
    if new.is_empty() {
        return Learned::Keep;
    }
    if r.crossing.is_none() || c.cmps_over || r.cmps_over || c.cstores_over || r.cstores_over {
        return Learned::Forget(Unlearned::Untracked);
    }
    if !c.cstores[..c.ncstores].iter().all(|s| r.cstores[..r.ncstores].contains(s)) {
        return Learned::Forget(Unlearned::CleanStore);
    }
    let unknown = new.iter().filter(|(a, _)| !polls.iter().any(|k| k.cell == *a)).count();
    if unknown > 1 {
        return Learned::Forget(Unlearned::TwoNew);
    }
    if unknown == 1 && polls.len() == MAX_POLLS {
        return Learned::Forget(Unlearned::Full);
    }
    let mut out = Vec::with_capacity(new.len());
    for &(cell, seq) in new {
        let poll = c.cmps[..c.ncmps]
            .iter()
            .find(|k| k.seq < seq && has_src(k.srcs, cell) && r.cmps[..r.ncmps].iter().any(|q| q.pc == k.pc));
        let Some(poll) = poll else { return Learned::Forget(Unlearned::NoCompare) };
        let mut also = [0u64; MAX_POLLS];
        for (slot, &(a, _)) in also.iter_mut().zip(new.iter().filter(|(a, _)| *a != cell)) {
            *slot = a;
        }
        let mut bounds = [Cmp::default(); MAX_COMPARES];
        let mut nbounds = 0;
        for k in c.cmps[..c.ncmps].iter().filter(|k| k.pc != poll.pc) {
            bounds[nbounds] = *k;
            nbounds += 1;
        }
        out.push(Rearm { pc: poll.pc, cell, also, bounds, nbounds, before: (r.count, r.path, e.clone()), verified: false });
    }
    Learned::Polls(out)
}

/// The deadline past the verified polls among `polls` that `cur` (whose own crossing is the
/// time base `own`) passes ([the module doc](self), item 9), and how many polls it skips: the
/// nearest of `cur`'s compares' changes and the passed polls' bounds, every passed poll's
/// compare left out.  `None` when it passes none.
fn past_polls(polls: &[Rearm], cur: &Iteration, own: u64) -> Option<(u64, usize)> {
    let n = polls.len();
    // the polls a stale bound keeps from being passed
    let mut held = 0u32;
    loop {
        // the verified polls cur executes, and those among a passed poll's bounds
        let mut passed = 0u32;
        for (i, p) in polls.iter().enumerate() {
            if p.verified && held & (1 << i) == 0 && cur.cmps[..cur.ncmps].iter().any(|k| p.is_compare(k)) {
                passed |= 1 << i;
            }
        }
        loop {
            let mut more = passed;
            for j in (0..n).filter(|j| passed & (1 << j) != 0) {
                for b in &polls[j].bounds[..polls[j].nbounds] {
                    for (i, p) in polls.iter().enumerate() {
                        if p.verified && held & (1 << i) == 0 && p.is_compare(b) {
                            more |= 1 << i;
                        }
                    }
                }
            }
            if more == passed {
                break;
            }
            passed = more;
        }
        if passed == 0 {
            return None;
        }
        let skipped = |k: &Cmp| (0..n).any(|i| passed & (1 << i) != 0 && polls[i].is_compare(k));
        let members = || (0..n).filter(move |i| passed & (1 << i) != 0);
        // a passed poll's bound changing no later than cur's own crossing: that poll's iteration
        // would no longer be the one learned, so it is not passed
        if let Some(j) = members().find(|&j| polls[j].bounds[..polls[j].nbounds].iter().any(|b| !skipped(b) && b.at <= own)) {
            held |= 1 << j;
            continue;
        }
        let deadline = cur.cmps[..cur.ncmps]
            .iter()
            .chain(members().flat_map(|j| polls[j].bounds[..polls[j].nbounds].iter()))
            .filter(|k| !skipped(k))
            .map(|k| k.at)
            .min()
            .unwrap_or(u64::MAX);
        // the polls whose own crossing comes before the deadline: those it skips
        let all = cur.cmps[..cur.ncmps].iter().chain(members().flat_map(|j| polls[j].bounds[..polls[j].nbounds].iter()));
        let count = members().filter(|&i| all.clone().any(|k| polls[i].is_compare(k) && k.at < deadline)).count();
        return Some((deadline, count));
    }
}

/// What set the XER's fixed-point compare condition (`LT`, `GT`, `EQ`) last in this iteration
/// ([the module doc](self), item 10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cond {
    /// Nothing yet, or something whose outcome may change during a service.
    Unknown,
    /// A compare of two clean values, or a record form of a clean result: never changes.
    Fixed,
    /// A compare of a `Tb` value with a clean one, or a record form of a `Tb` result: changes
    /// at its crossing, which ends a service.
    Crossing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Watching,
    Recording,
}

/// The recogniser's state, held by the processor.  Not saved: a loaded machine starts
/// watching.
#[derive(Clone, Debug)]
pub struct HintSpinWatch {
    pub mode: IdleRecognition,
    state: State,
    anchor: u64,
    tags: [Tag; 32],
    /// The cells each register's clean value was computed from ([`Srcs`]).
    srcs: [Srcs; 32],
    /// The re-arming polls learned in this recording (at most [`MAX_POLLS`]).
    polls: Vec<Rearm>,
    /// What set the XER's fixed-point compare condition last in this iteration (item 10).
    cond: Cond,
    /// The instruction being observed (for a record form's crossing, finished after it).
    cur_pc: u64,
    cur: Iteration,
    reference: Option<(Iteration, EndState)>,
    /// Services since this recording began.
    served_here: u64,
    /// Memory-mapped I/O accesses (counted by the load and store paths, read across one
    /// instruction).
    pub mmio_accesses: u64,
    /// The time stamps of the iteration just served and the time base at the service: moved
    /// on by the time the service added, before anything else runs ([`Cpu::watch_resume`]).
    owed: Option<OwedStamps>,
    pub ledger: HintSpinLedger,
}

impl Default for HintSpinWatch {
    fn default() -> Self {
        HintSpinWatch {
            mode: IdleRecognition::Off,
            state: State::Watching,
            anchor: 0,
            tags: [Tag::Clean; 32],
            srcs: [NO_SRC; 32],
            polls: Vec::new(),
            cond: Cond::Unknown,
            cur_pc: 0,
            cur: Iteration::new(),
            reference: None,
            served_here: 0,
            mmio_accesses: 0,
            owed: None,
            ledger: HintSpinLedger::default(),
        }
    }
}

impl HintSpinWatch {
    #[inline(always)]
    pub fn on(&self) -> bool {
        self.mode == IdleRecognition::HintSpin
    }

    #[inline(always)]
    pub fn recording(&self) -> bool {
        self.state == State::Recording
    }

    /// Drop the recording, counting why.
    pub fn abandon(&mut self, why: Abandon) {
        if self.state != State::Recording {
            return;
        }
        if self.served_here > 0 {
            self.ledger.ended[why as usize] += 1;
        } else {
            self.ledger.abandoned[why as usize] += 1;
        }
        self.state = State::Watching;
        self.reference = None;
        self.polls.clear();
        self.served_here = 0;
    }

    /// The time base the processor hands the service at: the stamps owed are moved on from it.
    pub(crate) fn served_at(&mut self, tb: u64) {
        if let Some(o) = self.owed.as_mut() {
            o.0 = tb;
        }
    }

    fn begin(&mut self, pc: u64) {
        self.state = State::Recording;
        self.anchor = pc;
        self.tags = [Tag::Clean; 32];
        self.srcs = [NO_SRC; 32];
        self.polls.clear();
        self.cond = Cond::Unknown;
        self.cur = Iteration::new();
        self.reference = None;
        self.served_here = 0;
        self.ledger.recordings += 1;
    }
}

/// Ticks after which a compare of `x` (moving with the time base) against `v` (fixed), at
/// `bits` width, signed or not, first has a different outcome: when `x` reaches `v`, or
/// wraps past the end of the compare's order.  `None` only for a wrap a full cycle away
/// with `x` past `v` (never: then reaching `v` is sooner).
pub fn next_change(x: u64, v: u64, bits: u32, signed: bool) -> Option<u64> {
    let m = if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 };
    let (x, v) = (x & m, v & m);
    if x == v {
        return Some(1);
    }
    let to_eq = v.wrapping_sub(x) & m;
    let boundary = if signed { 1u64 << (bits.min(64) - 1) } else { 0 };
    let to_wrap = boundary.wrapping_sub(x) & m;
    Some(if to_wrap == 0 { to_eq } else { to_eq.min(to_wrap) })
}

/// What one instruction is to the recogniser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// `or 1,1,1`.
    HintLow,
    /// Abandon at once.
    Stop(Abandon),
    /// A compare of `ra` with `rb` or an immediate.
    Compare { ra: u8, rb: Option<u8>, imm: u64, wide: bool, signed: bool },
    /// A load into `rt` from `(ra|0) + disp` or `(ra|0) + (rb)`; `update` writes `ra`.
    Load { rt: u8, ra: u8, rb: Option<u8>, disp: u64, size: u8, update: bool },
    /// A plain store (no update) of `rs` at `(ra|0) + disp` or `(ra|0) + (rb)`.
    Store { rs: u8, ra: u8, rb: Option<u8>, disp: u64, size: u8 },
    /// `mftb` / `mfspr 268`.
    Mftb { rt: u8 },
    /// An arithmetic or logical instruction writing `rt` from the registers in `reads`.
    Alu { rt: u8, reads: u32, kind: AluKind, rc: bool },
    /// A select: `rt` from `first` if XER bit `xbi` + 32 is set, else `second` (`None`: an
    /// immediate operand); `reads` the registers among them.
    Select { rt: u8, first: Option<u8>, second: Option<u8>, xbi: u8, reads: u32, rc: bool },
    /// A register written from a non-varying cell (`mfcr`, `mfmsr`, `mfspr` of LR/CTR/XER/
    /// SPRG/PVR).
    ReadCell { rt: u8 },
    /// Reads the registers in `reads`, writes none (traps, `mtcrf`).
    Use { reads: u32 },
    /// Branches and CR logic: no general register.
    Flow,
}

/// How an ALU result relates to its operands' time base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AluKind {
    /// `rt = ra + rb` (`rb` = `None`: `ra + imm`; `ra` 0 with `zero_ra`: the immediate alone).
    Add { ra: u8, rb: Option<u8>, zero_ra: bool },
    /// `rt = rb - ra`.
    SubtractFrom { ra: u8, rb: u8 },
    /// `rt = rs` (`or rt,rs,rs`, `ori rt,rs,0`).
    Move { rs: u8 },
    /// Anything else: a tainted operand gives a `TbOther` result.
    Other,
}

const fn bit(r: usize) -> u32 {
    1u32 << r
}

#[inline(always)]
fn sext16(v: u32) -> u64 {
    v as u16 as i16 as i64 as u64
}

/// Classify `w`.  Mirrors the interpreter's dispatch (`crate::exec`) for every instruction
/// the recogniser models; everything else is [`Abandon::Unmodeled`].
pub fn classify(w: Word) -> Op {
    let b = w.bits();
    if b == HINT_LOW {
        return Op::HintLow;
    }
    if b == HINT_NORMAL {
        return Op::Stop(Abandon::ExitHint);
    }
    let (rt, ra, rb) = (w.rt() as u8, w.ra() as u8, w.rb() as u8);
    let rc = b & 1 != 0;
    let alu = |rt: u8, reads: u32, rc: bool| Op::Alu { rt, reads, kind: AluKind::Other, rc };
    match w.opcd() {
        0 => {
            if b == crate::cpu::ATTN {
                Op::Stop(Abandon::Attn)
            } else {
                Op::Stop(Abandon::Unmodeled)
            }
        }
        2 | 3 => Op::Use { reads: bit(ra as usize) },
        7 | 8 => alu(rt, bit(ra as usize), false),
        10 => Op::Compare { ra, rb: None, imm: (b & 0xFFFF) as u64, wide: w.l(), signed: false },
        11 => Op::Compare { ra, rb: None, imm: sext16(b), wide: w.l(), signed: true },
        12 | 13 => Op::Alu { rt, reads: bit(ra as usize), kind: AluKind::Add { ra, rb: None, zero_ra: false }, rc: w.opcd() == 13 },
        14 | 15 => {
            let reads = if ra == 0 { 0 } else { bit(ra as usize) };
            Op::Alu { rt, reads, kind: AluKind::Add { ra, rb: None, zero_ra: true }, rc: false }
        }
        16 | 18 => Op::Flow,
        17 => Op::Stop(Abandon::SystemCall),
        19 => match w.xo() {
            16 | 528 => Op::Flow,
            0 | 33 | 129 | 193 | 225 | 257 | 289 | 417 | 449 => Op::Flow,
            150 => Op::Stop(Abandon::Barrier),
            18 | 50 | 274 | 82 => Op::Stop(Abandon::InterruptReturn),
            _ => Op::Stop(Abandon::Unmodeled),
        },
        // rlwimi reads its target too; rlwnm its shift register
        20 => alu(ra, bit(rt as usize) | bit(ra as usize), rc),
        21 => alu(ra, bit(rt as usize), rc),
        23 => alu(ra, bit(rt as usize) | bit(rb as usize), rc),
        24 if b & 0xFFFF == 0 => Op::Alu { rt: ra, reads: bit(rt as usize), kind: AluKind::Move { rs: rt }, rc: false },
        24..=27 => alu(ra, bit(rt as usize), false),
        28 | 29 => alu(ra, bit(rt as usize), true),
        30 => {
            if b & 0x18 == 0x18 {
                let form = (b & 0x6) >> 1;
                let first = (form & 2 != 0).then_some(rt);
                let second = (form & 1 != 0).then_some(rb);
                let reads = first.map_or(0, |r| bit(r as usize)) | second.map_or(0, |r| bit(r as usize));
                Op::Select { rt: ra, first, second, xbi: w.xbi() as u8, reads, rc }
            } else {
                let mds = matches!((b >> 1) & 0xF, 8 | 9);
                let rldimi = !mds && (b >> 2) & 7 == 3;
                let mut reads = bit(rt as usize);
                if mds {
                    reads |= bit(rb as usize);
                }
                if rldimi {
                    reads |= bit(ra as usize);
                }
                alu(ra, reads, rc)
            }
        }
        31 => op31(w, rt, ra, rb, rc),
        32..=35 | 40..=43 => {
            let size = match w.opcd() {
                32 | 33 => 4,
                34 | 35 => 1,
                _ => 2,
            };
            Op::Load { rt, ra, rb: None, disp: sext16(b), size, update: w.opcd() & 1 != 0 }
        }
        // the plain stores (no update): a clean value, or a time stamp ([`Op::Store`])
        36 => Op::Store { rs: rt, ra, rb: None, disp: sext16(b), size: 4 },
        38 => Op::Store { rs: rt, ra, rb: None, disp: sext16(b), size: 1 },
        44 => Op::Store { rs: rt, ra, rb: None, disp: sext16(b), size: 2 },
        62 if b & 3 == 0 => Op::Store { rs: rt, ra, rb: None, disp: sext16(b & 0xFFFC), size: 8 },
        37 | 39 | 45 | 47 | 62 => Op::Stop(Abandon::Store),
        58 => match b & 3 {
            0 => Op::Load { rt, ra, rb: None, disp: sext16(b & 0xFFFC), size: 8, update: false },
            1 => Op::Load { rt, ra, rb: None, disp: sext16(b & 0xFFFC), size: 8, update: true },
            2 => Op::Load { rt, ra, rb: None, disp: sext16(b & 0xFFFC), size: 4, update: false },
            _ => Op::Stop(Abandon::Unmodeled),
        },
        60 => Op::Stop(Abandon::Escape),
        _ => Op::Stop(Abandon::Unmodeled),
    }
}

fn op31(w: Word, rt: u8, ra: u8, rb: u8, rc: bool) -> Op {
    let (srt, sra, srb) = (bit(rt as usize), bit(ra as usize), bit(rb as usize));
    let alu = |reads: u32, rc: bool| Op::Alu { rt: ra, reads, kind: AluKind::Other, rc };
    let arith = |reads: u32, kind: AluKind| Op::Alu { rt, reads, kind, rc };
    if w.xo6() == 36 {
        // txer: traps on an XER bit; reads no general register
        return Op::Flow;
    }
    let xo = w.xo();
    let indexed = |size: u8, update: bool| Op::Load { rt, ra, rb: Some(rb), disp: 0, size, update };
    match xo {
        0 | 32 => Op::Compare { ra, rb: Some(rb), imm: 0, wide: w.l(), signed: xo == 0 },
        4 | 68 => Op::Use { reads: sra | srb },
        // add (and addo)
        266 | 778 => arith(sra | srb, AluKind::Add { ra, rb: Some(rb), zero_ra: false }),
        // subf (and subfo)
        40 | 552 => arith(sra | srb, AluKind::SubtractFrom { ra, rb }),
        8 | 520 | 136 | 648 | 138 | 650 | 10 | 522 => arith(sra | srb, AluKind::Other),
        200 | 712 | 202 | 714 | 232 | 744 | 234 | 746 | 104 | 616 => arith(sra, AluKind::Other),
        235 | 747 | 75 | 11 | 233 | 745 | 73 | 9 | 491 | 1003 | 459 | 971 | 489 | 1001 | 457 | 969 => {
            arith(sra | srb, AluKind::Other)
        }
        444 if rt == rb => Op::Alu { rt: ra, reads: srt, kind: AluKind::Move { rs: rt }, rc },
        28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 | 508 => alu(srt | srb, rc),
        954 | 922 | 986 | 26 | 58 | 122 | 378 | 506 => alu(srt, rc),
        24 | 536 | 27 | 539 | 792 | 794 => alu(srt | srb, rc),
        824 | 826 | 827 => alu(srt, rc),
        19 | 83 => Op::ReadCell { rt },
        144 => Op::Use { reads: srt },
        512 | 544 => Op::Flow,
        146 | 178 | 467 => Op::Stop(Abandon::SprWrite),
        339 | 371 => match w.spr() {
            spr::TBL_READ => Op::Mftb { rt },
            spr::TBU_READ => Op::Alu { rt, reads: 0, kind: AluKind::Other, rc: false },
            1 | 8 | 9 | 272..=275 | 287 => Op::ReadCell { rt },
            _ => Op::Stop(Abandon::VaryingSpr),
        },
        23 => indexed(4, false),
        55 => indexed(4, true),
        87 => indexed(1, false),
        119 => indexed(1, true),
        279 => indexed(2, false),
        311 => indexed(2, true),
        343 => indexed(2, false),
        375 => indexed(2, true),
        21 => indexed(8, false),
        53 => indexed(8, true),
        341 => indexed(4, false),
        373 => indexed(4, true),
        790 => indexed(2, false),
        534 => indexed(4, false),
        532 => indexed(8, false),
        151 => Op::Store { rs: rt, ra, rb: Some(rb), disp: 0, size: 4 },
        215 => Op::Store { rs: rt, ra, rb: Some(rb), disp: 0, size: 1 },
        407 => Op::Store { rs: rt, ra, rb: Some(rb), disp: 0, size: 2 },
        149 => Op::Store { rs: rt, ra, rb: Some(rb), disp: 0, size: 8 },
        183 | 247 | 439 | 181 | 918 | 662 | 660 | 1014 | 725 | 661 | 757 | 693 => {
            Op::Stop(Abandon::Store)
        }
        20 | 84 | 150 | 214 => Op::Stop(Abandon::Reservation),
        278 | 246 => Op::Flow,
        598 | 854 | 886 => Op::Stop(Abandon::Barrier),
        54 | 86 | 982 | 470 | 758 => Op::Stop(Abandon::CacheOp),
        306 | 274 | 566 | 434 | 498 | 402 => Op::Stop(Abandon::Translation),
        _ => Op::Stop(Abandon::Unmodeled),
    }
}

/// A stale register among `mask`.
fn reads_ok(tags: &[Tag; 32], mask: u32) -> Result<(), Abandon> {
    let mut m = mask;
    while m != 0 {
        let r = m.trailing_zeros() as usize;
        m &= m - 1;
        if tags[r] == Tag::Stale {
            return Err(Abandon::StaleTb);
        }
    }
    Ok(())
}

/// A register among `mask` that is not clean.
fn tainted(tags: &[Tag; 32], mask: u32) -> bool {
    let mut m = mask;
    while m != 0 {
        let r = m.trailing_zeros() as usize;
        m &= m - 1;
        if tags[r] != Tag::Clean {
            return true;
        }
    }
    false
}

/// What the observation before an instruction leaves for the one after it.
#[derive(Clone, Copy, Debug)]
pub enum Before {
    /// Not recording (or the recording ended here).
    Nothing,
    /// The iteration agreed: ask the machine to serve the idle until `deadline` (a time base).
    Serve(u64),
    /// Finish the observation after the instruction executes.
    After(After),
}

/// The part of an observation that needs the instruction's result.
#[derive(Clone, Copy, Debug)]
pub struct After {
    /// A register written and the tag it takes.
    dest: Option<(u8, Tag)>,
    /// A second register written (an update-form load's base).
    dest2: Option<(u8, Tag)>,
    /// A load's address and width: its value is read from `dest` after.
    load: Option<(u64, u8)>,
    /// A record form whose result is a time-base value: CR0 compares it with zero.
    record: Option<u8>,
    /// The cells `dest`'s clean value comes from (a load's own address is added after).
    srcs: Srcs,
    mmio_before: u64,
}

impl Cpu {
    /// Observe the instruction `w` at `pc` before it executes.  Watching: the low hint begins
    /// a recording.  Recording: at the anchor, the iteration closes (and may ask for service);
    /// otherwise the instruction is classified and the tags moved.
    pub(crate) fn watch_before(&mut self, pc: u64, w: Word) -> Before {
        if !self.watch.recording() {
            // watching costs one compare: only the low hint begins a recording
            if w.bits() != HINT_LOW {
                return Before::Nothing;
            }
            self.watch.begin(pc);
        }
        let op = classify(w);
        if pc == self.watch.anchor && op == Op::HintLow && self.watch.cur.count > 0 {
            if let Some(deadline) = self.close_iteration() {
                return Before::Serve(deadline);
            }
            if !self.watch.recording() {
                return Before::Nothing;
            }
        }
        let tb_now = self.tb();
        let regs = &self.regs;
        let wch = &mut self.watch;
        if wch.cur.count == 0 {
            wch.cur.tb_anchor = tb_now;
        }
        wch.cur.count += 1;
        if wch.cur.count > MAX_ITERATION {
            wch.abandon(Abandon::Overlong);
            return Before::Nothing;
        }
        wch.cur.path = mix(wch.cur.path, pc);
        wch.cur_pc = pc;
        let tags = wch.tags;
        let tag = |r: u8| tags[r as usize];
        let mut after = After { dest: None, dest2: None, load: None, record: None, srcs: NO_SRC, mmio_before: wch.mmio_accesses };
        let srcs = wch.srcs;
        match op {
            Op::HintLow | Op::Flow => {}
            Op::Stop(why) => {
                if why == Abandon::Unmodeled {
                    wch.ledger.note_unmodeled(pc, w.bits());
                }
                wch.abandon(why);
                return Before::Nothing;
            }
            Op::Compare { ra, rb, imm, wide, signed } => {
                let mask = bit(ra as usize) | rb.map_or(0, |r| bit(r as usize));
                if let Err(why) = reads_ok(&tags, mask) {
                    wch.abandon(why);
                    return Before::Nothing;
                }
                let (ta, va) = (tag(ra), regs.gpr[ra as usize]);
                let (tb, vb) = match rb {
                    Some(r) => (tag(r), regs.gpr[r as usize]),
                    None => (Tag::Clean, imm),
                };
                let bits = if wide { 64 } else { 32 };
                match (ta, tb) {
                    (Tag::Clean, Tag::Clean) => wch.cond = Cond::Fixed,
                    (Tag::Tb, Tag::Tb) => wch.cond = Cond::Unknown,
                    (Tag::Tb, Tag::Clean) => {
                        let from = rb.map_or(NO_SRC, |r| srcs[r as usize]);
                        wch.cur.cross(pc, next_change(va, vb, bits, signed), from);
                        wch.cond = Cond::Crossing;
                    }
                    (Tag::Clean, Tag::Tb) => {
                        wch.cur.cross(pc, next_change(vb, va, bits, signed), srcs[ra as usize]);
                        wch.cond = Cond::Crossing;
                    }
                    _ => {
                        wch.abandon(Abandon::TbUse);
                        return Before::Nothing;
                    }
                }
            }
            Op::Load { rt, ra, rb, disp, size, update } => {
                let mask = if ra == 0 && !update { 0 } else { bit(ra as usize) } | rb.map_or(0, |r| bit(r as usize));
                if let Err(why) = reads_ok(&tags, mask) {
                    wch.abandon(why);
                    return Before::Nothing;
                }
                if tainted(&tags, mask) {
                    wch.abandon(Abandon::TbAddress);
                    return Before::Nothing;
                }
                let base = if ra == 0 { 0 } else { regs.gpr[ra as usize] };
                let off = rb.map_or(disp, |r| regs.gpr[r as usize]);
                let ea = base.wrapping_add(off) & regs.ea_mask();
                after.load = Some((ea, size));
                after.dest = Some((rt, Tag::Clean));
                if update {
                    after.dest2 = Some((ra, Tag::Clean));
                }
            }
            Op::Store { rs, ra, rb, disp, size } => {
                let ea_mask = if ra == 0 { 0 } else { bit(ra as usize) } | rb.map_or(0, |r| bit(r as usize));
                if let Err(why) = reads_ok(&tags, ea_mask | bit(rs as usize)) {
                    wch.abandon(why);
                    return Before::Nothing;
                }
                if tainted(&tags, ea_mask) {
                    wch.abandon(Abandon::TbAddress);
                    return Before::Nothing;
                }
                let base = if ra == 0 { 0 } else { regs.gpr[ra as usize] };
                let off = rb.map_or(disp, |r| regs.gpr[r as usize]);
                let ea = base.wrapping_add(off) & regs.ea_mask();
                let key = ea ^ ((size as u64) << 60);
                match tag(rs) {
                    // the same value to the same place every iteration: idempotent
                    Tag::Clean => {
                        let v = regs.gpr[rs as usize];
                        wch.cur.loads = mix(mix(wch.cur.loads, key ^ 0x5), v);
                        let n = wch.cur.ncstores;
                        if n == MAX_CLEAN_STORES {
                            wch.cur.cstores_over = true;
                        } else {
                            wch.cur.cstores[n] = (ea, size, v);
                            wch.cur.ncstores = n + 1;
                        }
                    }
                    // a time stamp: moved on by the service's time afterwards
                    Tag::Tb => {
                        let n = wch.cur.nstamps;
                        let overlaps = wch.cur.stamps[..n]
                            .iter()
                            .any(|&(a, z)| ea < a.wrapping_add(z as u64) && a < ea.wrapping_add(size as u64));
                        if n == MAX_STAMPS || overlaps {
                            wch.abandon(Abandon::Store);
                            return Before::Nothing;
                        }
                        wch.cur.stamps[n] = (ea, size);
                        wch.cur.stamp_seq[n] = wch.cur.count;
                        wch.cur.nstamps = n + 1;
                        wch.cur.loads = mix(wch.cur.loads, key ^ 0x7);
                    }
                    _ => {
                        wch.abandon(Abandon::TbUse);
                        return Before::Nothing;
                    }
                }
            }
            Op::Mftb { rt } => after.dest = Some((rt, Tag::Tb)),
            Op::Alu { rt, reads, kind, rc } => {
                if let Err(why) = reads_ok(&tags, reads) {
                    wch.abandon(why);
                    return Before::Nothing;
                }
                let t = if !tainted(&tags, reads) {
                    Tag::Clean
                } else {
                    match kind {
                        AluKind::Move { rs } => tag(rs),
                        AluKind::Add { ra, rb, .. } => {
                            let tb_ = rb.map_or(Tag::Clean, tag);
                            match (tag(ra), tb_) {
                                (Tag::Tb, Tag::Clean) | (Tag::Clean, Tag::Tb) => Tag::Tb,
                                _ => Tag::TbOther,
                            }
                        }
                        AluKind::SubtractFrom { ra, rb } => match (tag(rb), tag(ra)) {
                            (Tag::Tb, Tag::Clean) => Tag::Tb,
                            (Tag::Tb, Tag::Tb) => Tag::Clean,
                            _ => Tag::TbOther,
                        },
                        AluKind::Other => Tag::TbOther,
                    }
                };
                if t == Tag::Clean {
                    after.srcs = match kind {
                        AluKind::Move { rs } => srcs[rs as usize],
                        AluKind::Add { ra, rb, zero_ra } => {
                            let a = if zero_ra && ra == 0 { NO_SRC } else { srcs[ra as usize] };
                            merge_srcs(a, rb.map_or(NO_SRC, |r| srcs[r as usize]))
                        }
                        _ => NO_SRC,
                    };
                }
                if rc {
                    match t {
                        Tag::Clean => wch.cond = Cond::Fixed,
                        Tag::Tb => {
                            after.record = Some(rt);
                            wch.cond = Cond::Crossing;
                        }
                        _ => {
                            wch.abandon(Abandon::TbUse);
                            return Before::Nothing;
                        }
                    }
                }
                after.dest = Some((rt, t));
            }
            Op::Select { rt, first, second, xbi, reads, rc } => {
                if let Err(why) = reads_ok(&tags, reads) {
                    wch.abandon(why);
                    return Before::Nothing;
                }
                // item 10: by a compare's outcome that holds until a crossing, the chosen
                // operand's tag; anything else tainted is TbOther
                let t = if !tainted(&tags, reads) {
                    Tag::Clean
                } else if (4..=6).contains(&xbi) && wch.cond != Cond::Unknown {
                    let pick = if regs.xer & (1u64 << (31 - xbi as u32)) != 0 { first } else { second };
                    let t = pick.map_or(Tag::Clean, tag);
                    match t {
                        Tag::Tb => wch.ledger.selects_tb += 1,
                        Tag::Clean => {
                            wch.ledger.selects_clean += 1;
                            after.srcs = pick.map_or(NO_SRC, |r| srcs[r as usize]);
                        }
                        _ => {}
                    }
                    t
                } else {
                    Tag::TbOther
                };
                if rc {
                    match t {
                        Tag::Clean => wch.cond = Cond::Fixed,
                        Tag::Tb => {
                            after.record = Some(rt);
                            wch.cond = Cond::Crossing;
                        }
                        _ => {
                            wch.abandon(Abandon::TbUse);
                            return Before::Nothing;
                        }
                    }
                }
                after.dest = Some((rt, t));
            }
            Op::ReadCell { rt } => after.dest = Some((rt, Tag::Clean)),
            Op::Use { reads } => {
                if let Err(why) = reads_ok(&tags, reads) {
                    wch.abandon(why);
                    return Before::Nothing;
                }
                if tainted(&tags, reads) {
                    wch.abandon(Abandon::TbUse);
                    return Before::Nothing;
                }
            }
        }
        Before::After(after)
    }

    /// Finish the observation of an instruction that executed.
    pub(crate) fn watch_after(&mut self, a: After) {
        let wch = &mut self.watch;
        if !wch.recording() {
            return;
        }
        if wch.mmio_accesses != a.mmio_before {
            wch.abandon(Abandon::Io);
            return;
        }
        if let Some((r, t)) = a.dest2 {
            wch.tags[r as usize] = t;
            wch.srcs[r as usize] = NO_SRC;
        }
        if let Some((r, t)) = a.dest {
            wch.tags[r as usize] = t;
            wch.srcs[r as usize] = match a.load {
                Some((ea, _)) => [ea, 0],
                None => a.srcs,
            };
            if let Some((ea, size)) = a.load {
                let v = self.regs.gpr[r as usize];
                wch.cur.loads = mix(mix(wch.cur.loads, ea ^ ((size as u64) << 60)), v);
            }
        }
        if let Some(r) = a.record {
            let v = self.regs.gpr[r as usize];
            let bits = if self.regs.is_64bit() { 64 } else { 32 };
            let pc = wch.cur_pc;
            wch.cur.cross(pc, next_change(v, 0, bits, true), NO_SRC);
        }
    }

    /// The iteration just closed at the anchor: agree it with the last one, and ask for
    /// service when they agree.  Begins the next iteration.
    fn close_iteration(&mut self) -> Option<u64> {
        let end = EndState {
            gpr: self.regs.gpr,
            tags: self.watch.tags,
            cr: self.regs.cr,
            xer: self.regs.xer,
            ctr: self.regs.ctr,
            lr: self.regs.lr,
            msr: self.regs.msr,
        };
        let wch = &mut self.watch;
        let cur = std::mem::replace(&mut wch.cur, Iteration::new());
        wch.cond = Cond::Unknown;
        let agreed = match &wch.reference {
            Some((r, e)) => {
                (r.count, r.path, r.loads, r.crossing.is_some()) == (cur.count, cur.path, cur.loads, cur.crossing.is_some())
                    && e.agrees(&end)
            }
            None => false,
        };
        let had_reference = wch.reference.is_some();
        // re-arming polls are learned from the iteration that disagrees with the one before it
        // (a poll's own), and verified at the next agreement ([the module doc](self))
        if !agreed {
            if let Some((r, e)) = &wch.reference {
                match learn_rearm(r, e, &cur, &wch.polls) {
                    Learned::Keep => {}
                    Learned::Forget(why) => {
                        wch.polls.clear();
                        wch.ledger.rearms_unlearned[why as usize] += 1;
                    }
                    Learned::Polls(new) => {
                        for k in new {
                            wch.ledger.rearms += 1;
                            match wch.polls.iter_mut().find(|p| p.cell == k.cell) {
                                Some(p) => *p = k,
                                None => wch.polls.push(k),
                            }
                        }
                    }
                }
            }
        } else if wch.polls.iter().any(|k| !k.verified) {
            let srcs = &wch.srcs;
            let before = wch.polls.len();
            wch.polls.retain_mut(|k| {
                if k.verified {
                    return true;
                }
                let (count, path, end0) = &k.before;
                k.verified = (*count, *path) == (cur.count, cur.path) && end0.agrees_but(&end, |r| k.restamped(srcs[r]));
                k.verified
            });
            wch.ledger.rearms_refused += (before - wch.polls.len()) as u64;
        }
        // the deadline: the iteration's nearest change, or past the verified re-arming polls it
        // passes, its other compares' and the passed polls' bounds' nearest
        let past = match (agreed, cur.crossing) {
            (true, Some(d)) if !cur.cmps_over && !wch.polls.is_empty() => past_polls(&wch.polls, &cur, cur.tb_anchor.saturating_add(d)),
            _ => None,
        };
        // the next iteration reads this one's time-base values as stale
        for t in wch.tags.iter_mut() {
            if matches!(*t, Tag::Tb | Tag::TbOther) {
                *t = Tag::Stale;
            }
        }
        let crossing = cur.crossing;
        let tb_anchor = cur.tb_anchor;
        let (stamps, nstamps) = (cur.stamps, cur.nstamps);
        wch.reference = Some((cur, end));
        if !agreed {
            if had_reference {
                if wch.served_here > 0 {
                    wch.ledger.ended[Abandon::Mismatch as usize] += 1;
                } else {
                    wch.ledger.abandoned[Abandon::Mismatch as usize] += 1;
                }
                wch.served_here = 0;
            }
            return None;
        }
        let Some(d) = crossing else {
            wch.ledger.halted += 1;
            wch.ledger.halted_at.get_or_insert(wch.anchor);
            wch.state = State::Watching;
            wch.reference = None;
            wch.served_here = 0;
            return None;
        };
        if wch.served_here == 0 {
            wch.ledger.confirmed += 1;
        }
        wch.served_here += 1;
        wch.ledger.served += 1;
        let anchor = wch.anchor;
        wch.ledger.note_anchor(anchor);
        let mut deadline = tb_anchor.saturating_add(d);
        if let Some((p, n)) = past.filter(|&(p, _)| p > deadline) {
            deadline = p;
            wch.ledger.past_polls += 1;
            if n >= 2 {
                wch.ledger.past_polls_two += 1;
            }
        }
        if nstamps > 0 {
            wch.owed = Some((self.clock.tb(self.steps), stamps, nstamps));
        }
        Some(deadline)
    }

    /// Before anything runs after a service: every time stamp the served iteration stored is
    /// moved on by the ticks the service added, as if the loop had gone on storing it until
    /// now (each stamp is the time base plus a constant, stored to the same place every
    /// iteration, and nothing in the loop reads it back).
    pub(crate) fn watch_resume(&mut self) {
        let Some((tb0, stamps, n)) = self.watch.owed.take() else { return };
        let d = self.tb().wrapping_sub(tb0);
        if d == 0 || d >> 63 != 0 {
            return;
        }
        let pc = self.regs.pc;
        for &(ea, size) in &stamps[..n] {
            let ok = match self.load(pc, ea, size as u32) {
                Ok(v) => self.store(pc, ea, size as u32, v.wrapping_add(d)).is_ok(),
                Err(_) => false,
            };
            if ok {
                self.watch.ledger.stamps_moved += 1;
            } else {
                self.watch.ledger.stamps_failed += 1;
            }
        }
    }

    /// The processor is returning to the machine with `exit` (anything but a service): the
    /// machine may change what the loop polls, so a recording starts again.
    pub(crate) fn watch_leave(&mut self, exit: &crate::trap::Exit) {
        if self.watch.recording() {
            let why = match exit {
                crate::trap::Exit::Trapped(crate::trap::Trap::DirectStore { .. }) => Abandon::Io,
                _ => Abandon::Machine,
            };
            self.watch.abandon(why);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::msr;
    use crate::trap::{Exit, Trap};

    const LD_R4_R30: u32 = 0xE89E_0000; // ld r4,0(r30)
    const MFTB_R5: u32 = 0x7CAC_42E6; // mftb r5
    const CMPLD_R5_R4: u32 = 0x7C25_2040; // cmpld r5,r4
    const NOP: u32 = 0x6000_0000;
    const ATTN: u32 = crate::cpu::ATTN;

    /// `words` at 0x1000, the deadline word at 0x2000 (r30), recognition on.
    fn cpu(words: &[u32], deadline: u64) -> Cpu {
        let mut c = Cpu::new(0x10000);
        for (i, w) in words.iter().enumerate() {
            c.mem.write_u32(0x1000 + 4 * i as u64, *w).unwrap();
        }
        c.mem.write_u64(0x2000, deadline).unwrap();
        c.regs.pc = 0x1000;
        c.regs.msr = msr::TAG | msr::SF;
        c.regs.gpr[30] = 0x2000;
        c.host.delivers_ext = true;
        c.host.delivers_dec = true;
        c.watch.mode = IdleRecognition::HintSpin;
        c
    }

    #[test]
    fn a_change_comes_when_the_value_reaches_the_bound_or_wraps() {
        assert_eq!(next_change(9, 1000, 64, false), Some(991));
        assert_eq!(next_change(1000, 1000, 64, false), Some(1));
        assert_eq!(next_change(5, 3, 64, false), Some(u64::MAX - 4), "past it: only the wrap");
        assert_eq!(next_change(u64::MAX - 1, 3, 64, false), Some(2), "the wrap first");
        assert_eq!(next_change(0x7FFF_FFFF_FFFF_FFFE, 5, 64, true), Some(2), "the signed order wraps at the sign");
        assert_eq!(next_change(0xFFFF_FFFF_0000_0010, 0x20, 32, false), Some(0x10), "a word compare");
    }

    /// The deadline loop: ld the deadline, mftb, cmpld, bge out, b back.
    #[test]
    fn the_deadline_loop_is_served_at_the_crossing_and_ends_at_the_exit_hint() {
        let mut c = cpu(&[HINT_LOW, LD_R4_R30, MFTB_R5, CMPLD_R5_R4, 0x4080_000C, 0x4BFF_FFEC, NOP, HINT_NORMAL, ATTN], 1000);
        match c.run(10_000) {
            Exit::Idle { pc, deadline } => {
                assert_eq!(pc, 0x1000);
                // the second iteration's anchor ran at tb 7, its mftb at 9: 991 ticks to 1000
                assert_eq!(deadline, 998);
            }
            o => panic!("{o:?}"),
        }
        assert_eq!(c.steps, 12, "the anchor's hint has not executed");
        assert_eq!(c.watch.ledger.confirmed, 1);
        // the machine serves: the time base at the anchor becomes the deadline
        c.clock.tb_skip = 998 - 13;
        match c.run(10_000) {
            Exit::Trapped(Trap::Attn { pc }) => assert_eq!(pc, 0x1020),
            o => panic!("{o:?}"),
        }
        assert_eq!(c.regs.gpr[5], 1000, "the first mftb after the service reads the deadline");
        assert_eq!(c.watch.ledger.served, 1);
        assert_eq!(c.watch.ledger.ended[Abandon::ExitHint as usize], 1);
    }

    #[test]
    fn a_store_with_update_in_the_cycle_is_never_served() {
        let stdu_r4 = 0xF89E_0009; // stdu r4,8(r30)
        let mut c = cpu(&[HINT_LOW, LD_R4_R30, stdu_r4, MFTB_R5, CMPLD_R5_R4, 0x4080_000C, 0x4BFF_FFE8, NOP, HINT_NORMAL, ATTN], 1000);
        c.regs.gpr[30] = 0x2000;
        assert!(!matches!(c.run(10_000), Exit::Idle { .. }));
        assert_eq!(c.watch.ledger.served, 0);
        assert!(c.watch.ledger.abandoned[Abandon::Store as usize] > 0);
    }

    #[test]
    fn a_clean_store_is_idempotent_and_served() {
        let std_r4 = 0xF89E_0008; // std r4,8(r30): the deadline, copied
        let mut c = cpu(&[HINT_LOW, LD_R4_R30, std_r4, MFTB_R5, CMPLD_R5_R4, 0x4080_000C, 0x4BFF_FFE8, NOP, HINT_NORMAL, ATTN], 1000);
        assert!(matches!(c.run(10_000), Exit::Idle { .. }));
    }

    /// The loop stores the time base plus nothing at 0x2010 every iteration: served, and the
    /// stamp moved on by the service's ticks before anything else runs.
    #[test]
    fn a_time_stamp_is_moved_on_by_the_service() {
        let std_r5 = 0xF8BE_0010; // std r5,16(r30)
        let mut c = cpu(&[HINT_LOW, LD_R4_R30, MFTB_R5, std_r5, CMPLD_R5_R4, 0x4080_000C, 0x4BFF_FFE8, NOP, HINT_NORMAL, ATTN], 1000);
        let Exit::Idle { deadline, .. } = c.run(10_000) else { panic!("not served") };
        let v0 = c.mem.read_u64(0x2010).unwrap();
        assert_eq!(v0, deadline - 988, "the stamp is the second iteration's mftb");
        let skip = deadline - (c.steps + 1);
        c.clock.tb_skip = skip;
        c.run(1);
        assert_eq!(c.mem.read_u64(0x2010).unwrap(), v0 + skip);
        assert_eq!(c.watch.ledger.stamps_moved, 1);
        assert!(matches!(c.run(10_000), Exit::Trapped(Trap::Attn { .. })));
    }

    #[test]
    fn a_counted_loop_never_agrees() {
        // addi r9,r9,1 ; cmpldi r9,1000 ; blt back
        let mut c = cpu(&[HINT_LOW, 0x3929_0001, 0x2829_03E8, 0x4180_FFF4, ATTN], 0);
        assert!(matches!(c.run(10_000), Exit::Trapped(Trap::Attn { .. })));
        assert_eq!(c.watch.ledger.served, 0);
        assert!(c.watch.ledger.abandoned[Abandon::Mismatch as usize] > 900);
    }

    #[test]
    fn a_time_free_spin_is_halted_not_idle() {
        // ld r4,0(r30) ; cmpdi r4,0 ; beq back
        let mut c = cpu(&[HINT_LOW, LD_R4_R30, 0x2C24_0000, 0x4182_FFF4, ATTN], 0);
        assert!(matches!(c.run(10_000), Exit::Done));
        assert_eq!(c.watch.ledger.served, 0);
        assert!(c.watch.ledger.halted > 100);
        assert_eq!(c.watch.ledger.halted_at, Some(0x1000));
    }

    #[test]
    fn an_earlier_iterations_time_base_is_not_an_input() {
        // cmpld r5,r4 (r5 from the last iteration) ; mftb r5 ; b back
        let mut c = cpu(&[HINT_LOW, CMPLD_R5_R4, MFTB_R5, 0x4BFF_FFF4], 1000);
        assert!(matches!(c.run(1000), Exit::Done));
        assert_eq!(c.watch.ledger.served, 0);
        assert!(c.watch.ledger.abandoned[Abandon::StaleTb as usize] > 100);
    }

    #[test]
    fn off_changes_nothing() {
        let mut c = cpu(&[HINT_LOW, LD_R4_R30, MFTB_R5, CMPLD_R5_R4, 0x4080_000C, 0x4BFF_FFEC, NOP, HINT_NORMAL, ATTN], 1000);
        c.watch.mode = IdleRecognition::Off;
        assert!(matches!(c.run(10_000), Exit::Trapped(Trap::Attn { .. })));
        assert_eq!(c.watch.ledger.recordings, 0);
    }

    /// Serve `c`'s loop like the machine: each service raises the time base to its deadline.
    /// The deadlines asked for, in time-base ticks past the time base at the request, until the
    /// loop leaves (the attn after its exit hint) or `max` services.
    fn serve_until_exit(c: &mut Cpu, max: usize) -> Vec<u64> {
        serve_until_exit_at(c, max).iter().map(|&(now, deadline)| deadline.saturating_sub(now)).collect()
    }

    /// [`serve_until_exit`], each service as `(time base at the request, deadline asked)`.
    fn serve_until_exit_at(c: &mut Cpu, max: usize) -> Vec<(u64, u64)> {
        let mut asked = Vec::new();
        for _ in 0..max {
            match c.run(100_000) {
                Exit::Idle { deadline, .. } => {
                    let now = c.tb();
                    asked.push((now, deadline));
                    if deadline > now {
                        c.clock.tb_skip += deadline - now;
                    }
                }
                Exit::Trapped(Trap::Attn { .. }) => return asked,
                o => panic!("{o:?}"),
            }
        }
        panic!("the loop never left: {} services", asked.len());
    }

    /// A poll every 100 ticks (`[r30+8]`, the stamp, plus `[r30+16]`, the period: the poll
    /// stores the time base into the stamp) in front of the loop's real deadline `[r30]`: once
    /// the poll's iteration is learned and the iteration after it is the one before it, a
    /// service passes the polls to the real deadline.
    #[test]
    fn a_re_arming_poll_is_passed_to_the_real_deadline() {
        let words = [
            HINT_LOW,
            LD_R4_R30 | 8, // ld r4,8(r30): the stamp
            0xE8DE_0010,   // ld r6,16(r30): the period
            0x7C84_3214,   // add r4,r4,r6
            MFTB_R5,
            CMPLD_R5_R4,
            0x4180_0008, // blt: not yet
            0xF8BE_0008, // std r5,8(r30): the poll restamps
            0xE8FE_0000, // ld r7,0(r30): the real deadline
            0x7C25_3840, // cmpld r5,r7
            0x4080_0008, // bge out
            0x4BFF_FFD4, // b back to the hint
            HINT_NORMAL,
            ATTN,
        ];
        let mut c = cpu(&words, 1_000_000);
        c.mem.write_u64(0x2010, 100).unwrap();
        let asked = serve_until_exit(&mut c, 10_000);
        assert!(c.watch.ledger.rearms >= 1 && c.watch.ledger.past_polls >= 1, "{:?}", c.watch.ledger);
        assert!(asked.iter().any(|&t| t > 900_000), "a service passed the polls: {asked:?}");
        assert!(asked.len() < 20, "a handful of services, not one per poll: {}", asked.len());
        assert!(c.tb() >= 1_000_000, "the loop left at its real deadline, not before");
    }

    /// The same poll counting its polls in memory: its iteration changes something the
    /// iteration before it never stores, so it is never passed -- one service per poll.
    #[test]
    fn a_poll_that_counts_is_never_passed() {
        let words = [
            HINT_LOW,
            LD_R4_R30 | 8,
            0xE8DE_0010,
            0x7C84_3214,
            MFTB_R5,
            CMPLD_R5_R4,
            0x4180_0014, // blt past the poll's work
            0xF8BE_0008, // std r5,8(r30)
            0xE91E_0018, // ld r8,24(r30)
            0x3908_0001, // addi r8,r8,1
            0xF91E_0018, // std r8,24(r30): the count
            0xE8FE_0000, // ld r7,0(r30)
            0x7C25_3840, // cmpld r5,r7
            0x4080_0008, // bge out
            0x4BFF_FFC8, // b back to the hint
            HINT_NORMAL,
            ATTN,
        ];
        let mut c = cpu(&words, 20_000);
        c.mem.write_u64(0x2010, 100).unwrap();
        let asked = serve_until_exit(&mut c, 10_000);
        assert_eq!(c.watch.ledger.rearms, 0);
        assert_eq!(c.watch.ledger.past_polls, 0);
        assert!(asked.iter().all(|&t| t <= 100), "never past a poll: {:?}", asked.iter().max());
        let polls = c.mem.read_u64(0x2018).unwrap();
        assert!(polls >= 150, "every poll ran: {polls}");
    }

    /// Two polls: a fast one every 100 ticks (`[r30+8]` + `[r30+16]`) and a slow one every
    /// 1000 (`[r30+24]` + `[r30+32]`), compared every iteration; only the slow one's iteration
    /// compares the loop's real deadline `[r30]`, and it comes with the fast one's stamp overdue
    /// too, so it restamps both.  Both are learned, a service passes both, and it stops at the
    /// real deadline the slow poll gates, never past it.
    #[test]
    fn two_re_arming_polls_are_passed_to_the_real_deadline_the_slow_one_gates() {
        let words = [
            HINT_LOW,
            LD_R4_R30 | 8, // ld r4,8(r30): the fast stamp
            0xE8DE_0010,   // ld r6,16(r30): its period
            0x7C84_3214,   // add r4,r4,r6
            MFTB_R5,
            CMPLD_R5_R4,
            0x4180_0008, // blt: not yet
            0xF8BE_0008, // std r5,8(r30): the fast poll restamps
            0xE91E_0018, // ld r8,24(r30): the slow stamp
            0xE93E_0020, // ld r9,32(r30): its period
            0x7D08_4A14, // add r8,r8,r9
            0x7C25_4040, // cmpld r5,r8
            0x4180_FFD0, // blt back to the hint: not yet
            0xF8BE_0018, // std r5,24(r30): the slow poll restamps
            0xE8FE_0000, // ld r7,0(r30): the real deadline
            0x7C25_3840, // cmpld r5,r7
            0x4080_0008, // bge out
            0x4BFF_FFBC, // b back to the hint
            HINT_NORMAL,
            ATTN,
        ];
        let deadline = 1_000_000;
        let mut c = cpu(&words, deadline);
        c.mem.write_u64(0x2010, 100).unwrap();
        c.mem.write_u64(0x2020, 1000).unwrap();
        let asked = serve_until_exit_at(&mut c, 10_000);
        let l = &c.watch.ledger;
        assert!(l.rearms >= 2 && l.past_polls_two >= 1, "both polls learned and passed: {l:?}");
        // the first slow poll leaves r7 (the deadline) where the iteration before it had never
        // loaded it: both polls it taught are refused once, and learned at the next
        assert!(l.rearms_refused <= 2, "{l:?}");
        assert!(asked.iter().all(|&(_, d)| d <= deadline), "never past the real deadline: {asked:?}");
        assert!(asked.iter().any(|&(_, d)| d + 20 >= deadline), "a service reached the real deadline: {asked:?}");
        assert!(asked.len() < 10, "a handful of services, not one per poll: {asked:?}");
        assert!(c.tb() >= deadline, "the loop left at its real deadline, not before");
    }

    /// The same two polls, the slow one counting its polls in memory: its iteration is never
    /// learned and forgets the fast one too, so no service goes past the slow poll's crossing,
    /// and every slow poll runs.
    #[test]
    fn a_slow_poll_that_counts_is_never_passed() {
        let words = [
            HINT_LOW,
            LD_R4_R30 | 8,
            0xE8DE_0010,
            0x7C84_3214,
            MFTB_R5,
            CMPLD_R5_R4,
            0x4180_0008,
            0xF8BE_0008,
            0xE91E_0018,
            0xE93E_0020,
            0x7D08_4A14,
            0x7C25_4040,
            0x4180_FFD0, // blt back to the hint
            0xF8BE_0018, // std r5,24(r30)
            0xE95E_0028, // ld r10,40(r30)
            0x394A_0001, // addi r10,r10,1
            0xF95E_0028, // std r10,40(r30): the count
            0xE8FE_0000,
            0x7C25_3840,
            0x4080_0008, // bge out
            0x4BFF_FFB0, // b back to the hint
            HINT_NORMAL,
            ATTN,
        ];
        let mut c = cpu(&words, 20_000);
        c.mem.write_u64(0x2010, 100).unwrap();
        c.mem.write_u64(0x2020, 1000).unwrap();
        let asked = serve_until_exit(&mut c, 10_000);
        let l = &c.watch.ledger;
        assert_eq!(l.past_polls_two, 0);
        assert!(l.past_polls >= 1, "the fast poll is still passed: {l:?}");
        assert!(l.rearms_unlearned[Unlearned::CleanStore as usize] >= 1, "{l:?}");
        assert!(asked.iter().all(|&t| t <= 1000), "never past the slow poll: {:?}", asked.iter().max());
        let polls = c.mem.read_u64(0x2028).unwrap();
        assert!(polls >= 18, "every slow poll ran: {polls}");
    }

    /// Three polls (100, 1000 and 3000 ticks): the third new stamp finds the polls kept full and
    /// forgets them, so no service goes past the slowest poll's crossing.
    #[test]
    fn a_third_poll_forgets_the_polls() {
        let words = [
            HINT_LOW,
            LD_R4_R30 | 8,
            0xE8DE_0010,
            0x7C84_3214,
            MFTB_R5,
            CMPLD_R5_R4,
            0x4180_0008,
            0xF8BE_0008, // std r5,8(r30)
            0xE91E_0018,
            0xE93E_0020,
            0x7D08_4A14,
            0x7C25_4040,
            0x4180_0008, // blt past the restamp
            0xF8BE_0018, // std r5,24(r30)
            0xE95E_0028, // ld r10,40(r30): the third stamp
            0xE97E_0030, // ld r11,48(r30): its period
            0x7D4A_5A14, // add r10,r10,r11
            0x7C25_5040, // cmpld r5,r10
            0x4180_0008, // blt past the restamp
            0xF8BE_0028, // std r5,40(r30)
            0xE8FE_0000,
            0x7C25_3840,
            0x4080_0008, // bge out
            0x4BFF_FFA4, // b back to the hint
            HINT_NORMAL,
            ATTN,
        ];
        let mut c = cpu(&words, 30_000);
        c.mem.write_u64(0x2010, 100).unwrap();
        c.mem.write_u64(0x2020, 1000).unwrap();
        c.mem.write_u64(0x2030, 3000).unwrap();
        let asked = serve_until_exit(&mut c, 10_000);
        let l = &c.watch.ledger;
        assert!(l.rearms_unlearned[Unlearned::Full as usize] >= 1, "{l:?}");
        assert!(l.past_polls >= 1, "{l:?}");
        assert!(asked.iter().all(|&t| t <= 3000), "never past the third poll: {:?}", asked.iter().max());
    }

    /// The loop stores the nearer of its deadline `[r30]` and the time base plus a period
    /// (`[r30+32]`) by a select on the compare of the two: the time base's operand while the
    /// deadline is further (a time stamp, moved on by a service), the deadline's after the
    /// compare's crossing (a clean store).  The service stops at that crossing, where the choice
    /// flips, and the loop then runs to its deadline.
    #[test]
    fn a_select_by_a_crossing_takes_the_chosen_operands_tag_and_flips_at_the_crossing() {
        let words = [
            HINT_LOW,
            0xE8FE_0000, // ld r7,0(r30): the deadline
            MFTB_R5,
            0xE93E_0020, // ld r9,32(r30): the period
            0x7D25_4A14, // add r9,r5,r9
            0x7C27_4840, // cmpld r7,r9
            0x78E9_4A1E, // selltrr r9,r7,r9: the nearer
            0xF93E_0018, // std r9,24(r30)
            0x7C25_3840, // cmpld r5,r7
            0x4080_0008, // bge out
            0x4BFF_FFD8, // b back to the hint
            HINT_NORMAL,
            ATTN,
        ];
        let (deadline, period) = (100_000, 10_000);
        let mut c = cpu(&words, deadline);
        c.mem.write_u64(0x2020, period).unwrap();
        let asked = serve_until_exit_at(&mut c, 1000);
        let l = &c.watch.ledger;
        let first = asked[0].1;
        assert!(first <= deadline - period && first + 10 >= deadline - period, "served to the select's crossing: {asked:?}");
        assert!(l.selects_tb >= 1 && l.selects_clean >= 1, "both choices: {l:?}");
        assert!(l.stamps_moved >= 1, "the time base's choice was a time stamp: {l:?}");
        assert!(asked.iter().all(|&(_, d)| d <= deadline), "{asked:?}");
        assert!(asked.len() < 10, "{asked:?}");
        assert_eq!(c.mem.read_u64(0x2018).unwrap(), deadline, "the deadline's choice, a clean store");
        assert!(c.tb() >= deadline);
    }

    /// A select of a time-base operand by a condition that may change during a service -- set
    /// by a compare of two time-base values, or a carry -- is `TbOther`: its store abandons.
    #[test]
    fn a_select_by_anything_but_a_crossing_or_a_fixed_compare_is_not_a_stamp() {
        let by_two_tb = [
            HINT_LOW,
            0xE93E_0020, // ld r9,32(r30)
            0xE8FE_0000, // ld r7,0(r30)
            MFTB_R5,
            0x7CCC_42E6, // mftb r6
            0x7C25_3040, // cmpld r5,r6: two time-base values
            0x7D25_4A14, // add r9,r5,r9
            0x78E9_4A1E, // selltrr r9,r7,r9
            0xF93E_0018, // std r9,24(r30)
            0x7C25_3840,
            0x4080_0008,
            0x4BFF_FFD4,
            HINT_NORMAL,
            ATTN,
        ];
        let by_carry = [
            HINT_LOW,
            0xE8FE_0000,
            MFTB_R5,
            0xE93E_0020,
            0x7D25_4A14,
            0x7C27_4840, // cmpld r7,r9: a crossing, but the select reads the carry
            0x78E9_491E, // selcarr r9,r7,r9
            0xF93E_0018,
            0x7C25_3840,
            0x4080_0008,
            0x4BFF_FFD8,
            HINT_NORMAL,
            ATTN,
        ];
        for words in [&by_two_tb[..], &by_carry[..]] {
            let mut c = cpu(words, 1 << 40);
            c.mem.write_u64(0x2020, 10_000).unwrap();
            assert!(matches!(c.run(10_000), Exit::Done));
            let l = &c.watch.ledger;
            assert_eq!(l.served, 0);
            assert_eq!(l.selects_tb + l.selects_clean, 0);
            assert!(l.abandoned[Abandon::TbUse as usize] > 100, "{l:?}");
        }
    }
}
