//! The bus, the bus unit, and the request lifecycle.
//!
//! A [`SpdBus`] carries [`Iop`]s (bus units); an IOP hosts controllers ([`Ioa`])
//! and owns its IPCF connections, its IOMMU windows and its interrupt-stack ring.
//!
//! A request moves `armed → outstanding → completed` as explicit transitions.
//! Three validity tests on the message -- a zero request id, the
//! `0x1000`/`0x4000` flag bits, an unreadable RRCB -- end it as named
//! [`Decline`]s.
//!
//! ```text
//! Doorbell --decode--> validity --> Armed --> Outstanding --> Completed
//!                         |                       |
//!                         |   re-ring while Outstanding -> Decline
//!                         |   doorbell for a Completed id -> a NEW request
//!                         v
//!                   Decline / Halt (policy 2 and 4)
//! ```

use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::access::{AccessLedger, UnhandledAccess, Unhandled};
use crate::declared::{Declared, STATUS_COMPLETED, STATUS_NACK, STATUS_OPEN};
use crate::ioa::{Command, Completion, Ioa, InboundRecord, Outcome, Reply, Taken};
use crate::iommu::{IoAddress, Iommu, PAGE_LEN};
use crate::ipcf::{self, Connections, ServiceSelector};
use crate::mem::{GuestMemory, Real};
use crate::ring::{self, DirectSelectStatus, OpEnd, Ring};
use crate::spunit::{CeMessageBytes, ServiceProcessorUnit, SpStorageRead, SpUnit};
use crate::rrcb::{desc_type, DataIn, Pieces, Rrcb, RrcbError};
use crate::sink::{Decline, Event, Halt, Outbox, Provenance, Scheduler};
use crate::wire::{self, Addressee, BusUnit, DirectSelect, Doorbell, Form, IplMessage, Refusal, VioAddress};

/// The version of the state [`SpdBus::save_state`] writes by default (the machine's `BUS_`
/// section): 2 since each IOP's queued inbound records say which are refused ones sent again,
/// and its answers to maintenance messages held for their completions are kept; 3 since each
/// answered request's extended-status address is kept until its op-end posts; 4 since a
/// display that does Text Assist keeps its text screen and tables
/// ([`TEXT_ASSIST_STATE_VERSION`]); 5 since each IOP of its own beside the IOP ([`CardIop`])
/// keeps the unit the system gave it and whether it is enabled and loaded, and the requests
/// rung to it the unit their op-ends carry.  Version 1 is the same without that flag and
/// without those answers, 2 without the addresses, 3 without the text screens and 4 without the
/// cards; [`SpdBus::load_state`] reads them as none sent again, none held, none named, no
/// display in WP mode and the cards as declared (not given a unit, not loaded).  Each
/// controller's state is written and read at the bus's version ([`Writer::with_layout`]).
/// 6 since a held command's DATA-IN buffer is kept as the pieces of real storage it occupies
/// (a buffer whose I/O pages are not contiguous in real storage is more than one); before 6
/// each buffer is one (address, length), read as a buffer of one piece.
pub const STATE_VERSION: u16 = 6;
/// Every version of the state [`SpdBus::load_state`] reads: [`STATE_VERSION`] and each before it.
pub const STATE_VERSIONS_READ: &[u16] = &[1, 2, 3, 4, 5, STATE_VERSION];
/// The first bus state version a 5250 display's state carries its Text Assist screen in.
pub use solstice_devices::display5250::TEXT_ASSIST_STATE_VERSION;

/// DECLARED: the interrupt source class for an ordinary SPD-bus completion.
/// Within that class the system registers a bus at key `bus << 4`: bus 1 at
/// key 0x10.
/// Where in an answered record's page the guest stores the 16-byte extended status: the
/// page's last 16 bytes.  The header's `+0x14` names the address ([`ANSWER_EXT_ADDR_AT`]),
/// so the place is the unit's to choose; the page's end keeps it clear of the buffer and
/// the reply area.
pub const ANSWER_EXT_AT: Declared<u32> = Declared::new(
    0xff0,
    "declared — the extended status of an answer goes in the record's page's last 16 bytes; the header's +0x14 names it, so the place is the unit's to choose",
);
/// Where in an answered record's page its reply area starts: the buffer the controller
/// composed must end before it.
pub const ANSWER_REPLY_AT: Declared<u32> = Declared::new(
    0x800,
    "declared — the reply area of an answered record starts at +0x800 of its page; its descriptor names it, so the place is the unit's to choose",
);
/// The buffer header's `+0x0c`: the exchange id the guest's response echoes (wire `+4`).
pub const ANSWER_ID_AT: usize = 0x0c;
/// The buffer header's `+0x14`: the I/O address of the extended status -- the same field a
/// request the system sends names its own by ([`crate::rrcb::OFF_EXT_STATUS`]).
pub const ANSWER_EXT_ADDR_AT: usize = 0x14;

/// Byte 0 of an out-of-line data descriptor in an inbound record's buffer: the descriptor a
/// record's spill ([`InboundRecord::spill`]) is named by, one per page it fills.
pub const OUT_OF_LINE_DATA: Declared<u8> = Declared::new(
    0x68,
    "required — a descriptor's byte 0 is its type in bits 0-2 (3: data from the IOP) and its form in bits 3-4 (1: out of line, at the I/O address +4 through ONE translation entry, so it never crosses a 4 KB page); data a unit sends out of line is named {0x68, 0, u16 length, u32 I/O address}, one descriptor per page of the storage the system gave",
);
/// Byte 0 of an in-line data descriptor in an inbound record's buffer: `{0x70, 0, u16
/// length}` and the data after it, the next descriptor at the length plus 4 rounded up to 8.
pub const IN_LINE_DATA: Declared<u8> = Declared::new(
    0x70,
    "required — a descriptor's byte 0 is its type in bits 0-2 (3: data from the IOP) and its form in bits 3-4 (2: in line, the data after the 4-byte descriptor, the next one at the length plus 4 rounded up to 8); the system gathers a record's data descriptors in order, in line or out of line alike",
);
/// The most an inbound record's first page holds: the header, the records in line and the
/// out-of-line descriptors end short of the page's end.  A record whose buffer would reach
/// it has its trailing in-line data moved out of line ([`move_out_of_line`]).
pub const IN_LINE_MAX: Declared<usize> = Declared::new(
    PAGE_LEN - 8,
    "required — the most an inbound record's in-line message may fill of its page: a message of the whole 0x1000 bytes halts the system, one of 0xff8 is taken, and every in-line length is a multiple of 8; data out of line in whole 4 KB pages is taken, so it is the in-line message that must end short of its page, not the data",
);
/// The inbound buffer's header: its descriptors start after it.
const BUFFER_HEADER_LEN: usize = 0x18;
/// Where in a record's message (`msgdata`) its buffer length sits: the bus sets it for a
/// record whose out-of-line descriptors it appended.
pub const MLEN_AT: usize = 1;
/// How many of the service processor's DMAs are traced with their bytes.
const SP_DMA_SHOWN: u64 = 8;
/// How many records released early -- dropped by their connection's close, or ended by an
/// error completion -- are remembered, so a late response or refusal naming one is not taken
/// as another's.
const CLOSED_IDS: usize = 64;

/// A record posted with a buffer and not yet taken.
#[derive(Debug, Clone)]
struct PostedRecord {
    /// The controller that composed it.
    owner: usize,
    conn: u32,
    /// Its pages: where the first was written (the header, the records in line and one
    /// out-of-line data descriptor per further page), how long that is, and every page's
    /// index, the first first.  A record without spill has one.
    base: Real,
    len: usize,
    pages: Vec<u32>,
    /// For a record the system answers: its exchange id and the reply area's length.
    exchange: Option<(u32, usize)>,
    /// The id its header's +0x0c names it by (0: the controller wrote the word itself).
    id: u32,
    /// Its post number ([`Counters::inbound`]).
    seq: u64,
    /// The record, to send again if the system refuses it.
    record: InboundRecord,
}

pub const XIRR_CLASS: Declared<u32> = Declared::new(
    0x0010_0000,
    "declared — the SPD-bus interrupt source class",
);

/// The most DATA-OUT one command may gather.  A guard against a malformed
/// descriptor list, NOT a protocol limit: a type-B IPL writes 512 sectors in one
/// `0x2001` (0x41000 bytes).  4 MiB is beyond any TCE window the guest programs
/// (0x80 pages = 512 KiB), so only garbage reaches it; a truncation is still
/// reported, never silent (`rrcb.rs`).
pub const DATA_OUT_CAP: usize = 0x40_0000;

/// How many guest instructions an ordinary command takes before its op-end.
/// A pacing choice, not a protocol fact.
pub const DEFAULT_LATENCY: u64 = 6000;
/// How often to look again when the ring slot was busy.
pub const DEFAULT_POLL: u64 = 512;
/// How many guest instructions before the flow-control completion.
///
/// Not a tuning matter: the guest's completion of one message promotes the next
/// and rings ITS doorbell before it has marked the consumed slot free and
/// advanced the cursor, so an answer in the instruction that rang
/// the doorbell finds the slot still holding the record it is replacing.  A real
/// IOP has a service time; this is it.
pub const DEFAULT_SUOPC_LATENCY: u64 = 2000;

/// How long, in guest steps, a unit with every inbound page out with the guest waits
/// before looking for one again.  The guest's response to a record releases its page and
/// ends the wait at once, so this is only the look of last resort: a pacing choice, not a
/// protocol fact.  Meanwhile the records wait in the unit's queue and a controller's own
/// bound on it ([`Ioa::inbound_queued`]) holds the rest where they came from.
pub const INBOUND_PAGE_WAIT: u64 = 1_000_000;

/// How much of a page taken by scanning is kept to know it is still the unit's.
const MARK_LEN: usize = 0x40;

/// Records waiting this many guest steps with none posted is a stall, traced once with the
/// unit's whole inbound state.
pub const INBOUND_STALL: u64 = 200_000_000;

/// What the unit asks for in one storage request ([`wire::STORAGE_REQUEST`]): fifteen
/// pages, the most a request's 16-bit size holds, each one buffer.
pub const STORAGE_ASK: u16 = 0xf000;
/// The most pages the unit asks the system for, over all its requests.
pub const STORAGE_PAGES_MAX: usize = 60;
/// How long, in guest steps, the unit waits for the system's answer to a storage request
/// before it takes pages of its window the old way (see [`Iop::storage`]).  The first request
/// goes ahead of the console's +RSP(ACTLU), the unit's first inbound record; how the supported
/// IPLs answer it is recorded in docs/architecture.md, "The bus".
pub const STORAGE_ANSWER_WAIT: u64 = 50_000_000;

/// How the unit gets the pages it writes inbound buffers into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    /// It asks the system for storage ([`wire::STORAGE_REQUEST`]) and writes only into the
    /// pages the system gives.  `asked` = the step of a request not yet answered.
    Asking { asked: Option<u64>, more: bool },
    /// The system gave none (refused, or never answered): the unit takes pages of its window
    /// whose head reads unused ([`Iommu::inbound_page`]), which the system does not know are
    /// the unit's.
    Scanning,
}

/// The key the hardware keys an outstanding request by: the RRCB it arrived in,
/// the command, and the id.  The id ALONE is a recycled resource and cannot be
/// the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestKey {
    pub rrcb: u64,
    pub command: u16,
    pub id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Open,
    Close,
    Command,
}

/// Store `bytes` at the I/O address `at` through `iommu`'s window, each 4 KB I/O page through
/// its own translation entry (consecutive I/O pages need not be consecutive in real storage).
fn store_through_window(mem: &mut dyn GuestMemory, iommu: &Iommu, at: IoAddress, bytes: &[u8]) -> Result<(), String> {
    let mut done = 0;
    while done < bytes.len() {
        let here = at.offset(done as u64);
        let n = (PAGE_LEN - here.in_page() as usize).min(bytes.len() - done);
        let real = iommu.resolve(mem, 0, here.token(), None).map_err(|e| e.to_string())?;
        mem.write(real, &bytes[done..done + n]).map_err(|e| format!("{e:?}"))?;
        done += n;
    }
    Ok(())
}

/// What `answer` decided: the kind of exchange, the op-end status, an IPCF
/// connection id to hand back, a station id to hand back, and how long to hold
/// the op-end (`None` = the unit's ordinary latency).
type Decided = (Kind, u32, Option<u32>, Option<u32>, Option<u64>, Option<[u8; ring::REPLY_BLOB_LEN]>);

/// An answer owed.
#[derive(Debug, Clone)]
pub struct Owed {
    pub key: RequestKey,
    pub kind: Kind,
    pub conn: u32,
    pub status: u32,
    pub due: u64,
    pub armed_at: u64,
    pub assign_conn: Option<u32>,
    pub station_id: Option<u32>,
    pub blob: Option<[u8; ring::REPLY_BLOB_LEN]>,
    pub tries: u32,
}

/// How many completions [`Completed`] remembers, per unit.
///
/// A diagnostic window, not a protocol fact: far more than the requests a unit
/// can have in flight at once (one per ring slot), so an id the guest recycles
/// soon after its op-end is still recognised.
pub const COMPLETED_WINDOW: usize = 4096;

/// The step each recently completed request was answered at, kept only to
/// report a recycled id (`recycled id ... answered as a NEW request`).
///
/// Bounded to the last [`COMPLETED_WINDOW`] completions: every op-end adds a
/// key, and the keys of a busy unit almost never repeat, so an unbounded record
/// grows for the whole run.  Dropping a key when it is reused would not bound
/// it, since keys that are never reused are never dropped; a window of the
/// most recent completions does, and still covers the recycling the trace is
/// for.
#[derive(Debug, Default)]
struct Completed {
    /// Each key's latest completion: the step, and the sequence number of its
    /// entry in `order`.
    at: HashMap<RequestKey, (u64, u64)>,
    /// Completion order, oldest first, by sequence number.  A key completed
    /// twice in one step has two entries here, told apart by the number.
    order: VecDeque<(RequestKey, u64)>,
    /// The sequence number the next completion takes.
    next: u64,
}

impl Completed {
    fn insert(&mut self, key: RequestKey, step: u64) {
        let seq = self.next;
        self.next += 1;
        self.at.insert(key, (step, seq));
        self.order.push_back((key, seq));
        if self.order.len() > COMPLETED_WINDOW {
            if let Some((old, seq)) = self.order.pop_front() {
                // A key completed again since keeps its newer entry.
                if self.at.get(&old).map(|&(_, s)| s) == Some(seq) {
                    self.at.remove(&old);
                }
            }
        }
    }

    fn get(&self, key: &RequestKey) -> Option<&u64> {
        self.at.get(key).map(|(step, _)| step)
    }

    fn clear(&mut self) {
        self.at.clear();
        self.order.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.at.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.at.is_empty()
    }
}

/// One bus unit: an IOP, its controllers, its connections, its ring.
pub struct Iop {
    /// The bus it is on.  The register window is addressed by this number.
    pub bus: u8,
    /// Its bus unit number: the system numbers the units it builds from 1, so
    /// the one IOP is unit 1.  `[rec+0x08]` of an OP-END record carries it.
    pub unit: BusUnit,
    /// `[rec+0x08]` of a DEVICE-ORIGINATED record.
    ///
    /// It is not the op-end's unit number: a device-originated record that
    /// names the op-end's unit (1) is never consumed and ends in a transport
    /// failure, and one that carries 0 is taken.  The value is declared.
    pub inbound_unit: Declared<BusUnit>,
    pub ccin: Declared<u32>,
    pub ioas: Vec<Box<dyn Ioa>>,
    pub conns: Connections,
    pub iommu: Iommu,
    pub ring: Ring,
    pub latency: u64,
    pub poll: u64,
    pub suopc_latency: u64,
    /// Flow-control completions owed, oldest first, each by the step it comes due and the
    /// record it is: strict FIFO, one per doorbell.
    suopc_due: Vec<Suopc>,
    owed: Vec<Owed>,
    completed: Completed,
    /// Records composed and not yet taken: the record, its owner, and whether it is one the
    /// system refused and the unit sends again.  A connection's records sent again are queued
    /// ahead of its records never posted.
    inbound: Vec<(InboundRecord, u8, bool)>,
    /// Pages of the IOMMU window whose inbound records the guest has not consumed.
    inbound_pages: Vec<u32>,
    /// Commands answered later, when their controller says ([`Outcome::Pending`]).
    parked: Vec<Parked>,
    /// The parked command `answer` just decided: its controller, ticket and DATA-IN.
    parking: Option<Parking>,
    /// The records posted with a buffer and not yet taken, in order.
    posted: Vec<PostedRecord>,
    /// The ids of records out with the guest released before a response could name them:
    /// dropped by their connection's close, or ended by an error completion (the newest
    /// [`CLOSED_IDS`]).  Their pages are free already.
    closed_ids: Vec<u32>,
    /// The last exchange id given a record that asks for an answer (never 0).
    last_exchange: u32,
    /// Pages this adapter has acquired and may recycle.
    owned_pages: Vec<u32>,
    /// For each: the frame it mapped and the head of what the unit last wrote there.
    owned_marks: Vec<(u32, u64, [u8; MARK_LEN])>,
    /// Every page out with the guest: no page is looked for before this step unless a
    /// response releases one first ([`INBOUND_PAGE_WAIT`]).
    pages_wait: Option<u64>,
    /// Per connection group, the post number ([`Counters::inbound`]) of its last RestartQ, or
    /// `u64::MAX` while one is queued and not yet posted: a refusal of a record posted before
    /// it is the group's state before the restart, not a new queue-full.
    restart_at: HashMap<u8, u64>,
    /// Records the system refused for want of a receive request (queue full), by group, in
    /// the order refused: sent again, in that order, once the group is restarted.
    refused: Vec<(u8, InboundRecord, u8)>,
    /// Connection groups refusing requests: nothing on their connections is posted until
    /// the system says a receive request is free ([`Form::QueueAvailable`]).
    full_groups: Vec<u8>,
    /// The group each connection a refusal named is in.
    conn_group: HashMap<u32, u8>,
    /// Doorbell forms declined so far: the first of each is traced whole.
    forms_declined: Vec<u8>,
    /// Pages the system gave this unit (its storage-list answers), by index.
    given_pages: Vec<u32>,
    /// The step the unit last posted an inbound record, and whether a stall since has been
    /// traced ([`INBOUND_STALL`]).
    last_inbound_post: u64,
    stall_noted: bool,
    /// How the unit gets its pages.
    pub storage: Storage,
    /// The two doorbell words, kept between the first store and the second.
    pending_word0: u64,
    /// The words of a message on the short doorbell ([`wire::reg::DOORBELL_SHORT`]), kept until
    /// the last ([`wire::SHORT_MESSAGE_WORDS`]).  Run state, not saved: the system writes all
    /// five in one routine.
    pending_short: [u64; wire::SHORT_MESSAGE_WORDS],
    /// DMA requests to the service processor taken, for the first few traced whole.
    sp_dmas: u64,
    /// Answers to maintenance messages, oldest first, each with the count of flow-control
    /// completions ([`Counters::suopc`]) that must have posted before it is queued: its own
    /// message's completion first, since the system ignores an answer that comes before it.
    maint_acks: VecDeque<(u64, InboundRecord)>,
    /// Where the unit's own install stands under the hardware environment (the system's
    /// installer over the wire): what it has been asked and whether it has loaded; it begins at
    /// [`IOP_INSTALL_AT_IPL`] when the service processor is put on the bus.  Run state, not
    /// saved: a run resumed from a snapshot starts it over.
    pub install: InstallPhase,
    /// The step of the last thing this unit DID: a register write the guest
    /// made (the doorbell included) or a record it posted into the ring.  The
    /// bus's own busy signal ([`SpdBus::busy`]) is built from it; nothing else
    /// reads it, and no decision inside the bus depends on it.
    last_activity: u64,
    pub counters: Counters,
    /// How many times the IOP's own control connection has been opened: a second open is the
    /// system starting over with the IOP ([`Ioa::reset`]).
    pub control_opens: u32,
    /// Report where each command's DATA-OUT was gathered from and each inbound record posted
    /// ([`Event::Provenance`]): a host debugger's display trace.  Off by default; not state.
    pub provenance: bool,
    /// Where each request answered and not yet posted named its extended status (the RRCB's
    /// `+0x14`): its op-end's reply is stored there too.
    pub ext_status: BTreeMap<RequestKey, IoAddress>,
    /// The IOPs of their own on this bus beside this one ([`CardIop`]).
    pub cards: Vec<CardIop>,
    /// The requests answered and not yet posted that were rung to a [`CardIop`]'s unit: their
    /// op-ends carry that unit, not this IOP's.
    pub card_requests: BTreeMap<RequestKey, BusUnit>,
}

/// An IOP of its own on the bus beside the IOP the load source is behind: a card the system's
/// slot walk finds at card position `card`, gives a unit number ([`DirectSelect::WriteAddress`]),
/// installs (message wrap, GLD, ISL, OLC, BUIP) and then drives over IPCF as any IOP.  Its
/// controllers are those of the bus's [`Iop::ioas`] whose [`Ioa::card`] names `card`; the ring,
/// the TCE window and the pages the system gives are the bus's, shared with that IOP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardIop {
    /// Its card position on the bus (2..14: card 1 is the IOP the load source is behind).
    pub card: u8,
    /// Its type, which its BUIP reports and the system builds its hardware object by.
    pub ccin: Declared<u32>,
    /// The LID its GLD ack names: the load it asks for.
    pub lid: Declared<u32>,
    /// The unit number the system gave it, once it has: its messages are routed by it.
    pub unit: Option<BusUnit>,
    /// The card is enabled ([`DirectSelect::Enable`]); a UnitReset disables it.
    pub enabled: bool,
    /// The unit number its status reports: the one given once it is enabled, 0 before.
    pub reported: Option<BusUnit>,
    /// Where its install stands: it begins unloaded, so the system loads it.
    pub install: InstallPhase,
    /// The load steps (LFS) of its present load so far: the trace names the first and the last.
    /// Run state, not saved.
    pub load_steps: u32,
}

impl CardIop {
    pub fn new(card: u8, ccin: Declared<u32>, lid: Declared<u32>) -> CardIop {
        CardIop { card, ccin, lid, unit: None, enabled: false, reported: None, install: InstallPhase::Walked, load_steps: 0 }
    }
}

/// A command a controller answered [`Outcome::Pending`]: its op-end, not yet owed, and
/// the guest's DATA-IN buffers (each the real storage it occupies), held until the
/// controller completes it.
#[derive(Debug, Clone)]
pub struct Parked {
    pub ioa: usize,
    pub ticket: u64,
    pub owed: Owed,
    pub segs: Vec<Pieces>,
}

/// A command being parked: its controller's index, its ticket, the guest's DATA-IN.
type Parking = (usize, u64, Vec<Pieces>);

/// The `hold` [`SpdBus::answer`] gives a parked command: no due step.
const PARKED: u64 = u64::MAX;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counters {
    pub doorbells: u64,
    pub answered: u64,
    pub posted: u64,
    pub declined: u64,
    pub suopc: u64,
    pub inbound: u64,
    pub taken: u64,
    /// Records the system refused (form `0x82`): for want of a receive request, and sent
    /// again once their group is restarted ...
    pub refused: u64,
    /// ... or for a fault in the record itself, and dropped.
    pub refused_dropped: u64,
    /// Records the system ended with an error completion (form `0xc2`), released then.
    pub error_answers: u64,
    /// Records posted with spill: written into more than one page.
    pub multi_page: u64,
    /// RestartQs sent, each the answer to a queue-available (form `0x0f`).
    pub restarts: u64,
    /// Pages taken by scanning that the guest was found to be using, and given up.
    pub pages_given_up: u64,
    /// The longest gap, in guest steps, between a doorbell being armed
    /// (`Owed::armed_at`) and its op-end reaching the ring: what
    /// [`SpdBus::busy`]'s window has to cover, printed in the run report so the
    /// window can be checked against the run.
    pub max_answer_gap: u64,
    /// Out-of-line descriptors resolved (the DMA page-crossing count).
    pub dma_ops: u64,
    /// ...of which ran past the end of the page their TCE translated.
    pub dma_crossings: u64,
    /// 4 KB boundaries crossed, in total.
    pub dma_crossed_pages: u64,
    /// ...of which crossed onto a TCE entry that does NOT continue the page.
    /// **This one is corruption.**
    pub dma_discontiguous: u64,
}

impl Counters {
    /// The records the system did not simply take, exactly:
    /// `(refused, refused_dropped, restarts, error_answers)` -- refused for a full
    /// queue (and sent again), refused for a fault and dropped, RestartQs sent, and
    /// ended with an error completion.  The run-end report prints these; the trace
    /// only samples them.
    pub fn exceptions(&self) -> (u64, u64, u64, u64) {
        (self.refused, self.refused_dropped, self.restarts, self.error_answers)
    }

    /// The records posted with spill, written into more than one page ([`Counters::multi_page`]),
    /// exactly: the run-end report prints it beside [`Counters::exceptions`]; the trace only
    /// samples it.
    pub fn multi_page_records(&self) -> u64 {
        self.multi_page
    }
}

impl Iop {
    pub fn new(bus: u8, unit: BusUnit, ccin: Declared<u32>) -> Iop {
        Iop {
            bus,
            unit,
            inbound_unit: Declared::new(
                BusUnit::default(),
                "declared — the unit index a device-originated record carries",
            ),
            ccin,
            ioas: Vec::new(),
            conns: Connections::new(),
            iommu: Iommu::new(),
            ring: Ring::new(),
            latency: DEFAULT_LATENCY,
            poll: DEFAULT_POLL,
            suopc_latency: DEFAULT_SUOPC_LATENCY,
            suopc_due: Vec::new(),
            owed: Vec::new(),
            completed: Completed::default(),
            inbound: Vec::new(),
            inbound_pages: Vec::new(),
            parked: Vec::new(),
            parking: None,
            posted: Vec::new(),
            closed_ids: Vec::new(),
            last_exchange: 0,
            owned_pages: Vec::new(),
            owned_marks: Vec::new(),
            pages_wait: None,
            restart_at: HashMap::new(),
            refused: Vec::new(),
            full_groups: Vec::new(),
            conn_group: HashMap::new(),
            forms_declined: Vec::new(),
            given_pages: Vec::new(),
            last_inbound_post: 0,
            stall_noted: false,
            storage: Storage::Asking { asked: None, more: true },
            pending_word0: 0,
            pending_short: [0; wire::SHORT_MESSAGE_WORDS],
            sp_dmas: 0,
            maint_acks: VecDeque::new(),
            install: InstallPhase::Walked,
            last_activity: 0,
            counters: Counters::default(),
            control_opens: 0,
            provenance: false,
            ext_status: BTreeMap::new(),
            cards: Vec::new(),
            card_requests: BTreeMap::new(),
        }
    }

    /// Put an IOP of its own on the bus beside this one ([`CardIop`]).
    pub fn with_card(mut self, card: CardIop) -> Iop {
        self.cards.push(card);
        self
    }

    /// The card position of the [`CardIop`] the system gave `unit`; `None` for this IOP's own
    /// unit and every other.
    pub fn card_of_unit(&self, unit: BusUnit) -> Option<u8> {
        self.cards.iter().find(|c| c.unit == Some(unit)).map(|c| c.card)
    }

    /// Attach `ioa` in front of the unit's last controller (the controller of last resort,
    /// which stays last), without moving any other: a connection names its controller by its
    /// place in the list, so an attach once a connection is open is refused.
    pub fn attach_before_last(&mut self, ioa: Box<dyn Ioa>) -> Result<(), String> {
        if !self.conns.is_empty() {
            return Err(format!(
                "{} cannot attach: {} connections are open, and each names its controller by its place",
                ioa.name(),
                self.conns.len()
            ));
        }
        let at = self.ioas.len().saturating_sub(1);
        self.ioas.insert(at, ioa);
        Ok(())
    }

    /// The system starts over with the IOP (its control connection opened again): every
    /// controller is reset, and the bus forgets its own state of the IPL before -- the pages
    /// it acquired (a page is taken again only when its head is clear), the records queued
    /// and not posted, the op-ends and flow-control completions owed (they name exchanges
    /// and connections of the IPL before, which the new IPL never issued), the commands
    /// parked for a later answer, and the connections, which the new IPL opens afresh.
    /// Returns what was forgotten, for the trace.  No supported IPL reopens the control
    /// connection within one run, so the path is pinned by its unit tests only.
    pub fn start_over(&mut self, step: u64) -> String {
        for ioa in self.ioas.iter_mut() {
            ioa.reset(step);
        }
        let what = format!(
            "{} pages, {} of them outstanding, {} queued records, {} op-ends and {} flow-control completions owed, {} parked commands and {} connections forgotten",
            self.owned_pages.len(),
            self.inbound_pages.len(),
            self.inbound.len(),
            self.owed.len(),
            self.suopc_due.len(),
            self.parked.len(),
            self.conns.len()
        );
        // An op-end owed names a request of the IPL before: posted now it would answer an
        // exchange the new IPL never issued.  The completed keys go with it, so a request the
        // new IPL keys the same way is not traced as a recycled one.
        self.owed.clear();
        self.ext_status.clear();
        self.card_requests.clear();
        self.completed.clear();
        self.owned_pages.clear();
        self.owned_marks.clear();
        self.inbound_pages.clear();
        self.inbound.clear();
        self.posted.clear();
        self.closed_ids.clear();
        self.pages_wait = None;
        self.restart_at.clear();
        self.refused.clear();
        self.full_groups.clear();
        self.conn_group.clear();
        self.given_pages.clear();
        self.storage = Storage::Asking { asked: None, more: true };
        self.suopc_due.clear();
        self.maint_acks.clear();
        self.conns.clear();
        what
    }

    /// Is this unit holding anything the guest is waiting for?  An answer
    /// decided but not posted, a flow-control completion owed, or a record a
    /// controller composed that has not reached the ring.
    pub fn work_pending(&self) -> bool {
        !self.owed.is_empty() || !self.suopc_due.is_empty() || !self.inbound.is_empty()
    }

    /// The posted record at `at` is done with -- answered, refused, or its connection closed
    /// -- and every page it was written into with it.  The unit may look for pages again at
    /// once.
    fn take_posted(&mut self, at: usize) -> PostedRecord {
        let p = self.posted.remove(at);
        self.inbound_pages.retain(|x| !p.pages.contains(x));
        self.pages_wait = None;
        p
    }

    /// Connection `which` closed: what a controller composed for it and the ring has not yet
    /// taken has no connection to name any more, and is dropped, not posted keyless; a record
    /// out with the guest on it, named by an id its response would echo, is released now with
    /// every page it holds, once -- the id is remembered, so a late response or refusal
    /// naming it frees nothing a second time.  A record its controller named itself is
    /// released by the responses, oldest first, as before.
    fn release_closed(&mut self, which: u32, step: u64, sink: &mut Outbox) {
        let before = self.inbound.len() + self.refused.len();
        self.inbound.retain(|(r, _, _)| r.conn != which);
        self.refused.retain(|(_, r, _)| r.conn != which);
        self.conn_group.remove(&which);
        let dropped = before - self.inbound.len() - self.refused.len();
        let mut freed = 0;
        while let Some(at) = self.posted.iter().position(|p| p.conn == which && p.id != 0) {
            let p = self.take_posted(at);
            freed += p.pages.len();
            self.remember_released(p.id);
        }
        if freed > 0 {
            sink.trace(format!(
                "{freed} page(s) of records out with the guest on connection {which} released: it closed at step {step}"
            ));
        }
        if dropped > 0 {
            sink.trace(format!(
                "{dropped} inbound records queued for connection {which} dropped: it closed at step {step}"
            ));
        }
    }

    /// Remember `id` as a record released before a response named it ([`Iop::closed_ids`]).
    fn remember_released(&mut self, id: u32) {
        if id == 0 || self.closed_ids.contains(&id) {
            return;
        }
        self.closed_ids.push(id);
        if self.closed_ids.len() > CLOSED_IDS {
            self.closed_ids.remove(0);
        }
    }

    /// Was `id` the id of a record released early: dropped, out with the guest, when its
    /// connection closed, or ended by an error completion?
    fn closed_id(&self, id: u32) -> bool {
        id != 0 && self.closed_ids.contains(&id)
    }

    /// May this record be posted now?  Not while its connection's group refuses requests,
    /// and a record with a buffer not while every page is out with the guest.
    fn postable(&self, r: &InboundRecord, step: u64) -> bool {
        if r.buffer.is_empty() {
            return true;
        }
        if self.pages_wait.is_some_and(|until| step < until) {
            return false;
        }
        !self.conn_group.get(&r.conn).is_some_and(|g| self.full_groups.contains(g))
    }

    /// The first record that may go, and where it is queued: one whose group is refusing,
    /// or one that needs a page while none is free, waits without holding up the others.
    fn next_postable(&self, step: u64) -> Option<(usize, (InboundRecord, u8))> {
        let at = self.inbound.iter().position(|(r, _, _)| self.postable(r, step))?;
        let (r, owner, _) = self.inbound[at].clone();
        Some((at, (r, owner)))
    }

    /// Records composed and not yet taken: queued, and held after a refusal.
    fn backlog(&self) -> usize {
        self.inbound.len() + self.refused.len()
    }

    /// Is this exact request still outstanding?
    fn outstanding(&self, key: &RequestKey) -> Option<&Owed> {
        self.owed.iter().find(|o| o.key == *key).or_else(|| self.parked.iter().map(|p| &p.owed).find(|o| o.key == *key))
    }

    /// Commands held for their controller to complete ([`Outcome::Pending`]).
    pub fn parked(&self) -> usize {
        self.parked.len()
    }

    /// A store into this unit's register window.
    ///
    /// [`RegisterWrite::Ring`] with `word1` when the store rang the doorbell, i.e. an exchange
    /// begins: the second word for a 16-byte doorbell, or 0 for an 8-byte one -- a
    /// direct-select of data length 4 ([`DirectSelect::short`]), whose only store is `word0`.
    /// [`RegisterWrite::Acted`] for programming or bookkeeping the unit did;
    /// [`RegisterWrite::NotActed`] for a register the unit does not act on (the caller names it
    /// from [`crate::access::NO_EFFECT`] or ledgers it as unhandled).
    pub fn register_write(&mut self, reg: u32, val: u64, sink: &mut Outbox) -> RegisterWrite {
        match reg {
            wire::reg::STACK_BASE => {
                self.ring.program_base(val);
                sink.trace(format!(
                    "bus unit {}: interrupt-stack base programmed to {:#x} (register {:#08x})",
                    self.unit, val, reg
                ));
                RegisterWrite::Acted
            }
            wire::reg::CURSOR_MORE => {
                self.ring.system_cursor_update(false);
                RegisterWrite::Acted
            }
            wire::reg::CURSOR_DRAINED => {
                self.ring.system_cursor_update(true);
                RegisterWrite::Acted
            }
            wire::reg::DOORBELL => {
                self.pending_word0 = val;
                match Addressee::of(val) {
                    Addressee::Card { command, .. } if command.short() => RegisterWrite::Ring(0),
                    _ => RegisterWrite::Acted,
                }
            }
            r if r == wire::reg::DOORBELL + 8 => RegisterWrite::Ring(val),
            _ => RegisterWrite::NotActed,
        }
    }

    pub fn pending_word0(&self) -> u64 {
        self.pending_word0
    }

    /// A store into the short doorbell's five doublewords: the words kept, and the message
    /// when the store was its last.  `None` for a register outside it.
    pub fn short_doorbell_write(&mut self, reg: u32, val: u64) -> Option<Option<[u64; wire::SHORT_MESSAGE_WORDS]>> {
        let base = wire::reg::DOORBELL_SHORT;
        let at = reg.checked_sub(base)?;
        if at % 8 != 0 || at as usize / 8 >= wire::SHORT_MESSAGE_WORDS {
            return None;
        }
        let i = at as usize / 8;
        self.pending_short[i] = val;
        Some((i + 1 == wire::SHORT_MESSAGE_WORDS).then_some(self.pending_short))
    }
}

/// What a store into a unit's window did ([`Iop::register_write`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterWrite {
    /// The unit acted on it (programmed, bookkept, or held the doorbell's first word).
    Acted,
    /// It rang the doorbell; the doorbell's second word.
    Ring(u64),
    /// The unit does not act on this register.
    NotActed,
}

/// An IPCF open that the first controller to claim it ([`Ioa::accepts_open`]) claims by the
/// activation it is opened to and not by its service ([`Ioa::accepts`]) -- a LAN port's task
/// layer, whose `+0x08`/`+0x0a` pair is not a service: the connection is opened to that
/// activation, its controller learns it ([`Ioa::activation_opened`]), and the trace names the
/// activation and shows the block.  `None` (nothing done) for every other open: the first
/// controller to claim it serves its service, or none claims it.
#[allow(clippy::too_many_arguments)]
fn open_to_activation(
    iop: &mut Iop,
    card: Option<u8>,
    local: u32,
    sel: ServiceSelector,
    activation: u32,
    block: &[u8],
    step: u64,
    sink: &mut Outbox,
) -> Option<u32> {
    let i = iop.ioas.iter().position(|a| a.card() == card && a.accepts_open(sel, activation))?;
    if iop.ioas[i].accepts(sel) {
        return None;
    }
    let cid = iop.conns.open_to(local, sel, activation, Some(i), step);
    iop.ioas[i].activation_opened(cid, sel, activation, step);
    // 0 and the control connection's 0xffffffff name no activation.
    let to = if activation != 0 && activation != u32::MAX {
        format!("  activation {activation:#010x} block {}", to_hex(block))
    } else {
        String::new()
    };
    sink.trace(format!(
        "IPCF open at step {step}: local token {local:#x}, service {:#06x}/{:#06x} -> connection {cid} ({}){to}",
        sel.service,
        sel.qualifier,
        iop.ioas[i].name(),
    ));
    Some(cid)
}

/// The system ended a record this unit posted with an error completion (form `0xc2`),
/// naming it at `+4` by the id its header gave: the record is done with, and it and every page
/// it holds are released now -- not left for its connection's close.  Its controller is told,
/// with no extended status and no reply (an error completion stores neither).
/// The id is remembered, so the close that follows, or a late answer naming it, frees nothing
/// a second time.  Only the record the id names is released: an error naming none is
/// declined, never taken as the oldest's.
fn error_response(iop: &mut Iop, door: Doorbell, step: u64, mem: &mut dyn GuestMemory, sink: &mut Outbox) {
    let id = door.token;
    if iop.closed_id(id) {
        iop.closed_ids.retain(|x| *x != id);
        sink.trace(format!(
            "SPD| step {step}: an error completion (form 0xc2) names record {id:#x}, already released (wire {}): nothing to release",
            to_hex(&door.wire)
        ));
        return;
    }
    let Some(at) = iop.posted.iter().position(|p| id != 0 && p.id == id) else {
        decline(sink, iop, door, "an error completion (form 0xc2) names no record outstanding".into());
        return;
    };
    iop.counters.error_answers += 1;
    let p = iop.take_posted(at);
    iop.remember_released(p.id);
    sink.trace(format!(
        "SPD| step {step}: the system ended record {id:#x} on connection {} in error (form 0xc2, status {:#010x}, wire {}): {} page(s) released",
        p.conn,
        door.status(),
        to_hex(&door.wire),
        p.pages.len()
    ));
    let buffer = mem.read_vec(p.base, p.len).unwrap_or_default();
    if let Some(ioa) = iop.ioas.get_mut(p.owner) {
        ioa.inbound_taken(&Taken { conn: p.conn, step, wire: &door.wire, buffer: &buffer, ext: None, reply: &[] });
        for n in ioa.drain_notes() {
            sink.note(n);
        }
    }
}

/// The system did not take a request this unit posted (form `0x82`), naming it at `+4` by
/// the id the bus put at its header's `+0x0c`: its page is released either way; a
/// queue-full refusal keeps the record to send again once the group is restarted, and stops
/// the group's connections; any other refusal drops it.
/// Where a record refused by `group` as it was before its RestartQ goes again in `inbound`:
/// behind its connection's records sent again (refused before it, so posted before it) and
/// ahead of its connection's records never posted.  A connection with none queued: after the
/// group's RestartQ and the run of the group's records behind it.
fn late_refusal_at(inbound: &[(InboundRecord, u8, bool)], conn_group: &HashMap<u32, u8>, group: u8, conn: u32) -> usize {
    let from = inbound.iter().position(|q| is_restart_q(&q.0) && q.0.msgdata[7] == group).map_or(0, |p| p + 1);
    let mine: Vec<usize> = (from..inbound.len()).filter(|&i| inbound[i].0.conn == conn).collect();
    if let Some(&newer) = mine.iter().find(|&&i| !inbound[i].2) {
        return newer;
    }
    if let Some(&last) = mine.last() {
        return last + 1;
    }
    let run = inbound[from..].iter().take_while(|q| conn_group.get(&q.0.conn) == Some(&group)).count();
    from + run
}

fn refused(iop: &mut Iop, door: Doorbell, step: u64, sink: &mut Outbox) {
    if iop.closed_id(door.token) {
        iop.closed_ids.retain(|x| *x != door.token);
        sink.trace(format!(
            "SPD| step {step}: the system refused request {:#x}, already released (its connection closed, or it was ended in error) (wire {}): nothing to release",
            door.token,
            to_hex(&door.wire)
        ));
        return;
    }
    let Some(at) = iop.posted.iter().position(|p| door.token != 0 && p.id == door.token) else {
        if storage_request_out(iop) {
            // The storage request has no buffer, so no header names it: a refusal naming no
            // record, while it is out and unanswered, is its.  No storage comes of it.
            no_storage(iop);
            sink.trace(format!(
                "SPD| step {step}: the system refused the storage request (form 0x82, wire {}): {}",
                to_hex(&door.wire),
                if iop.given_pages.is_empty() { "the unit takes pages of its window whose head reads unused" } else { "the unit keeps the pages it has" }
            ));
            return;
        }
        decline(sink, iop, door, "a refusal (form 0x82) names no request outstanding".into());
        return;
    };
    // Every page it was written into is free; a record sent again takes fresh ones.
    let p = iop.take_posted(at);
    let (idx, seq, r, owner) = (p.pages[0], p.seq, p.record, p.owner as u8);
    let wire = to_hex(&door.wire);
    match door.refusal() {
        Refusal::QueueFull { group } if iop.restart_at.get(&group).is_some_and(|at| seq < *at) => {
            // Refused by the group as it was before the RestartQ the unit has queued or sent
            // (its queue-available came first): after the RestartQ the group takes requests,
            // so the record goes again behind it -- and behind what went back before it --
            // with no wait for another queue-available.
            iop.counters.refused += 1;
            iop.conn_group.insert(r.conn, group);
            let at = late_refusal_at(&iop.inbound, &iop.conn_group, group, r.conn);
            sink.trace(format!(
                "SPD| step {step}: group {group:#04x} refused a record posted before its RestartQ (form 0x82, wire {wire}): sent again on connection {}, queued at {at} of {}",
                r.conn,
                iop.inbound.len()
            ));
            iop.inbound.insert(at, (r, owner, true));
        }
        Refusal::QueueFull { group } => {
            iop.counters.refused += 1;
            if !iop.full_groups.contains(&group) {
                iop.full_groups.push(group);
                if sampled(iop.counters.refused) {
                    sink.trace(format!(
                        "SPD| step {step}: connection group {group:#04x} refuses requests: no receive request free (form 0x82, wire {wire}); its connections wait for its queue-available (refusal {})",
                        iop.counters.refused
                    ));
                }
            }
            iop.conn_group.insert(r.conn, group);
            iop.refused.push((group, r, owner));
        }
        why => {
            iop.counters.refused_dropped += 1;
            sink.trace(format!(
                "SPD| step {step}: the system refused the request in page {idx:#x} ({why:?}, wire {wire}): dropped, connection {} ({})",
                r.conn, r.why
            ));
        }
    }
}

/// How many pages a record's spill fills ([`InboundRecord::spill`]): one per 4 KB.
fn spill_pages(r: &InboundRecord) -> usize {
    (r.spill.len() + PAGE_LEN - 1) / PAGE_LEN
}

/// How long a record's first page is: its buffer, and -- with spill -- the buffer rounded
/// to a descriptor's boundary and one out-of-line data descriptor per further page.
fn first_page_len(r: &InboundRecord) -> usize {
    if r.spill.is_empty() {
        r.buffer.len()
    } else {
        ((r.buffer.len() + 7) & !7) + 8 * spill_pages(r)
    }
}

/// A record whose buffer would fill its page or run past it -- longer than [`IN_LINE_MAX`] --
/// and ends with in-line data sends that data out of line instead: the buffer ends before the
/// data's descriptor and the data becomes the record's spill, which the post names with
/// out-of-line descriptors in the record's first page, one per page of it.  The system gathers
/// the data the same either way.  Not for a record with spill already, or one the system
/// answers (its reply area is carved from its one page).  Whether it moved.
fn move_out_of_line(r: &mut InboundRecord) -> bool {
    if !r.spill.is_empty() || r.answer.is_some() || r.buffer.len() <= IN_LINE_MAX.value() {
        return false;
    }
    let b = &r.buffer;
    let (mut at, mut last) = (BUFFER_HEADER_LEN, None);
    while at + 4 <= b.len() {
        let len = u16::from_be_bytes([b[at + 2], b[at + 3]]) as usize;
        last = Some((at, len));
        at += match (b[at] >> 3) & 3 {
            2 => (len + 4 + 7) & !7,
            1 => 8,
            _ => return false,
        };
    }
    match last {
        Some((d, len)) if b[d] == IN_LINE_DATA.value() && len > 0 && d + 4 + len <= b.len() && at >= b.len() => {
            r.spill = b[d + 4..d + 4 + len].to_vec();
            r.buffer.truncate(d);
            true
        }
        _ => false,
    }
}

/// The `n` pages the inbound record `r` is about to be written into, all at once: pages the
/// system gave the unit that no record is out in; else, while it may, it asks the system for
/// more and waits for the answer; else -- the system gives none -- pages of its window whose
/// head reads unused.  `None` (no page taken) sets the unit waiting ([`Iop::pages_wait`]).
fn inbound_pages_for(
    iop: &mut Iop,
    n: usize,
    r: &InboundRecord,
    step: u64,
    mem: &mut dyn GuestMemory,
    sink: &mut Outbox,
) -> Option<Vec<(u32, u32, Real)>> {
    let mut got = Vec::new();
    let mut out = iop.inbound_pages.clone();
    while got.len() < n {
        let Some(p) = iop.iommu.page_among(mem, 0, &iop.given_pages, &out) else { break };
        out.push(p.0);
        got.push(p);
    }
    if got.len() == n {
        return Some(got);
    }
    if let Storage::Asking { asked: Some(at), .. } = iop.storage {
        if step.saturating_sub(at) < STORAGE_ANSWER_WAIT {
            iop.pages_wait = Some((at + STORAGE_ANSWER_WAIT).max(step + 1));
            return None;
        }
        // The wait is over: no more pages are coming.  With none given the unit takes pages
        // of its window; with some, it makes do with those and asks no more -- and a record
        // they cannot hold halts below rather than waiting on an answer every tick.
        sink.trace(format!(
            "SPD| step {step}: the storage request of step {at} has no answer: {}",
            if iop.given_pages.is_empty() {
                "the unit takes pages of its window whose head reads unused".to_string()
            } else {
                format!("the unit keeps the {} page(s) it was given and asks no more", iop.given_pages.len())
            }
        ));
        no_storage(iop);
    }
    if let Storage::Asking { asked: None, more } = iop.storage {
        if more && iop.given_pages.len() < STORAGE_PAGES_MAX {
            // Ask, ahead of everything queued: the request has no buffer of its own.
            iop.inbound.insert(0, (storage_request(), NO_OWNER, false));
            iop.storage = Storage::Asking { asked: Some(step), more };
            iop.pages_wait = Some(step + STORAGE_ANSWER_WAIT);
            return None;
        }
        if iop.given_pages.len() < n {
            // Every page the system will give is too few: the record would wait forever.
            sink.push(Event::Halt(Halt::new(format!(
                "an inbound record for connection {} needs {n} pages at once, and the system gave the unit {} and gives no more; not posted ({})",
                r.conn,
                iop.given_pages.len(),
                r.why
            ))));
            iop.pages_wait = Some(step + INBOUND_PAGE_WAIT);
            return None;
        }
    }
    if iop.storage == Storage::Scanning {
        got.clear();
        while got.len() < n {
            let Some(p) = scanned_page(iop, &got, step, mem, sink) else { break };
            got.push(p);
        }
        if got.len() == n {
            return Some(got);
        }
    }
    iop.pages_wait = Some(step + INBOUND_PAGE_WAIT);
    sink.push(Event::Declined(Decline {
        reason: if n == 1 {
            "no page of the IOMMU window is free for an inbound buffer".into()
        } else {
            format!("fewer than the {n} pages an inbound record needs at once are free in the IOMMU window")
        },
        wire: None,
    }));
    None
}

/// A page of the unit's window whose head reads unused, or one it took so before and the
/// guest has left as the unit left it -- none of the pages `picked` for the same record.
fn scanned_page(
    iop: &mut Iop,
    picked: &[(u32, u32, Real)],
    step: u64,
    mem: &mut dyn GuestMemory,
    sink: &mut Outbox,
) -> Option<(u32, u32, Real)> {
    let mut owned = iop.owned_pages.clone();
    let mut out = iop.inbound_pages.clone();
    for p in picked {
        owned.push(p.0);
        out.push(p.0);
    }
    while let Some((idx, token, base)) = iop.iommu.inbound_page(mem, 0, &owned, &out) {
        // A page this unit took and wrote must still hold what it wrote, at the same frame:
        // one the guest has written since, or mapped elsewhere, is the guest's, and is
        // given up for good.
        let Some(k) = iop.owned_marks.iter().position(|m| m.0 == idx) else { return Some((idx, token, base)) };
        let (_, at, head) = iop.owned_marks[k];
        let now = mem.read_vec(base, MARK_LEN).ok();
        if at == base.get() && now.as_deref() == Some(&head[..]) {
            return Some((idx, token, base));
        }
        iop.owned_marks.remove(k);
        iop.owned_pages.retain(|p| *p != idx);
        owned.retain(|p| *p != idx);
        iop.counters.pages_given_up += 1;
        if iop.counters.pages_given_up <= 8 {
            sink.trace(format!(
                "SPD| step {step}: page {idx:#x} of the window, taken for inbound buffers, is the guest's now ({}): given up ({} in all)",
                if at != base.get() { format!("its entry maps {:#x}, not {at:#x}", base.get()) } else { "the guest wrote over the buffer the unit left there".into() },
                iop.counters.pages_given_up
            ));
        }
    }
    None
}

/// The unit's storage request: [`STORAGE_ASK`] bytes in page-sized buffers.
fn storage_request() -> InboundRecord {
    let mut msgdata = vec![0u8; 12];
    msgdata[1] = STORAGE_REQUESTER;
    msgdata[3] = wire::STORAGE_REQUEST;
    msgdata[6..8].copy_from_slice(&STORAGE_ASK.to_be_bytes());
    msgdata[10..12].copy_from_slice(&(PAGE_LEN as u16).to_be_bytes());
    InboundRecord {
        class: ring::BTM_CLASS,
        mtype: wire::STORAGE_REQUEST,
        msgdata,
        from_unit: None,
        buffer: Vec::new(),
        spill: Vec::new(),
        conn: wire::DEFAULT_CONN,
        why: "storage request".into(),
        answer: None,
    }
}

/// The owner of a record the bus composes itself (a RestartQ, a storage request): no
/// controller hears its response.
const NO_OWNER: u8 = u8::MAX;

/// The requester id the unit's storage requests carry; the system echoes it.
const STORAGE_REQUESTER: u8 = 1;

/// Whether a storage answer's requester byte (`+0x01`) is the unit's: the id it asked with,
/// or 0 -- V4R3's answer leaves the byte zero and its SLCB lists the pages all the same
/// (measured: 15 pages, as V4R4's and V4R5's answers carrying 1 give).  Any other id is
/// another requester's.
fn answers_the_units_request(id: u8) -> bool {
    id == STORAGE_REQUESTER || id == 0
}

/// The system's answer to a storage request (form `0x07`): the pages its SLCB names are the
/// unit's to write inbound buffers into.  A refusal with none given sends the unit to the
/// old way; with some given, it asks no more.
fn storage_available(iop: &mut Iop, door: Doorbell, step: u64, mem: &mut dyn GuestMemory, sink: &mut Outbox) {
    let (id, status) = door.storage_status();
    let more = matches!(iop.storage, Storage::Asking { more: true, .. });
    iop.pages_wait = None;
    let wire = to_hex(&door.wire);
    let slcb = (status == 0 && answers_the_units_request(id))
        .then(|| iop.iommu.resolve(mem, 0, door.token, None).ok())
        .flatten()
        .and_then(|at| mem.read_vec(at, wire::slcb::TOKENS + 4 * wire::slcb::MAX).ok());
    let Some(slcb) = slcb else {
        no_storage(iop);
        sink.trace(format!(
            "SPD| step {step}: the system gives no storage (form 0x07, wire {wire}): {}",
            if iop.given_pages.is_empty() { "the unit takes pages of its window whose head reads unused" } else { "the unit keeps the pages it has" }
        ));
        return;
    };
    let count = usize::from(u16::from_be_bytes([slcb[wire::slcb::COUNT], slcb[wire::slcb::COUNT + 1]])).min(wire::slcb::MAX);
    let mut got = Vec::new();
    for k in 0..count {
        let at = wire::slcb::TOKENS + 4 * k;
        let token = u32::from_be_bytes(slcb[at..at + 4].try_into().unwrap());
        let idx = (token >> 12) & crate::iommu::INDEX_MASK;
        if token & 0xfff == 0 && iop.iommu.resolve(mem, 0, token, None).is_ok() && !iop.given_pages.contains(&idx) {
            iop.given_pages.push(idx);
            got.push(idx);
        }
    }
    iop.storage = Storage::Asking { asked: None, more: more && !got.is_empty() };
    sink.trace(format!(
        "SPD| step {step}: the system gives {} page(s) of storage (form 0x07, wire {wire}): {:x?}; {} in all",
        got.len(),
        got,
        iop.given_pages.len()
    ));
}

/// The system gives no (more) storage: with none given the unit takes pages of its window,
/// with some it keeps those and asks no more.  Either way no request is unanswered.
fn no_storage(iop: &mut Iop) {
    iop.storage = if iop.given_pages.is_empty() { Storage::Scanning } else { Storage::Asking { asked: None, more: false } };
    iop.pages_wait = None;
}

/// Is a storage request posted and not yet answered?  (Asked, and no longer queued.)
fn storage_request_out(iop: &Iop) -> bool {
    matches!(iop.storage, Storage::Asking { asked: Some(_), .. })
        && !iop.inbound.iter().any(|(r, _, _)| r.mtype == wire::STORAGE_REQUEST && r.buffer.is_empty() && r.conn == wire::DEFAULT_CONN)
}

/// Whether the `n`th of a recurring event is traced: the first eight, then each power of two.
fn sampled(n: u64) -> bool {
    n <= 8 || n.is_power_of_two()
}

/// Is this the RestartQ [`restart_q`] composes?
fn is_restart_q(r: &InboundRecord) -> bool {
    r.mtype == wire::RESTART_Q && r.buffer.is_empty() && r.conn == wire::DEFAULT_CONN && r.msgdata.len() > 7
}

/// The RestartQ: a message of its own, no buffer, `+0x07` the group.
fn restart_q(group: u8) -> InboundRecord {
    let mut msgdata = vec![0u8; 12];
    msgdata[3] = wire::RESTART_Q;
    msgdata[7] = group;
    InboundRecord {
        class: ring::BTM_CLASS,
        mtype: wire::RESTART_Q,
        msgdata,
        from_unit: None,
        buffer: Vec::new(),
        spill: Vec::new(),
        conn: wire::DEFAULT_CONN,
        why: format!("RestartQ for group {group:#04x}"),
        answer: None,
    }
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The bus: the units on it, and the routing of a direct-store access.
pub struct SpdBus {
    pub number: u8,
    pub units: Vec<Iop>,
    pub scheduler: Scheduler,
    /// The service processor behind units 0 and 1 of this bus ([`SpUnit`]), when the machine
    /// puts it on the bus (the hardware environment); without it the OLC request and every CE
    /// message are declined.  Its records go through the bus's one ring.
    pub sp: Option<Box<dyn ServiceProcessorUnit>>,
    /// The stores taken without effect and the unhandled ones, and what an unhandled one does
    /// ([`crate::access`]).
    pub access: AccessLedger,
    /// The TCE window the table address register last named.  Not saved: each unit's
    /// translation keeps its window, and the machine its ledger.
    pub tce: Option<crate::iommu::Window>,
}

impl SpdBus {
    pub fn new(number: u8) -> SpdBus {
        SpdBus { number, units: Vec::new(), scheduler: Scheduler::new(), sp: None, access: AccessLedger::default(), tce: None }
    }

    /// Report, or stop reporting, where each unit's commands gathered their DATA-OUT and each
    /// inbound record it posts ([`Iop::provenance`]).
    pub fn set_provenance(&mut self, on: bool) {
        for iop in &mut self.units {
            iop.provenance = on;
        }
    }

    /// A store the bus does not act on: named by [`crate::access::NO_EFFECT`] and counted,
    /// or ledgered as unhandled -- and under [`UnhandledAccess::Stop`] the run stops.
    fn not_acted(&mut self, why: Unhandled, a: Option<VioAddress>, ea: u64, val: u64, step: u64, sink: &mut Outbox) {
        if let Some(row) = a.and_then(|a| crate::access::no_effect(a.high, a.register)) {
            self.access.took(row);
            return;
        }
        if let Some(text) = self.access.unhandled(why, ea, val, step) {
            sink.push(Event::Halt(Halt::new(text)));
        }
    }

    /// The TCE table address register ([`crate::access::TceAddress`]): every unit of the bus
    /// translates through the table it names from now on.  A value that names no table stops
    /// the run, as an unhandled store.
    fn tce_address(&mut self, a: VioAddress, ea: u64, val: u64, step: u64, sink: &mut Outbox) {
        let Some(window) = crate::access::TceAddress::decode(val) else {
            self.not_acted(Unhandled::Register, Some(a), ea, val, step, sink);
            return;
        };
        for u in self.units.iter_mut() {
            u.iommu.program(0, window);
        }
        self.tce = Some(window);
        sink.trace(format!(
            "SPD| step {step}: TCE table address register {val:#x}: table real {:#x}, {:#x} pages ({:#x} entries)",
            window.table,
            window.size,
            u64::from(window.size) << crate::iommu::SIZE_SHIFT
        ));
    }

    /// The GSCU's system interval timer set ([`crate::access::Sit`]): armed, the deadline is
    /// owed as a work deadline.
    fn sit_set(&mut self, val: u64, step: u64, sink: &mut Outbox) {
        use crate::access::Sit;
        let sit = &mut self.access.sit;
        sit.sets.push((step, val));
        let n = sit.sets.len();
        if val & Sit::ARMED == 0 {
            sit.deadline = None;
            if n <= 8 {
                sink.trace(format!("SPD| step {step}: GSCU system interval timer set #{n}: value {val:#x}, not armed: the timer stops"));
            }
            return;
        }
        let deadline = Sit::deadline_of(step, val);
        sit.deadline = Some(deadline);
        if n <= 8 {
            sink.trace(format!(
                "SPD| step {step}: GSCU system interval timer set #{n}: value {val:#x} = {} us, expiry (source {}) owed at step {deadline}",
                Sit::interval_us(val),
                Sit::SOURCE
            ));
        }
        self.scheduler.at(deadline.max(step + 1));
    }

    /// The SIT's EOI ([`crate::access::Sit::EOI`]): the expiry taken.
    fn sit_eoi(&mut self, step: u64, sink: &mut Outbox) {
        let sit = &mut self.access.sit;
        sit.eois += 1;
        sit.untaken_since = None;
        if sit.eois <= 4 {
            sink.trace(format!("SPD| step {step}: GSCU system interval timer EOI #{} (register 0x010448)", sit.eois));
        }
    }

    /// At a tick, the owed bus time-out ([`crate::access::BusTimeout`]) raised: the time-out bit
    /// set in the Sbsr the guest reads, and the bus exception's interrupt.
    fn time_out_tick(&mut self, step: u64, sink: &mut Outbox) {
        use crate::access::BusTimeout;
        if !std::mem::take(&mut self.access.time_out.due) {
            return;
        }
        let xirr = self.xirr() | BusTimeout::SOURCE;
        let sbsr = VioAddress::compose(self.number, wire::reg::SBSR);
        let t = &mut self.access.time_out;
        t.raised += 1;
        if t.raised <= 4 {
            sink.trace(format!(
                "SPD| step {step}: bus time-out #{} after a direct select to an empty card position: Sbsr {:#x}, XIRR {xirr:#x}",
                t.raised,
                BusTimeout::SBSR_TIME_OUT
            ));
        }
        sink.push(Event::RegisterSet { ea: sbsr, bits: BusTimeout::SBSR_TIME_OUT });
        sink.push(Event::RaiseExternal { xirr });
    }

    /// At a tick, the SIT's owed expiry raised, and an expiry never ended named.
    fn sit_tick(&mut self, step: u64, sink: &mut Outbox) {
        use crate::access::Sit;
        let xirr = self.xirr() | Sit::SOURCE;
        let sit = &mut self.access.sit;
        if let Some(deadline) = sit.deadline {
            if step >= deadline {
                sit.deadline = None;
                sit.expiries += 1;
                sit.untaken_since.get_or_insert(step);
                if sit.expiries <= 4 {
                    sink.trace(format!(
                        "SPD| step {step}: GSCU system interval timer expiry #{} raised (XIRR {xirr:#x}, deadline step {deadline})",
                        sit.expiries
                    ));
                }
                sink.push(Event::RaiseExternal { xirr });
            } else {
                self.scheduler.at(deadline);
            }
        }
        let sit = &mut self.access.sit;
        if let Some(since) = sit.untaken_since {
            let limit = since + Sit::UNTAKEN_SECONDS * Sit::STEPS_PER_SECOND;
            if step >= limit && !sit.reported {
                sit.reported = true;
                sink.push(Event::Halt(Halt::new(format!(
                    "SIT EXPIRY NOT TAKEN: the GSCU system interval timer's expiry raised at step {since} (XIRR {xirr:#x}) has had no EOI (register 0x010448) for {} s of guest time (sets: {}, expiries {}, EOIs {})",
                    Sit::UNTAKEN_SECONDS,
                    sit.sets.len(),
                    sit.expiries,
                    sit.eois
                ))));
            } else if !sit.reported {
                self.scheduler.at_poll(limit);
            }
        }
    }

    /// Under [`UnhandledAccess::Stop`] a decline (a request the bus leaves unanswered)
    /// stops the run too: `before` is the count of declines in `sink` before the call.
    fn declines_stop(&self, before: usize, sink: &mut Outbox) {
        if self.access.policy != UnhandledAccess::Stop {
            return;
        }
        let first = sink.declines().nth(before).map(|d| d.reason.clone());
        if let Some(reason) = first {
            sink.push(Event::Halt(Halt::new(format!("DECLINED (the hardware environment's bus stops at every decline): {reason}"))));
        }
    }

    pub fn with_service_processor(mut self, sp: Box<dyn ServiceProcessorUnit>) -> Self {
        self.attach_service_processor(sp);
        self
    }

    /// Put the service processor on the bus as units 0 and 1 (the hardware environment).  The
    /// IOP the load source is behind is then running when the system starts: each unit's
    /// install begins at [`IOP_INSTALL_AT_IPL`], and the bus report declares it.
    pub fn attach_service_processor(&mut self, sp: Box<dyn ServiceProcessorUnit>) {
        self.sp = Some(sp);
        for iop in &mut self.units {
            iop.install = IOP_INSTALL_AT_IPL.value();
        }
    }

    pub fn with_unit(mut self, iop: Iop) -> Self {
        self.units.push(iop);
        self
    }

    /// Queue an unsolicited CE notification through the ordinary maintenance interrupt ring.
    /// No interrupt is raised until a free ring slot takes the complete record.
    pub fn notify_service_processor(&mut self, message: CeMessageBytes, step: u64) -> Result<(), &'static str> {
        if self.sp.is_none() {
            return Err("no physical service processor on the bus");
        }
        let iop = self.units.iter_mut().find(|iop| iop.unit == SpUnit::Unit1.unit()).ok_or("no service-processor bus unit")?;
        if !iop.ring.programmed() {
            return Err("service-processor interrupt ring is not programmed");
        }
        iop.inbound.push((InboundRecord {
            class: wire::MAINT_CLASS,
            mtype: message.type_byte(),
            msgdata: message.bytes().to_vec(),
            conn: wire::DEFAULT_CONN,
            from_unit: Some(SpUnit::Unit0.unit()),
            why: "operator panel function notification".into(),
            ..Default::default()
        }, NO_OWNER, false));
        self.scheduler.at(step + 1);
        Ok(())
    }

    pub fn xirr(&self) -> u32 {
        XIRR_CLASS.value() | (u32::from(self.number) << 4)
    }

    /// The unit a direct-store address reaches: the address names the bus, and
    /// the machine has one IOP on it.
    pub fn unit_mut(&mut self, a: VioAddress) -> Option<&mut Iop> {
        self.units.iter_mut().find(|u| a.high == 0 && u16::from(u.bus) == a.bus)
    }

    /// A direct-store store the guest made.  The whole of the bus's input.
    pub fn store(
        &mut self,
        ea: u64,
        val: u64,
        step: u64,
        mem: &mut dyn GuestMemory,
        sink: &mut Outbox,
    ) {
        let Some(a) = VioAddress::decode(ea) else {
            if crate::access::CapacitySignalWindow::of(ea).is_some() {
                let n = self.access.capacity_signal.entry(ea).or_insert(0);
                *n += 1;
                if *n == 1 {
                    sink.trace(format!(
                        "SPD| step {step}: store ea {ea:#018x} size {} value {val:#x} (real pc {:#x}): {}, {}",
                        self.access.origin.size,
                        self.access.origin.pc,
                        crate::access::CapacitySignalWindow::NAME,
                        crate::access::CapacitySignalWindow::GLOSS
                    ));
                }
                return;
            }
            self.not_acted(Unhandled::NotInBand, None, ea, val, step, sink);
            return;
        };
        if self.unit_mut(a).is_none() {
            self.not_acted(Unhandled::NoUnit, Some(a), ea, val, step, sink);
            return;
        }
        if a.high == 0 && a.register == crate::access::Sit::REGISTER {
            self.sit_set(val, step, sink);
            return;
        }
        if a.high == 0 && a.register == crate::access::TceAddress::REGISTER {
            self.tce_address(a, ea, val, step, sink);
            return;
        }
        if a.high == 0 && a.register == crate::access::Sit::EOI {
            self.sit_eoi(step, sink);
            return;
        }
        let declines_before = sink.declines().count();
        enum Took {
            Short(Option<[u64; wire::SHORT_MESSAGE_WORDS]>),
            Write(RegisterWrite, u64),
        }
        let took = {
            let Some(u) = self.unit_mut(a) else { return };
            // Any write into this unit's register window is the unit DOING
            // something: the busy signal the machine's idle throttle reads is
            // the bus's own, and it starts here.
            u.last_activity = step;
            match u.short_doorbell_write(a.register, val) {
                Some(message) => Took::Short(message),
                None => Took::Write(u.register_write(a.register, val, sink), u.latency),
            }
        };
        let latency = match took {
            Took::Short(Some(words)) => {
                self.short_message(a, words, step, mem, sink);
                self.declines_stop(declines_before, sink);
                return;
            }
            Took::Short(None) | Took::Write(RegisterWrite::Acted, _) => return,
            Took::Write(RegisterWrite::NotActed, _) => {
                self.not_acted(Unhandled::Register, Some(a), ea, val, step, sink);
                return;
            }
            Took::Write(RegisterWrite::Ring(word1), latency) => (latency, word1),
        };
        let (latency, word1) = latency;
        let word0 = self.unit_mut(a).map(|u| u.pending_word0()).unwrap_or(0);
        let door = Doorbell::decode(word0, word1);
        // The controller's own commands and the service-processor unit's messages first; the
        // bus transport's and the maintenance class after.
        let form = match self.sp_exchange(a, door, step, sink) {
            Some(form) => form,
            None => {
                self.exchange(a, door, step, mem, sink);
                SuopcForm::Taken
            }
        };
        let _ = latency;
        self.declines_stop(declines_before, sink);
        // A HALT MUST NOT ALSO ANSWER.  Stopping and answering are
        // contradictory: after a halt, queue no completion for the doorbell.
        if sink.halted().is_none() {
            // The SUOPC flow-control completion: "I have taken your message" —
            // OWED now, posted later.  See DEFAULT_SUOPC_LATENCY: posting it in
            // the instruction that rang the doorbell finds the ring slot still
            // holding the record it is replacing.
            if let Some(u) = self.unit_mut(a) {
                let due = step + u.suopc_latency;
                u.suopc_due.push(Suopc { due, form });
                self.scheduler.at(due);
            }
        }
    }

    /// A message on the short doorbell: a DMA request ([`wire::DmaRequest`]).  To the service
    /// processor's unit 0 it is the system's DMA with the service processor, in one of two
    /// directions ([`wire::DmaDirection`]): to the SP, the bus reads the bytes through the
    /// unit's TCE window and hands them to the service processor (kept for the CE message that
    /// follows, as the simulator environment's interface keeps them); from the SP, the service
    /// processor supplies the bytes at its address and the bus writes them through the TCE
    /// window.  Either way the bus then owes the SSOPC that completes the request: the system's
    /// bus holds one request active at a time, so an uncompleted DMA keeps every later message
    /// from ringing until the system declares the bus stuck.  Any other short message is
    /// declined, named.
    fn short_message(&mut self, a: VioAddress, words: [u64; wire::SHORT_MESSAGE_WORDS], step: u64, mem: &mut dyn GuestMemory, sink: &mut Outbox) {
        let req = wire::DmaRequest::decode(words);
        let sp_unit = SpUnit::of(req.unit);
        let Some(iop) = self.units.iter_mut().find(|u| a.high == 0 && u16::from(u.bus) == a.bus) else { return };
        iop.counters.doorbells += 1;
        let words_hex = words.iter().map(|w| format!("{w:016x}")).collect::<Vec<_>>().join(" ");
        let sp = match (sp_unit, self.sp.as_deref_mut()) {
            (Some(SpUnit::Unit0), Some(sp)) => sp,
            _ => {
                sink.trace(format!(
                    "SPD| step {step}: a short-doorbell DMA request ({:?}, unit {}, words {words_hex}) declined: only a DMA with the service processor's unit 0 is modelled",
                    req.direction, req.unit
                ));
                return;
            }
        };
        // The system's real pages behind the I/O address, one page at a time.
        let mut pages = Vec::new();
        let mut fault = None;
        let mut off = 0u64;
        while off < req.len as u64 {
            let io = req.io_addr.offset(off);
            let n = (PAGE_LEN as u64 - io.in_page()).min(req.len as u64 - off) as usize;
            match iop.iommu.resolve(mem, 0, io.token(), None) {
                Ok(real) => pages.push((real, n)),
                Err(e) => {
                    fault = Some(format!("{e}"));
                    break;
                }
            }
            off += n as u64;
        }
        let (what, bytes) = match req.direction {
            wire::DmaDirection::ToSp => {
                let mut bytes = Vec::with_capacity(req.len as usize);
                for (real, n) in &pages {
                    let mut chunk = vec![0u8; *n];
                    if fault.is_none() && mem.read(*real, &mut chunk).is_err() {
                        fault = Some(format!("real {:#x} unreadable", real.get()));
                    }
                    bytes.extend_from_slice(&chunk);
                }
                let what = match &fault {
                    None => format!("read and handed to the service processor (rc {})", sp.dma_to_sp(&bytes, req.sp_addr, step)),
                    Some(f) => format!("NOT READ ({f}); completed clean all the same"),
                };
                (what, bytes)
            }
            wire::DmaDirection::FromSp => {
                let (bytes, source) = match sp.dma_from_sp(req.sp_addr, req.len as usize, step) {
                    SpStorageRead::Bytes(mut b) => {
                        b.resize(req.len as usize, 0);
                        (b, "the service processor's bytes".to_string())
                    }
                    SpStorageRead::NotModelled(why) => (vec![0u8; req.len as usize], format!("zeros: {why}")),
                };
                let mut at = 0usize;
                for (real, n) in &pages {
                    if fault.is_none() && mem.write(*real, &bytes[at..at + n]).is_err() {
                        fault = Some(format!("real {:#x} unwritable", real.get()));
                    }
                    at += n;
                }
                let what = match &fault {
                    None => format!("{source}, written into the system's storage"),
                    Some(f) => format!("NOT WRITTEN ({f}); completed clean all the same"),
                };
                (what, bytes)
            }
        };
        iop.sp_dmas += 1;
        let ledger = match req.direction {
            wire::DmaDirection::ToSp => &mut self.access.sp_dmas_to,
            wire::DmaDirection::FromSp => &mut self.access.sp_dmas_from,
        };
        ledger.0 += 1;
        ledger.1 += bytes.len() as u64;
        let shown = if iop.sp_dmas <= SP_DMA_SHOWN { format!("  bytes {}", to_hex(&bytes)) } else { String::new() };
        sink.trace(format!(
            "SPD| SP| step {step}: SP DMA #{}: {} ({:#x} bytes, system I/O address {:#x}, SP address {:#x}, field {}; words {words_hex}): {what}; SSOPC owed{shown}",
            iop.sp_dmas,
            match req.direction {
                wire::DmaDirection::ToSp => "DMA to the service processor",
                wire::DmaDirection::FromSp => "DMA from the service processor",
            },
            req.len,
            req.io_addr,
            req.sp_addr,
            req.field(),
        ));
        let due = step + iop.suopc_latency;
        iop.suopc_due.push(Suopc { due, form: SuopcForm::DmaComplete });
        self.scheduler.at(due);
    }

    /// A doorbell the bus answers before the bus transport sees it: a direct-select command
    /// (the controller's own, addressed to a card) or a message to the service-processor unit
    /// (the OLC request, a CE message).  `None` when it is neither; else the flow-control
    /// completion the doorbell is owed.
    fn sp_exchange(&mut self, a: VioAddress, door: Doorbell, step: u64, sink: &mut Outbox) -> Option<SuopcForm> {
        let sp_attached = self.sp.is_some();
        let iop = self.units.iter_mut().find(|u| a.high == 0 && u16::from(u.bus) == a.bus)?;
        let (unit, class) = match door.to {
            Addressee::Card { command, unit_field } => {
                iop.counters.doorbells += 1;
                return Some(direct_select(iop, door, command, unit_field, sp_attached, step, sink));
            }
            Addressee::Unit { unit, class } => (unit, class),
        };
        if let Some(card) = iop.card_of_unit(unit) {
            return card_message(iop, card, door, class, step, sink).then_some(SuopcForm::Taken);
        }
        let unit = SpUnit::of(unit)?;
        let kind = door.wire[wire::wire_off::FORM];
        match (class, unit, self.sp.as_deref_mut()) {
            // The SP's OLC request to its unit 0 (`+3 = 0x71`).
            (wire::IPL_CLASS, SpUnit::Unit0, Some(_)) if kind == wire::OLC_REQUEST => {
                iop.counters.doorbells += 1;
                olc_request(iop, door, unit, step, sink);
                Some(SuopcForm::Taken)
            }
            // An IPL message to unit 1 is the system installing the walked IOP (card 1 = unit 1,
            // the MFIOP function of the card the SP function shares): GLD, then ISL.
            (wire::IPL_CLASS, SpUnit::Unit1, _) => {
                let msg = IplMessage::of(kind)?;
                iop.counters.doorbells += 1;
                ipl_message(iop, door, msg, unit, step, sink).then_some(SuopcForm::Taken)
            }
            // The system's PIT complete to the service processor's re-IPL (type 0x57 +2 1, the
            // transport's class): the SP answers that its re-IPL is done.
            (wire::BTM_CLASS, _, _) if kind == SpPitStep::TYPE && door.wire[2] == SpPitStep::PitRequest.code() => {
                iop.counters.doorbells += 1;
                let answer = SpPitStep::ReIplDone;
                sink.trace(format!(
                    "SPD| SP| step {step}: PIT complete (class {:#04x} type 0x57 +2 0x01) to unit {} (wire {}): answered the re-IPL done (type 0x57 +2 {:#04x})",
                    class,
                    unit.unit(),
                    to_hex(&door.wire),
                    answer.code()
                ));
                answer_after_completion(iop, unit.unit(), answer.record(unit.unit()));
                Some(SuopcForm::Taken)
            }
            // The activate's BUIP (bus unit initialization parameters: the transport's class,
            // `+3 = 0x0e`) to the walked IOP: the IOP answers with its own, which the system
            // keeps as the remote unit's parameters.  The modelled IOP runs no code of its own:
            // it takes the system's parameters as its own and echoes them (a real IOP's own
            // values are not known).
            (wire::BTM_CLASS, SpUnit::Unit1, _) if kind == BUIP_TYPE => {
                iop.counters.doorbells += 1;
                sink.trace(format!(
                    "SPD| IOP| step {step}: BUIP (class {:#04x} type {BUIP_TYPE:#04x}) to unit 1 (wire {}): answered with the IOP's BUIP, the same parameters and the IOP's type {:#010x}",
                    class,
                    to_hex(&door.wire),
                    iop.ccin.value()
                ));
                // `+8..+11`: the system's BUIP carries its own type there (`f2f6f8f2`, "2682");
                // the IOP's carries the IOP's, the type the system builds the IOP's hardware
                // object by (the declared CCIN, as the simulator environment's IOP reports it).
                let mut buip = door.wire.to_vec();
                buip[8..12].copy_from_slice(&iop.ccin.value().to_be_bytes());
                answer_after_completion(
                    iop,
                    unit.unit(),
                    InboundRecord {
                        class: wire::BTM_CLASS,
                        mtype: BUIP_TYPE,
                        msgdata: buip,
                        conn: wire::DEFAULT_CONN,
                        why: "the IOP's BUIP: its bus unit initialization parameters".into(),
                        ..Default::default()
                    },
                );
                if iop.install == InstallPhase::Loaded {
                    iop.install = InstallPhase::Initialized;
                }
                Some(SuopcForm::Taken)
            }
            // The system's adjust-bus-parameters (the transport's class, `+3 = 0x0c`, sent when
            // it adjusts the bus priorities) to the walked IOP: the IOP takes them and answers
            // with the same message, which the system's router has a handler for (what a real
            // IOP's answer carries is not known: the parameters are echoed).
            (wire::BTM_CLASS, SpUnit::Unit1, _) if kind == ADJUST_BUS_PARMS_TYPE => {
                iop.counters.doorbells += 1;
                sink.trace(format!(
                    "SPD| IOP| step {step}: adjust bus parameters (class {:#04x} type {ADJUST_BUS_PARMS_TYPE:#04x}) to unit 1 (wire {}): taken, answered with the same message",
                    class,
                    to_hex(&door.wire)
                ));
                answer_after_completion(
                    iop,
                    unit.unit(),
                    InboundRecord {
                        class: wire::BTM_CLASS,
                        mtype: ADJUST_BUS_PARMS_TYPE,
                        msgdata: door.wire.to_vec(),
                        conn: wire::DEFAULT_CONN,
                        why: "the IOP's adjust-bus-parameters answer".into(),
                        ..Default::default()
                    },
                );
                Some(SuopcForm::Taken)
            }
            // The service-processor unit IPL message (type word 0x57, the maintenance class) to
            // unit 1: the last step of the system's IPL of the unit, sent by its bus code, not
            // by its service-processor interface.  The sender waits for the message's
            // completion alone; nothing in the system waits for a CE acknowledgement of it, and
            // one that came would stand, unclaimed, in the way of the SP's every other message.
            // Taken with its completion and no acknowledgement.
            (wire::MAINT_CLASS, SpUnit::Unit1, Some(_)) if door.wire[..4] == SP_UNIT_IPL_TYPE_WORD => {
                iop.counters.doorbells += 1;
                sink.trace(format!(
                    "SPD| SP| step {step}: service-processor unit IPL message (class {:#04x} type 0x57) to unit 1 (wire {}): taken, its completion the answer",
                    class,
                    to_hex(&door.wire)
                ));
                Some(SuopcForm::Taken)
            }
            // Kind 0 of the maintenance class is the bus transport's GET DATA; no CE message
            // has type low byte 0, so every other kind to the service processor's unit is a
            // CE message.
            (wire::MAINT_CLASS, _, Some(sp)) if kind != wire::maint::GET_DATA => {
                iop.counters.doorbells += 1;
                ce_message(iop, sp, door, unit, step, sink);
                Some(SuopcForm::Taken)
            }
            _ => None,
        }
    }

    /// One doorbell, start to finish.
    fn exchange(
        &mut self,
        a: VioAddress,
        door: Doorbell,
        step: u64,
        mem: &mut dyn GuestMemory,
        sink: &mut Outbox,
    ) {
        let Some(iop) = self.unit_mut(a) else { return };
        iop.counters.doorbells += 1;
        let unit = match door.to {
            Addressee::Unit { unit, class: wire::BTM_CLASS } => unit,
            _ => {
                maintenance(iop, door, step, sink);
                return;
            }
        };

        match door.form {
            Form::Response => {
                // The guest's response to an inbound record WE posted.  No RRCB,
                // nothing to DMA, no op-end owed: taken and ledgered.
                //
                // It is also the page's release signal: the record has been
                // consumed, so the page it named is free again.  One response per
                // inbound record, strict FIFO, as SUOPC is.
                //
                // A record is named by the id its header gave (wire +4, the header's +0x0c);
                // wire +2 bit 0x80 says the guest stored an extended status where the
                // header's +0x14 pointed, and its reply data is in the reply area (a form-0x02
                // response with +2 bit 0x80 set has both).
                iop.counters.taken += 1;
                let id = door.token;
                if iop.closed_id(id) {
                    // Its pages were freed when its connection closed or an error completion
                    // ended it: nothing more to free, and not another record's response either.
                    iop.closed_ids.retain(|x| *x != id);
                    sink.trace(format!(
                        "IOP| step {step} a response names exchange {id:#x}, a record already released (its connection closed, or it was ended in error): nothing to release"
                    ));
                    return;
                }
                let at = (id != 0).then(|| iop.posted.iter().position(|p| p.id == id)).flatten();
                if id != 0 && at.is_none() {
                    sink.trace(format!(
                        "IOP| step {step} a response names exchange {id:#x}, which no posted record has: taken as the oldest's"
                    ));
                }
                let at = at.or((!iop.posted.is_empty()).then_some(0));
                let Some(at) = at else {
                    // No record is out with the guest, so no page is: every page out is a
                    // posted record's, and is released with it.
                    if !iop.inbound_pages.is_empty() {
                        iop.inbound_pages.clear();
                        iop.pages_wait = None;
                    }
                    sink.trace("the guest took the inbound record (form 0x02)".to_string());
                    return;
                };
                let p = iop.take_posted(at);
                let buffer = mem.read_vec(p.base, p.len).unwrap_or_default();
                let stored = door.ext_stored();
                let mut ext = None;
                let mut reply = Vec::new();
                match p.exchange {
                    Some((_, reply_len)) => {
                        if stored {
                            let mut e = [0u8; 16];
                            if mem.read(p.base.offset(ANSWER_EXT_AT.value() as u64), &mut e).is_ok() {
                                ext = Some(e);
                            }
                        }
                        reply = mem.read_vec(p.base.offset(ANSWER_REPLY_AT.value() as u64), reply_len).unwrap_or_default();
                    }
                    None if stored => sink.trace(format!(
                        "IOP| step {step} a response says it stored an extended status for a record that named no place for one: wire {}",
                        door.wire.iter().map(|b| format!("{b:02x}")).collect::<String>()
                    )),
                    None => {}
                }
                let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
                match (p.exchange, ext) {
                    (Some((id, _)), Some(e)) => sink.trace(format!(
                        "IOP| step {step} the guest answered exchange {id:#x}: wire {}, extended status {}",
                        hex(&door.wire),
                        hex(&e)
                    )),
                    (Some((id, _)), None) => sink.trace(format!(
                        "IOP| step {step} the guest took exchange {id:#x} with no extended status: wire {}",
                        hex(&door.wire)
                    )),
                    _ => sink.trace("the guest took the inbound record (form 0x02)".to_string()),
                }
                if let Some(ioa) = iop.ioas.get_mut(p.owner) {
                    ioa.inbound_taken(&Taken { conn: p.conn, step, wire: &door.wire, buffer: &buffer, ext, reply: &reply });
                    for n in ioa.drain_notes() {
                        sink.note(n);
                    }
                }
                return;
            }
            Form::Refused => {
                refused(iop, door, step, sink);
                return;
            }
            Form::ErrorResponse => {
                error_response(iop, door, step, mem, sink);
                return;
            }
            Form::StorageAvailable => {
                storage_available(iop, door, step, mem, sink);
                return;
            }
            Form::QueueAvailable => {
                // The group has a receive request free: answer with a RestartQ, and only
                // then send it again what it refused, in order, ahead of anything newer.
                let group = door.group();
                iop.full_groups.retain(|g| *g != group);
                iop.restart_at.insert(group, u64::MAX);
                let mut front = vec![(restart_q(group), NO_OWNER, false)];
                let mut i = 0;
                while i < iop.refused.len() {
                    if iop.refused[i].0 == group {
                        let (_, r, u) = iop.refused.remove(i);
                        front.push((r, u, true));
                    } else {
                        i += 1;
                    }
                }
                iop.counters.restarts += 1;
                if sampled(iop.counters.restarts) {
                    sink.trace(format!(
                        "SPD| step {step}: the system has a receive request free for group {group:#04x} (form 0x0f, wire {}): RestartQ, then {} refused record(s) sent again (restart {})",
                        to_hex(&door.wire),
                        front.len() - 1,
                        iop.counters.restarts
                    ));
                }
                iop.inbound.splice(0..0, front);
                return;
            }
            Form::Other(f) => {
                if !iop.forms_declined.contains(&f) {
                    iop.forms_declined.push(f);
                    sink.trace(format!(
                        "SPD| step {step}: the first doorbell of form {f:#04x} (class {:#04x} unit {}), declined: wire {}",
                        wire::BTM_CLASS,
                        unit,
                        to_hex(&door.wire)
                    ));
                }
                decline(sink, iop, door, format!("form gate: page+3 = {f:#04x}, not 0x01"));
                return;
            }
            Form::Token => {}
        }

        // --- the IOMMU.  A fault HALTS: a decline is silent and reads exactly
        // like the guest never asking.
        let rrcb_real = match iop.iommu.resolve(mem, 0, door.token, None) {
            Ok(r) => r,
            Err(f) => {
                let idx = (door.token >> 12) & crate::iommu::INDEX_MASK;
                if iop.iommu.fault_allow.contains(&idx) {
                    decline(sink, iop, door, format!("TCE fault ALLOWED past: {f}"));
                } else {
                    halt(sink, door, None, &[], format!("IOMMU fault: {f}"));
                }
                return;
            }
        };

        // A bad read must name its own address: a token that resolves to
        // something that is not an RRCB yields request ids and descriptor types
        // that are really text, so every decline carries the token, the frame it
        // resolved to and the first bytes.
        let head = mem
            .read_vec(rrcb_real, 16)
            .map(|v| v.iter().map(|b| format!("{b:02x}")).collect::<String>())
            .unwrap_or_else(|_| "unreadable".into());
        let whence = format!(
            "token {:#x} -> {rrcb_real:?} (window {:?}), first 16 bytes {head}",
            door.token,
            iop.iommu.window(0)
        );
        let rrcb = match Rrcb::read(mem, rrcb_real, door.rrcb_len) {
            Ok(r) => r,
            Err(RrcbError::Unreadable { at }) => {
                decline(sink, iop, door, format!("RRCB at real {at:#x} unreadable"));
                return;
            }
            Err(e) => {
                decline(sink, iop, door, e.to_string());
                return;
            }
        };

        // --- validity: the tests a request must pass before it is a request.
        let id = rrcb.request_id();
        if id == 0 {
            decline(sink, iop, door, format!("request id reads 0 -- {whence}"));
            return;
        }
        if id & 0x5000 != 0 {
            decline(
                sink,
                iop,
                door,
                format!("request id {id:#x} has a 0x1000/0x4000 flag bit -- {whence}"),
            );
            return;
        }

        // --- what is being asked.  A request we cannot READ halts.
        let (code, block) = match rrcb.command(mem, &iop.iommu, 0) {
            Ok(v) => v,
            Err(e) => {
                halt(sink, door, None, &[], format!("the request block is UNREADABLE ({e}) -- {whence}"));
                return;
            }
        };
        let key = RequestKey { rrcb: rrcb_real.get(), command: code, id };

        // --- the lifecycle.
        if let Some(o) = iop.outstanding(&key) {
            let at = o.armed_at;
            decline(sink, iop, door, format!("re-ring of {key:?} still outstanding since step {at}"));
            return;
        }
        if let Some(&when) = iop.completed.get(&key) {
            // NOT a decline: the id was recycled, the doorbell is a new request.
            sink.trace(format!("recycled id {id:#x} (completed at step {when}) answered as a NEW request"));
        }

        // --- route and answer.
        let latency = iop.latency;
        let (kind, status, assign_conn, station_id, hold, blob) =
            match Self::answer(iop, &rrcb, code, &block, door, id, step, mem, sink) {
                Some(v) => v,
                None => return,
            };
        if iop.card_of_unit(unit).is_some() {
            iop.card_requests.insert(key, unit);
        }
        let ext_status = rrcb.ext_status();
        if hold == Some(PARKED) {
            let Some((ioa, ticket, segs)) = iop.parking.take() else { return };
            if let Some(at) = ext_status {
                iop.ext_status.insert(key, at);
            }
            sink.trace(format!(
                "IOP| step {step} conn {} id {id:#x} code {code:#06x} held: its controller answers it later (ticket {ticket})",
                door.conn
            ));
            iop.parked.push(Parked {
                ioa,
                ticket,
                owed: Owed {
                    key,
                    kind,
                    conn: door.conn,
                    status,
                    due: PARKED,
                    armed_at: step,
                    assign_conn,
                    station_id,
                    blob,
                    tries: 0,
                },
                segs,
            });
            iop.counters.answered += 1;
            return;
        }
        if let Some(at) = ext_status {
            iop.ext_status.insert(key, at);
        }
        let due = step + hold.unwrap_or(latency);
        sink.trace(format!(
            "CMD step {step} conn {} id {id:#x} code {code:#06x} -> status {status:#010x}{}{}",
            door.conn,
            match kind { Kind::Open => " (open)", Kind::Close => " (close)", Kind::Command => "" },
            match blob { Some(b) => format!(" reply {}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()), None => String::new() }
        ));

        iop.owed.push(Owed {
            key,
            kind,
            conn: door.conn,
            status,
            due,
            armed_at: step,
            assign_conn,
            station_id,
            blob,
            tries: 0,
        });
        iop.counters.answered += 1;
        self.scheduler.at(due);
    }

    /// Decide the answer.  `None` means the exchange ended here (halt/decline).
    #[allow(clippy::too_many_arguments)]
    fn answer(
        iop: &mut Iop,
        rrcb: &Rrcb,
        code: u16,
        block: &[u8],
        door: Doorbell,
        id: u32,
        step: u64,
        mem: &mut dyn GuestMemory,
        sink: &mut Outbox,
    ) -> Option<Decided> {
        // The IOP of its own the doorbell was rung to, if it was ([`CardIop`]): only its
        // controllers take its opens.
        let card = match door.to {
            Addressee::Unit { unit, .. } => iop.card_of_unit(unit),
            _ => None,
        };
        // IPCF open, on the default connection.
        if door.is_open() && code == ipcf::OPEN {
            let Some(sel) = ServiceSelector::of_block(block) else {
                halt(sink, door, Some(code), block, "the open block is shorter than its service selector".into());
                return None;
            };
            let local = u32::from_be_bytes([
                block[ipcf::open_block::LOCAL],
                block[ipcf::open_block::LOCAL + 1],
                block[ipcf::open_block::LOCAL + 2],
                block[ipcf::open_block::LOCAL + 3],
            ]);
            // a block too short to name an activation names none, as the IOP's own open does
            let activation = ipcf::activation_of_block(block).unwrap_or(u32::MAX);
            // The IOP's own connection opened again: every controller forgets what the
            // commands before it set up, before the new connection is answered.
            if sel == ServiceSelector::IOP_CONTROL && activation != ipcf::CONSOLE_ACTIVATION && card.is_none() {
                if iop.control_opens > 0 {
                    let forgotten = iop.start_over(step);
                    sink.trace(format!(
                        "IPCF: the IOP control connection is opened again at step {step} (open {}): the system is starting over with the IOP, and its controllers are reset ({forgotten})",
                        iop.control_opens + 1
                    ));
                }
                iop.control_opens += 1;
            }
            // An open the first controller to claim it claims by its activation alone (a LAN
            // port's task layer) is that controller's; every other open goes by its service.
            if let Some(cid) = open_to_activation(iop, card, local, sel, activation, block, step, sink) {
                return Some((Kind::Open, STATUS_OPEN.value(), Some(cid), None, None, None));
            }

            let ioa = iop.ioas.iter().position(|a| a.card() == card && a.accepts(sel));
            let cid = iop.conns.open(local, sel, ioa, step);
            let unit = ipcf::unit_of_block(block);
            let bound = ioa.and_then(|i| iop.ioas[i].connection_opened(cid, sel, unit));
            let hex: String = block.iter().map(|b| format!("{b:02x}")).collect();
            sink.trace(format!(
                "IPCF open at step {step}: local token {local:#x}, service {:#06x}/{:#06x} unit {} -> connection {cid} ({}){}; block {hex}",
                sel.service,
                sel.qualifier,
                unit.map(|u| format!("{u:#06x}")).unwrap_or_else(|| "-".into()),
                ioa.map(|i| iop.ioas[i].name()).unwrap_or_else(|| "NO controller accepts it".into()),
                bound.map(|b| format!(", {b}")).unwrap_or_default()
            ));
            return Some((Kind::Open, STATUS_OPEN.value(), Some(cid), None, None, None));
        }
        if door.is_open() && ipcf::is_close(code) {
            let target = rrcb.target_conn();
            let tgt = u32::from_be_bytes([
                *block.get(4).unwrap_or(&0),
                *block.get(5).unwrap_or(&0),
                *block.get(6).unwrap_or(&0),
                *block.get(7).unwrap_or(&0),
            ]);
            let which = if iop.conns.get(tgt).is_some() { tgt } else { target };
            if code == ipcf::CLOSE_COMPLETE {
                if let Some(ix) = iop.conns.get(which).and_then(|c| c.ioa) {
                    iop.ioas[ix].connection_closed(which);
                }
                iop.conns.retire(which);
                let before = iop.parked.len();
                iop.parked.retain(|p| p.owed.conn != which);
                let (owed, parked) = (&iop.owed, &iop.parked);
                iop.ext_status.retain(|k, _| owed.iter().any(|o| o.key == *k) || parked.iter().any(|p| p.owed.key == *k));
                iop.card_requests.retain(|k, _| owed.iter().any(|o| o.key == *k) || parked.iter().any(|p| p.owed.key == *k));
                if iop.parked.len() < before {
                    sink.trace(format!(
                        "{} held command(s) on connection {which} dropped unanswered: it closed at step {step}",
                        before - iop.parked.len()
                    ));
                }
                iop.release_closed(which, step, sink);
            } else {
                iop.conns.closing(which, step);
            }
            sink.trace(format!("IPCF close {code:#06x} of connection {which} at step {step}"));
            return Some((Kind::Close, STATUS_OPEN.value(), None, None, None, None));
        }

        // An ordinary command: it belongs to the connection it arrived on.
        let Some(conn) = iop.conns.get(door.conn).cloned() else {
            sink.trace(format!(
                "SPD| step {step}: command {code:#06x} on connection {:#x}, which is not open: declined, block {}",
                door.conn,
                to_hex(&block[..block.len().min(0x40)])
            ));
            decline(sink, iop, door, format!("command {code:#06x} on unknown connection {:#x}", door.conn));
            return None;
        };
        let Some(ioa_ix) = conn.ioa else {
            halt(sink, door, Some(code), block,
                 format!("connection {} (service {:#06x}/{:#06x}) has no controller: command {code:#06x} unanswerable",
                         conn.id, conn.selector.service, conn.selector.qualifier));
            return None;
        };

        let (data_out, skipped) = rrcb.data_out_reporting(mem, &iop.iommu, 0, DATA_OUT_CAP);
        for s in &skipped {
            sink.trace(format!("{code:#06x}: {s}"));
        }
        if iop.provenance {
            sink.push(Event::Provenance(Provenance::Command {
                code,
                conn: door.conn,
                request_id: id,
                step,
                block: block.to_vec(),
                sources: rrcb.data_out_sources(mem, &iop.iommu, 0),
            }));
        }
        // The DATA-IN sink: the 0x4800 buffers, in descriptor order, each the real
        // storage it occupies page by page through the window (`Iommu::pieces`) -- and,
        // in the same walk, THE PAGE-CROSSING COUNT: how many 4 KB boundaries each
        // span crosses and how many of those land on an entry that does not continue
        // the page, so the buffer is more than one piece of real storage.
        let mut segs = Vec::new();
        let buffers = rrcb.buffers(mem, &iop.iommu, 0);
        for (kind, len, token, pieces) in buffers {
            let (cross, bad) = iop.iommu.span_crossings(mem, 0, token, len as usize);
            iop.counters.dma_ops += 1;
            if cross > 0 {
                iop.counters.dma_crossings += 1;
                iop.counters.dma_crossed_pages += cross as u64;
                if bad > 0 {
                    iop.counters.dma_discontiguous += 1;
                    sink.trace(format!(
                        "DMA CROSSING step {step}: type {kind:#06x} len {len:#x} token {token:#x} runs past its TCE \
                         page across {cross} boundary(ies), {bad} of them onto an entry that does NOT continue the \
                         page: moved page by page"
                    ));
                }
            }
            if kind == desc_type::IOP_FILLS {
                // A buffer whose token does not resolve is simply not offered, and one
                // with a page that does not resolve is offered up to that page: the
                // controller sees a shorter sink, never a wrong address.
                match pieces {
                    Ok(p) => segs.push(p),
                    Err((p, f)) => {
                        let held: usize = p.iter().map(|x| x.1).sum();
                        sink.trace(format!(
                            "{code:#06x}: DATA-IN len {len:#x} token {token:#x} offered as {held:#x} byte(s): {f}"
                        ));
                        if !p.is_empty() {
                            segs.push(p);
                        }
                    }
                }
            }
        }
        let cmd = Command {
            code,
            block,
            data_out: &data_out,
            conn: door.conn,
            selector: conn.selector,
            activation: conn.activation,
            request_id: id,
            step,
        };
        let held_segs = segs.clone();
        let mut data_in = DataIn::scattered(segs, mem);
        let outcome = iop.ioas[ioa_ix].command(&cmd, &mut data_in);
        for n in iop.ioas[ioa_ix].drain_notes() {
            sink.note(n);
        }
        let wrote = data_in.written();
        let digest = data_in.digest();
        let head = data_in.head().to_vec();
        drop(data_in);
        if wrote > 0 {
            sink.push(Event::Filled { code, bytes: wrote as u64, digest, head });
        }
        match outcome {
            Outcome::Complete { status } => {
                sink.metric("bus.command", 1);
                if wrote > 0 {
                    sink.trace(format!("{code:#06x}: {wrote:#x} byte(s) filled into the guest's DATA-IN"));
                }
                Some((Kind::Command, status, None, None, None, None))
            }
            Outcome::CompleteWith { status, reply } => {
                sink.metric("bus.command", 1);
                match reply {
                    Reply::StationId(id) => Some((Kind::Command, status, None, Some(id), None, None)),
                    Reply::Blob(b) => Some((Kind::Command, status, None, None, None, Some(b))),
                }
            }
            Outcome::Defer { steps, status } => {
                // A long command on real hardware (0x0f00 Initialize; DST
                // estimates 16 minutes).  The op-end is HELD; a progress query
                // issued meanwhile is a separate exchange and answers normally.
                sink.trace(format!("{code:#06x} is a long command: op-end held {steps} steps"));
                Some((Kind::Command, status, None, None, Some(steps), None))
            }
            Outcome::Pending { ticket } => {
                iop.parking = Some((ioa_ix, ticket, held_segs));
                Some((Kind::Command, 0, None, None, Some(PARKED), None))
            }
            Outcome::Decline(why) => {
                decline(sink, iop, door, why);
                None
            }
            Outcome::Halt(why) => {
                halt(sink, door, Some(code), block, why);
                None
            }
        }
    }

    /// A deadline arrived: post what is due.
    ///
    /// ONE RECORD PER EXTERNAL INTERRUPT.  The guest drains every occupied slot
    /// under the FIRST interrupt; a second interrupt raised for a record already
    /// drained finds only a free slot, and the system ends with the interrupt
    /// stack invalid (SRC `80D34320`).  An interrupt is never raised without a
    /// record behind it.
    ///
    /// So a unit posts at most one record per tick and asks to be ticked again
    /// at `step + 1`; the machine holds that tick until the external it just
    /// raised has been delivered and the guest has finished with it.  Coalescing
    /// several records under one raise would also be correct, since the guest
    /// drains every occupied slot.
    pub fn tick(&mut self, step: u64, mem: &mut dyn GuestMemory, sink: &mut Outbox) {
        self.scheduler.clear();
        self.sit_tick(step, sink);
        self.time_out_tick(step, sink);
        let xirr = self.xirr();
        for iop in self.units.iter_mut() {
            let mut raised = false;
            // Controllers that speak first.
            let mut pending: Vec<(InboundRecord, u8)> = Vec::new();
            let mut done: Vec<(usize, Completion)> = Vec::new();
            let backlog = iop.backlog();
            let card_units: Vec<(u8, BusUnit)> = iop.cards.iter().filter_map(|k| k.unit.map(|u| (k.card, u))).collect();
            for (ix, ioa) in iop.ioas.iter_mut().enumerate() {
                ioa.inbound_queued(backlog + pending.len());
                // an IOP of its own's records name its unit as their sender
                let from = ioa.card().and_then(|c| card_units.iter().find(|(k, _)| *k == c).map(|(_, u)| *u));
                for r in ioa.tick(step) {
                    // The buffer is written at the base of ONE page of the window, and may
                    // not fill it: the system halts on a message of the whole page.  A buffer
                    // that would, or would run over whatever the guest keeps in the next page,
                    // sends its trailing in-line data out of line, as spill; one with none to
                    // move is never written, never posted: the run halts, naming the controller.
                    let mut r = r;
                    if r.from_unit.is_none() {
                        r.from_unit = from;
                    }
                    move_out_of_line(&mut r);
                    if first_page_len(&r) > PAGE_LEN {
                        sink.push(Event::Halt(Halt::new(format!(
                            "{}: an inbound record of {} bytes for connection {} is longer than the \
                             {PAGE_LEN}-byte page it would be written into; not posted ({})",
                            ioa.name(),
                            first_page_len(&r),
                            r.conn,
                            r.why
                        ))));
                        continue;
                    }
                    if first_page_len(&r) > IN_LINE_MAX.value() {
                        sink.push(Event::Halt(Halt::new(format!(
                            "{}: an inbound record of {} bytes in line for connection {} fills the \
                             {PAGE_LEN}-byte page it would be written into (at most {}) and ends with no \
                             in-line data to send out of line; not posted ({})",
                            ioa.name(),
                            first_page_len(&r),
                            r.conn,
                            IN_LINE_MAX.value(),
                            r.why
                        ))));
                        continue;
                    }
                    // A record with spill takes all its pages at once, from the storage the
                    // system gives: one needing more than the unit ever asks for could never
                    // go.  Nor does one the system answers carry spill: its reply area and
                    // extended status are carved from its first page.
                    if !r.spill.is_empty() {
                        let pages = 1 + spill_pages(&r);
                        let why = if r.buffer.is_empty() {
                            Some("it has spill and no buffer to name it".to_string())
                        } else if r.answer.is_some() {
                            Some("it asks for an answer, and an answer's storage is carved from its one page".to_string())
                        } else if pages > STORAGE_PAGES_MAX {
                            Some(format!(
                                "it needs {pages} pages ({} bytes out of line), more than the {STORAGE_PAGES_MAX} pages of storage the unit asks the system for",
                                r.spill.len()
                            ))
                        } else {
                            None
                        };
                        if let Some(why) = why {
                            sink.push(Event::Halt(Halt::new(format!(
                                "{}: an inbound record for connection {} cannot be posted: {why}; not posted ({})",
                                ioa.name(),
                                r.conn,
                                r.why
                            ))));
                            continue;
                        }
                    }
                    // A record the system answers names storage in its own page for the
                    // answer: its buffer must end before the reply area, the reply area
                    // before the extended status.
                    if let Some(a) = r.answer {
                        let d = a.reply_desc_at;
                        let reply_len = match d {
                            Some(d) => r.buffer.get(d + 2..d + 4).map(|h| u16::from_be_bytes([h[0], h[1]]) as usize),
                            None => Some(0),
                        };
                        let room = (ANSWER_EXT_AT.value() - ANSWER_REPLY_AT.value()) as usize;
                        if r.buffer.len() > ANSWER_REPLY_AT.value() as usize
                            || r.buffer.len() < 0x18
                            || d.is_some_and(|d| d + 8 > r.buffer.len())
                            || reply_len.map_or(true, |n| n > room)
                        {
                            sink.push(Event::Halt(Halt::new(format!(
                                "{}: a record for connection {} asks for an answer, and its {}-byte buffer, reply-area descriptor at {:?} ({:?} bytes) do not fit the page's layout (buffer below {:#x}, reply area at most {room:#x}); not posted ({})",
                                ioa.name(),
                                r.conn,
                                r.buffer.len(),
                                a.reply_desc_at,
                                reply_len,
                                ANSWER_REPLY_AT.value(),
                                r.why
                            ))));
                            continue;
                        }
                    }
                    // The record's owner rides with it: its response is the owner's to see.
                    pending.push((r, ix as u8));
                }
                done.extend(ioa.completions().into_iter().map(|c| (ix, c)));
                for n in ioa.drain_notes() {
                    sink.note(n);
                }
            }
            iop.inbound.extend(pending.into_iter().map(|(r, owner)| (r, owner, false)));
            // Held commands their controllers have now answered: write their DATA-IN and
            // owe their op-ends from this step.
            for (ix, c) in done {
                let Some(at) = iop.parked.iter().position(|p| p.ioa == ix && p.ticket == c.ticket) else {
                    sink.trace(format!(
                        "a completion for ticket {} names no held command (its connection closed?): dropped",
                        c.ticket
                    ));
                    continue;
                };
                let p = iop.parked.remove(at);
                let mut o = p.owed;
                if !c.data_in.is_empty() {
                    let mut data_in = DataIn::scattered(p.segs, mem);
                    let room = data_in.capacity();
                    let wrote = data_in.put(&c.data_in);
                    let (digest, head) = (data_in.digest(), data_in.head().to_vec());
                    drop(data_in);
                    if wrote < c.data_in.len() {
                        sink.trace(format!(
                            "{:#06x} completed with {:#x} bytes of DATA-IN; the guest offered {room:#x}: cut",
                            o.key.command,
                            c.data_in.len()
                        ));
                    }
                    sink.push(Event::Filled { code: o.key.command, bytes: wrote as u64, digest, head });
                }
                o.status = c.status;
                match c.reply {
                    Some(Reply::StationId(id)) => o.station_id = Some(id),
                    Some(Reply::Blob(b)) => o.blob = Some(b),
                    None => {}
                }
                o.due = step;
                sink.trace(format!(
                    "IOP| step {step} id {:#x} code {:#06x} held since step {} -> status {:#010x}{}",
                    o.key.id,
                    o.key.command,
                    o.armed_at,
                    o.status,
                    match o.blob { Some(b) => format!(" reply {}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()), None => String::new() }
                ));
                iop.owed.push(o);
            }
            // A backstop against a spin, not a path: every `None` from `inbound_pages_for`
            // sets the page wait past this step, so `next_postable` never offers the record
            // that found no page again in this tick.  Should that wait ever not be set, the
            // record is picked again at once, and the tick ends here rather than spin.
            let mut no_page_for: Option<usize> = None;
            while let Some((at, (r, owner))) = iop.next_postable(step) {
                if !iop.ring.programmed() || raised {
                    break;
                }
                // The bus ADDRESSES what the controller composed.  The buffer
                // goes into a page of the unit's own IOMMU window, and the record
                // carries that page's token and the connection's LOCAL token as
                // the connection key: both are facts the bus already holds.
                let mut msgdata = r.msgdata.clone();
                let mut page = None;
                if !r.buffer.is_empty() {
                    // Every page out with the guest: nothing frees one but a response, which
                    // lifts the wait; until then only records without a buffer go, and the
                    // deadline is a look again, never a busy loop.
                    if no_page_for == Some(at) {
                        break;
                    }
                    // A record with spill takes every page it needs at once, or none.
                    let Some(pages) = inbound_pages_for(iop, 1 + spill_pages(&r), &r, step, mem, sink) else {
                        no_page_for = Some(at);
                        continue;
                    };
                    no_page_for = None;
                    let (idx, token, base) = pages[0];
                    mem.note("inbound");
                    let mut buffer = r.buffer.clone();
                    if !r.spill.is_empty() {
                        // The first page names the rest: one out-of-line data descriptor per
                        // page, after the records that go in line; the message's length is
                        // the whole of it.
                        buffer.resize((buffer.len() + 7) & !7, 0);
                        for (chunk, page) in r.spill.chunks(PAGE_LEN).zip(&pages[1..]) {
                            buffer.extend_from_slice(&[OUT_OF_LINE_DATA.value(), 0]);
                            buffer.extend_from_slice(&(chunk.len() as u16).to_be_bytes());
                            buffer.extend_from_slice(&page.1.to_be_bytes());
                        }
                        if msgdata.len() >= MLEN_AT + 2 {
                            msgdata[MLEN_AT..MLEN_AT + 2].copy_from_slice(&(buffer.len() as u16).to_be_bytes());
                        }
                        iop.counters.multi_page += 1;
                        if sampled(iop.counters.multi_page) {
                            sink.trace(format!(
                                "SPD| step {step}: a record of {} bytes in line and {} out of line for connection {} takes {} pages {:x?} ({}; multi-page record {})",
                                buffer.len(),
                                r.spill.len(),
                                r.conn,
                                pages.len(),
                                pages.iter().map(|p| p.0).collect::<Vec<_>>(),
                                r.why,
                                iop.counters.multi_page
                            ));
                        }
                    }
                    let mut exchange = None;
                    // Every request names itself at its header's +0x0c: the system echoes it at
                    // +4 of its response and of its refusal (form 0x82), which is how the unit
                    // knows which request.
                    iop.last_exchange = iop.last_exchange.wrapping_add(1).max(1);
                    let id = iop.last_exchange;
                    let named = r.answer.is_some()
                        || buffer.get(ANSWER_ID_AT..ANSWER_ID_AT + 4).is_some_and(|w| w == [0; 4]);
                    if named {
                        buffer[ANSWER_ID_AT..ANSWER_ID_AT + 4].copy_from_slice(&id.to_be_bytes());
                    }
                    if let Some(a) = r.answer {
                        // The header also names where the extended status goes; the
                        // reply-area descriptor names the reply area: both in this page,
                        // cleared, so nothing the page held before reads as an answer.
                        let ext = token.wrapping_add(ANSWER_EXT_AT.value());
                        buffer[ANSWER_EXT_ADDR_AT..ANSWER_EXT_ADDR_AT + 4].copy_from_slice(&ext.to_be_bytes());
                        let mut reply_len = 0;
                        if let Some(d) = a.reply_desc_at {
                            reply_len = u16::from_be_bytes([buffer[d + 2], buffer[d + 3]]) as usize;
                            let reply = token.wrapping_add(ANSWER_REPLY_AT.value());
                            buffer[d + 4..d + 8].copy_from_slice(&reply.to_be_bytes());
                        }
                        let tail = PAGE_LEN - ANSWER_REPLY_AT.value() as usize;
                        let _ = mem.write(base.offset(ANSWER_REPLY_AT.value() as u64), &vec![0u8; tail]);
                        exchange = Some((id, reply_len));
                    }
                    let unwritable = std::iter::once((idx, base, &buffer[..]))
                        .chain(r.spill.chunks(PAGE_LEN).zip(&pages[1..]).map(|(c, p)| (p.0, p.2, c)))
                        .find_map(|(i, at, bytes)| mem.write(at, bytes).is_err().then_some(i));
                    if let Some(i) = unwritable {
                        sink.push(Event::Declined(Decline {
                            reason: format!("the inbound buffer page {i} is unwritable"),
                            wire: None,
                        }));
                        break;
                    }
                    if msgdata.len() >= 12 {
                        msgdata[4..8].copy_from_slice(&token.to_be_bytes());
                        let key = iop.conns.get(r.conn).map_or(0, |c| c.local);
                        msgdata[8..12].copy_from_slice(&key.to_be_bytes());
                    }
                    for &(idx, _, base) in &pages {
                        if !iop.owned_pages.contains(&idx) && !iop.given_pages.contains(&idx) {
                            iop.owned_pages.push(idx);
                        }
                        if iop.owned_pages.contains(&idx) {
                            // What the page holds now, to know it is still the unit's when it is next taken.
                            if let Ok(v) = mem.read_vec(base, MARK_LEN) {
                                let mut head = [0u8; MARK_LEN];
                                head.copy_from_slice(&v);
                                iop.owned_marks.retain(|m| m.0 != idx);
                                iop.owned_marks.push((idx, base.get(), head));
                            }
                        }
                    }
                    page = Some(PostedRecord {
                        owner: owner as usize,
                        conn: r.conn,
                        base,
                        len: buffer.len(),
                        pages: pages.iter().map(|p| p.0).collect(),
                        exchange,
                        id: if named { id } else { 0 },
                        seq: 0,
                        record: r.clone(),
                    });
                }
                let rec = ring::compose_inbound(
                    iop.ring.geometry.stride as usize,
                    r.from_unit.unwrap_or_else(|| iop.inbound_unit.value()),
                    r.class,
                    r.mtype,
                    &msgdata,
                );
                match iop.ring.post(mem, &rec) {
                    Ok(slot) => {
                        // The page is out with the guest from now, and only if the record is:
                        // a record the ring had no slot for takes a page again when it goes.
                        iop.counters.inbound += 1;
                        let seq = iop.counters.inbound;
                        if let Some(mut p) = page {
                            p.seq = seq;
                            iop.inbound_pages.extend_from_slice(&p.pages);
                            iop.posted.push(p);
                        }
                        if is_restart_q(&r) {
                            iop.restart_at.insert(r.msgdata[7], seq);
                        }
                        iop.inbound.remove(at);
                        iop.last_inbound_post = step;
                        iop.last_activity = step;
                        if iop.provenance {
                            sink.push(Event::Provenance(Provenance::Inbound { seq, slot, conn: r.conn, step, why: r.why.clone() }));
                        }
                        sink.push(Event::Posted { slot, kind: "inbound", request_id: 0, status: 0, record: rec });
                        sink.push(Event::RaiseExternal { xirr });
                        raised = true;
                    }
                    Err(_) => {
                        // The slot is busy: look again, never drop.
                        self.scheduler.at(step + iop.poll);
                        break;
                    }
                }
            }
            // Records waiting and none posted for a long while: say once why, whole.
            if iop.inbound.is_empty() || raised {
                iop.stall_noted = false;
            } else if !iop.stall_noted && step.saturating_sub(iop.last_inbound_post) > INBOUND_STALL {
                iop.stall_noted = true;
                sink.trace(format!(
                    "SPD| step {step}: {} inbound record(s) wait and none was posted since step {}: {} may go now; {} page(s) out with the guest, {} given, {} taken by scanning; page wait {:?}; refusing groups {:?} ({} held); storage {:?}; ring {}",
                    iop.inbound.len(),
                    iop.last_inbound_post,
                    iop.inbound.iter().filter(|(r, _, _)| iop.postable(r, step)).count(),
                    iop.inbound_pages.len(),
                    iop.given_pages.len(),
                    iop.owned_pages.len(),
                    iop.pages_wait,
                    iop.full_groups,
                    iop.refused.len(),
                    iop.storage,
                    if iop.ring.programmed() { "programmed" } else { "NOT programmed" },
                ));
            }
            if iop.ring.programmed() {
                // A record that may go is looked at again soon; one waiting for a page, at
                // the wait's end; one whose group is refusing, when the system says so (its
                // doorbell ticks the bus).
                if iop.inbound.iter().any(|(r, _, _)| iop.postable(r, step)) {
                    self.scheduler.at(step + if raised { 1 } else { iop.poll });
                } else if let Some(until) = iop.pages_wait.filter(|_| !iop.inbound.is_empty()) {
                    self.scheduler.at(until.max(step + 1));
                }
            }

            // Flow-control completions that have come due, first: the guest
            // reads them as "your message was taken".
            while iop.suopc_due.first().map(|s| s.due <= step).unwrap_or(false) {
                if !iop.ring.programmed() || raised {
                    break;
                }
                let stride = iop.ring.geometry.stride as usize;
                let form = iop.suopc_due[0].form;
                let (kind, rec) = match form {
                    SuopcForm::Taken => ("suopc", ring::compose_suopc(stride, 0x03)),
                    SuopcForm::DirectSelect(status) => ("direct-select", ring::compose_direct_select(stride, status)),
                    SuopcForm::DmaComplete => ("ssopc", ring::compose_ssopc(stride, 0x03)),
                };
                match iop.ring.post(mem, &rec) {
                    Ok(slot) => {
                        // a select no card answered ends in a bus time-out, at the next tick
                        if form == SuopcForm::DirectSelect(ring::DirectSelectStatus::Absent) {
                            self.access.time_out.due = true;
                            self.scheduler.at(step + 1);
                        }
                        iop.suopc_due.remove(0);
                        iop.counters.suopc += 1;
                        iop.last_activity = step;
                        sink.push(Event::Posted {
                            slot,
                            kind,
                            request_id: 0,
                            status: 0,
                            record: rec,
                        });
                        sink.push(Event::RaiseExternal { xirr });
                        raised = true;
                    }
                    Err(_) => {
                        self.scheduler.at(step + iop.poll);
                        break;
                    }
                }
            }
            if let Some(s) = iop.suopc_due.first() {
                self.scheduler.at(s.due.max(step + 1));
            }
            // The walked IOP's null load: its OLC once the load's time has passed.
            if let InstallPhase::Loading { olc_at } = iop.install {
                if step >= olc_at {
                    sink.trace(format!("SPD| IOP| step {step}: unit {}: the null load is complete -- the unit's OLC (class {:#04x} type {:#04x})", iop.unit, wire::IPL_CLASS, IplMessage::Olc.kind()));
                    iop.maint_acks.push_back((iop.counters.suopc, iop_olc(iop.unit)));
                    // the card's service processor, re-IPLed with its IOP, asks for its PIT (no
                    // data to move); the system takes it idle or waiting
                    sink.trace(format!("SPD| SP| step {step}: unit {}: the service processor's PIT request (class {:#04x} type 0x57 +2 0x01, no data)", iop.unit, wire::MAINT_CLASS));
                    iop.maint_acks.push_back((iop.counters.suopc, SpPitStep::PitRequest.record(iop.unit)));
                    iop.install = InstallPhase::Loaded;
                } else {
                    self.scheduler.at(olc_at);
                }
            }
            // An IOP of its own's load: its OLC once the load's time has passed.
            for k in 0..iop.cards.len() {
                let InstallPhase::Loading { olc_at } = iop.cards[k].install else { continue };
                if step < olc_at {
                    self.scheduler.at(olc_at);
                    continue;
                }
                let (card, unit) = (iop.cards[k].card, iop.cards[k].unit.unwrap_or_default());
                sink.trace(format!("SPD| IOP| step {step}: card {card} unit {unit}: its load is complete -- the card's OLC (class {:#04x} type {:#04x})", wire::IPL_CLASS, IplMessage::Olc.kind()));
                iop.maint_acks.push_back((iop.counters.suopc, iop_olc(unit)));
                iop.cards[k].install = InstallPhase::Loaded;
            }
            // Maintenance answers whose message's completion has posted go to the front of the
            // queue, behind those already there, in order.
            let mut acks = 0;
            while iop.maint_acks.front().is_some_and(|(after, _)| iop.counters.suopc >= *after) {
                let Some((_, r)) = iop.maint_acks.pop_front() else { break };
                let at = iop.inbound.iter().take_while(|(q, _, _)| q.class == wire::MAINT_CLASS).count();
                iop.inbound.insert(at, (r, iop.unit.number(), false));
                acks += 1;
            }
            if acks > 0 {
                self.scheduler.at(step + 1);
            }

            // Answers that have come due.
            let stride = iop.ring.geometry.stride as usize;
            let mut i = 0;
            while i < iop.owed.len() {
                if iop.owed[i].due > step || raised {
                    i += 1;
                    continue;
                }
                let o = iop.owed[i].clone();
                let rec = OpEnd {
                    unit: iop.card_requests.get(&o.key).copied().unwrap_or(iop.unit),
                    request_id: o.key.id,
                    status: o.status,
                    assign_conn: o.assign_conn,
                    station_id: o.station_id,
                    blob: o.blob,
                }
                .compose(stride);
                // The reply, also where the request named its extended status: the system that
                // reads it there and not from the op-end (V4R1) finds it before the op-end.
                if rec[ring::OFF_REPLY_GATE] & 0x80 != 0 {
                    if let Some(&at) = iop.ext_status.get(&o.key) {
                        let reply = &rec[ring::OFF_REPLY_BLOB..ring::OFF_REPLY_BLOB + ring::REPLY_BLOB_LEN];
                        mem.note("data-in");
                        if let Err(e) = store_through_window(mem, &iop.iommu, at, reply) {
                            sink.trace(format!("op-end of {:#x}: its reply is not stored at the extended status {at:#x}: {e}", o.key.id));
                        }
                    }
                }
                match iop.ring.post(mem, &rec) {
                    Ok(slot) => {
                        iop.owed.remove(i);
                        iop.ext_status.remove(&o.key);
                        iop.card_requests.remove(&o.key);
                        iop.completed.insert(o.key, step);
                        iop.counters.posted += 1;
                        iop.last_activity = step;
                        // The doorbell-to-op-end gap: what the busy window has
                        // to cover.
                        let gap = step.saturating_sub(o.armed_at);
                        if gap > iop.counters.max_answer_gap {
                            iop.counters.max_answer_gap = gap;
                        }
                        sink.push(Event::Posted {
                            slot,
                            kind: match o.kind {
                                Kind::Open => "open",
                                Kind::Close => "close",
                                Kind::Command => "command",
                            },
                            request_id: o.key.id,
                            status: o.status,
                            record: rec,
                        });
                        sink.push(Event::RaiseExternal { xirr });
                        raised = true;
                    }
                    Err(ring::RingError::SlotBusy { .. }) => {
                        iop.owed[i].tries += 1;
                        self.scheduler.at(step + iop.poll);
                        i += 1;
                    }
                    Err(e) => {
                        // No ring, or one at storage that does not answer: no later look
                        // posts it, and retrying it would come round every step.  Stop the
                        // run once, and the op-end goes, so the unit is not left busy.
                        iop.owed.remove(i);
                        iop.ext_status.remove(&o.key);
                        iop.card_requests.remove(&o.key);
                        iop.counters.declined += 1;
                        sink.push(Event::Halt(Halt::new(format!(
                            "the op-end of request {:#x} (status {:#x}) is not posted, and never will be: {}",
                            o.key.id,
                            o.status,
                            match e {
                                ring::RingError::NotProgrammed => "the interrupt stack's base was never programmed (register 0x030018)".to_string(),
                                ring::RingError::Unwritable { slot } => format!("its slot {slot:#x} is storage the bus cannot read or write"),
                                ring::RingError::SlotBusy { .. } => unreachable!("handled above"),
                            }
                        ))));
                    }
                }
            }
            if let Some(next) = iop.owed.iter().map(|o| o.due).min() {
                self.scheduler.at(next.max(step + 1));
            }
            for ioa in iop.ioas.iter() {
                if let Some(d) = ioa.next_deadline() {
                    self.scheduler.at(d);
                }
                if let Some(d) = ioa.next_poll() {
                    self.scheduler.at_poll(d);
                }
            }
        }
    }

    pub fn next_deadline(&self) -> Option<u64> {
        self.scheduler.next_deadline()
    }

    /// The earliest completion this bus OWES the guest: an op-end or a
    /// flow-control completion already decided and waiting for its due time.
    ///
    /// Unlike [`Self::next_deadline`] it leaves out slot-busy retries and
    /// the controllers' own deadlines, which are not something the guest is
    /// waiting on: a machine that completes owed work while the guest idles
    /// skips the bus's clock to THIS, and skipping to a periodic deadline would
    /// spin the host.
    pub fn next_owed(&self) -> Option<u64> {
        self.units
            .iter()
            .flat_map(|u| u.owed.iter().map(|o| o.due).chain(u.suopc_due.first().map(|s| s.due)))
            .min()
    }

    /// The step of the last thing any unit of this bus did.
    pub fn last_activity(&self) -> u64 {
        self.units.iter().map(|u| u.last_activity).max().unwrap_or(0)
    }

    /// **The bus's own busy signal**, which the machine's guest-idle throttle
    /// reads.  A busy signal belongs to the thing that is busy:
    ///
    ///   * a deadline is pending — the bus owes the guest something at a step
    ///     it has already named (an op-end, a flow-control completion, an
    ///     inbound record, a slot-busy retry, a controller's own deadline) --
    ///     not a controller's poll ([`Ioa::next_poll`]), which is only a look;
    ///   * a request is outstanding — answered but not yet posted, or composed
    ///     and waiting for a ring slot;
    ///   * or the unit did something within the last `window` steps.
    ///
    /// The third clause is what carries the guest across the gap between one
    /// exchange's op-end and the next doorbell; `window` is the caller's, and
    /// [`Counters::max_answer_gap`] is what a run checks it against.
    pub fn busy(&self, step: u64, window: u64) -> bool {
        if self.scheduler.work_deadline().is_some() {
            return true;
        }
        self.units
            .iter()
            .any(|u| u.work_pending() || step.saturating_sub(u.last_activity) < window)
    }

    /// Every declaration this bus asserts, for the run banner.
    pub fn declarations(&self) -> Vec<(String, String)> {
        let mut out = vec![(
            "bus.xirr".into(),
            format!("{:#x} ({}; bus number in bits 4..)", self.xirr(), XIRR_CLASS.source),
        )];
        for u in &self.units {
            out.push((
                format!("bus{}.unit{}.ccin", u.bus, u.unit),
                format!("{:#x} ({})", u.ccin.value(), u.ccin.source),
            ));
            out.push((
                format!("bus{}.unit{}.ring", u.bus, u.unit),
                match u.ring.base() {
                    Some(b) => format!("base {b:#x} learned from register 0x030018; stride {:#x}, size {:#x} declared",
                                       u.ring.geometry.stride, u.ring.geometry.size),
                    None => "not yet programmed by the host".into(),
                },
            ));
        }
        if self.sp.is_some() {
            for u in &self.units {
                out.push((
                    format!("bus{}.unit{}.install", u.bus, u.unit),
                    format!("{:?} at the first status read ({})", IOP_INSTALL_AT_IPL.value(), IOP_INSTALL_AT_IPL.source),
                ));
            }
        }
        out.push((
            "bus.status.completed".into(),
            format!("{:#010x} ({})", STATUS_COMPLETED.value(), STATUS_COMPLETED.source),
        ));
        out.push((
            "bus.status.nack".into(),
            format!("{:#010x} ({})", STATUS_NACK.value(), STATUS_NACK.source),
        ));
        out
    }
}

/// A flow-control completion owed: when, and which record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Suopc {
    pub due: u64,
    pub form: SuopcForm,
}

impl Suopc {
    pub fn taken(due: u64) -> Suopc {
        Suopc { due, form: SuopcForm::Taken }
    }
}

/// The record a flow-control completion is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuopcForm {
    /// "I have taken your message": [`ring::compose_suopc`] with the clean status.
    Taken,
    /// A direct-select's answer: the same record carrying the card's status
    /// ([`ring::compose_direct_select`]).
    DirectSelect(DirectSelectStatus),
    /// A DMA request's completion, the SSOPC ([`ring::compose_ssopc`]) with the clean status.
    DmaComplete,
}

/// A direct-select command, answered by the controller itself with one completion record
/// saying what the card it names holds.  The card-to-unit mapping is the service-processor
/// bus's (the one bus the machine has): card 1 is unit 1 -- the service processor's second
/// slot, and the IOP's card; a mask with no card is the service processor's own unit 0, the
/// UnitReset its unit's IPL sends; every other card is absent.  A `WriteAddress` assigns the
/// unit number in the doorbell's unit field, and the card answers it from then on -- the
/// address is not kept: no probe of this bus reads back an address other than unit 1's, which
/// is what card 1 answers already.
///
/// Not modelled: a slot walk of the service-processor bus that gives card 1 to the service
/// processor and card k unit k+1 -- the IOP, unit 1 here, would answer at a card of its own.
///
/// A card that holds an IOP of its own ([`CardIop`]) is present at its position.  Its messages
/// go by the unit a `WriteAddress` gives it; its status reports that unit only once the card is
/// enabled and given it again (0 before: the walk's first address does not stick, and the
/// system enables the card and addresses it once more), and reports it loaded once its install
/// has loaded it.  A UnitReset disables and unloads it.  (Inferred from the system's walk: a
/// card that reports the walk's first address is reset and probed until the system gives up.)
fn direct_select(iop: &mut Iop, door: Doorbell, cmd: DirectSelect, unit_field: BusUnit, sp_attached: bool, step: u64, sink: &mut Outbox) -> SuopcForm {
    let (card, board) = (door.card(), door.board());
    // A UnitReset of the IOP's card resets the IOP: it is no longer loaded, and the system's
    // installer loads it again (GLD, ISL, OLC).
    if cmd == DirectSelect::UnitReset && door.to.assigns().is_none() && card == Some(1) && iop.install != InstallPhase::Walked {
        sink.trace(format!("SPD| IOP| step {step}: unit {}: reset by a UnitReset of its card -- {:?} -> Walked (not loaded)", iop.unit, iop.install));
        iop.install = InstallPhase::Walked;
    }
    let loaded = iop.install.is_loaded();
    let own = card.and_then(|c| iop.cards.iter_mut().find(|k| k.card == c));
    let status = match (door.to.assigns(), card, own) {
        (assigns, _, Some(k)) => {
            match (cmd, assigns) {
                (DirectSelect::WriteAddress, Some(unit)) => {
                    k.unit = Some(unit);
                    if k.enabled {
                        k.reported = Some(unit);
                    }
                }
                (DirectSelect::Enable, _) => k.enabled = true,
                (DirectSelect::UnitReset, None) => {
                    if k.install != InstallPhase::Walked {
                        sink.trace(format!("SPD| IOP| step {step}: card {}: reset by a UnitReset -- {:?} -> Walked (not loaded)", k.card, k.install));
                    }
                    k.install = InstallPhase::Walked;
                    k.enabled = false;
                    k.reported = None;
                }
                _ => {}
            }
            DirectSelectStatus::Present { unit: k.reported.unwrap_or_default(), loaded: k.install.is_loaded() }
        }
        (Some(unit), _, None) => DirectSelectStatus::Present { unit, loaded },
        // The SP's own unit: the SP is running, so loaded.
        (None, None, None) if sp_attached => DirectSelectStatus::Present { unit: SpUnit::Unit0.unit(), loaded: true },
        // Card 1 is the service processor's second slot, unit 1.
        (None, Some(1), None) => DirectSelectStatus::Present { unit: SpUnit::Unit1.unit(), loaded },
        _ => DirectSelectStatus::Absent,
    };
    let rec = ring::compose_direct_select(iop.ring.geometry.stride as usize, status);
    sink.trace(format!(
        "SPD| SP| step {step}: direct-select {} ({:#04x}) unit {} card {} board {board}: {} -- completion {}",
        cmd.name(),
        cmd.class(),
        unit_field,
        card.map_or("none".to_string(), |c| c.to_string()),
        match status {
            DirectSelectStatus::Present { unit, loaded } =>
                format!("present as unit {unit}{}", if loaded { ", loaded" } else { "" }),
            DirectSelectStatus::Absent => "absent".to_string(),
        },
        to_hex(&rec[..0x20])
    ));
    SuopcForm::DirectSelect(status)
}

/// A record the unit `asked` answers a message with, queued to go once that message's own
/// flow-control completion has posted (the system ignores an answer that comes before it).
///
/// An answer always names as its sender (`[rec+0x08]`) the unit the message was addressed to:
/// the system files a waiter under that unit and routes an inbound record by its sender, so an
/// answer from any other unit reaches nobody -- V3R6 dropped the OLC answer and timed out on
/// every SRC's acknowledgement while they came from the IOP's unit.  The sender is not left to
/// the device-originated default ([`Iop::inbound_unit`]), which is for records nobody asked for.
fn answer_after_completion(iop: &mut Iop, asked: BusUnit, mut record: InboundRecord) {
    record.from_unit = Some(asked);
    let after = iop.counters.suopc + iop.suopc_due.len() as u64 + 1;
    iop.maint_acks.push_back((after, record));
}

/// The install of the walked IOP as the system drives it over the wire (after the slot walk
/// made card 1 unit 1): a GLD asks which LID the unit needs; an ISL orders the load; the unit
/// loads and announces OLC.  The direct-select
/// status the unit reports carries the loaded bit from then on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallPhase {
    /// Walked, nothing asked yet.
    Walked,
    /// The GLD answered with the unit's LID; the ISL is awaited.
    LidGiven,
    /// The ISL acknowledged; the unit "loads" (the modelled IOP runs no code) and announces OLC
    /// at `olc_at`, once the system has had the ack: an OLC sent with the ack would overtake it,
    /// and the system's loader takes an OLC in its ISL-ack state as the ISL failing.
    Loading { olc_at: u64 },
    /// The unit's OLC sent: loaded and running.
    Loaded,
    /// The BUIPs exchanged: the activate's bus parameters agreed.
    Initialized,
}

/// The BUIP's type byte (`+3`) in the transport's class.
const BUIP_TYPE: u8 = 0x0e;

/// The service-processor unit IPL message's type word (`+0x00..+0x03`): maintenance class, to
/// unit 1.
const SP_UNIT_IPL_TYPE_WORD: [u8; 4] = [0, 0, 0, 0x57];

/// The adjust-bus-parameters message's type byte (`+3`) in the transport's class.
const ADJUST_BUS_PARMS_TYPE: u8 = 0x0c;

/// The steps between the ISL ack and the unit's OLC: long enough for the system to take the
/// ack (its loader then waits up to 32 s); how long a real IOP takes to load is not modelled.
const IOP_LOAD_STEPS: u64 = 500_000;

/// The service processor's side of its re-IPL: on a unit flagged service processor, the
/// install ends with the system waiting for the SP's class-`0xCE` messages of type `0x57`,
/// `+2` the step: `+2 = 1` the PIT request (`+4` a DMA word, 0 = nothing to move, `+8` the
/// length in doublewords), and `+2 = 3` the re-IPL done, which completes the install.  (Any
/// other `+2` is logged as an I/O error and leaves the install to its timer.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpPitStep {
    /// The SP asks for its program-initiated transfer: nothing to move.
    PitRequest,
    /// The SP's answer to the system's PIT complete: its re-IPL is done.
    ReIplDone,
}

impl SpPitStep {
    const TYPE: u8 = 0x57;

    fn code(self) -> u8 {
        match self {
            SpPitStep::PitRequest => 0x01,
            SpPitStep::ReIplDone => 0x03,
        }
    }

    fn record(self, unit: BusUnit) -> InboundRecord {
        let mut data = vec![0u8; 12];
        data[2] = self.code();
        data[3] = Self::TYPE;
        InboundRecord {
            class: wire::MAINT_CLASS,
            mtype: Self::TYPE,
            msgdata: data,
            conn: wire::DEFAULT_CONN,
            why: format!("the service processor's {self:?} (type 0x57 +2 {:#04x})", self.code()),
            from_unit: Some(unit),
            ..Default::default()
        }
    }
}

/// The flag of an LFS (`+2`) that marks the load's last step (`0x40` every other).
const LFS_LAST: u8 = 0x80;

/// The message wrap: the IPL message (class [`wire::IPL_CLASS`]) of kind 0 a bus test sends a
/// unit it is about to install; the unit returns the system's own bytes, kind
/// [`IplMessage::MwAck`].
const MESSAGE_WRAP: u8 = 0x00;

/// A message to the unit of an IOP of its own ([`CardIop`]) that is not an IPCF request: its
/// install as the system drives it -- the message wrap answered with the system's own bytes, IPL
/// message 0x01 and each load step (LFS) with its ack (status 0), a GLD with the LID the card names, an ISL accepted and followed by the card's OLC once its
/// load's time has passed -- and the transport's BUIP and adjust-bus-parameters, echoed as the
/// IOP the load source is behind echoes them, its BUIP with the card's type.  `false` (and
/// declined) for anything else of the IPL and maintenance classes; `false` alone for an IPCF
/// request, which the bus transport answers.
fn card_message(iop: &mut Iop, card: u8, door: Doorbell, class: u8, step: u64, sink: &mut Outbox) -> bool {
    let Some(k) = iop.cards.iter().position(|k| k.card == card) else { return false };
    let unit = iop.cards[k].unit.unwrap_or_default();
    let kind = door.wire[wire::wire_off::FORM];
    let (mtype, msgdata, what) = match class {
        wire::IPL_CLASS => {
            let msg = IplMessage::of(kind);
            let mut data = vec![0u8; 12];
            let what = match msg {
                _ if kind == MESSAGE_WRAP => {
                    data.copy_from_slice(&door.wire);
                    data[3] = IplMessage::MwAck.kind();
                    "message wrap: the system's own bytes returned".to_string()
                }
                Some(IplMessage::Cf01) => {
                    data[3] = IplMessage::Cf01Ack.kind();
                    format!("{}: answered {}, status 0", IplMessage::Cf01.name(), IplMessage::Cf01Ack.name())
                }
                Some(IplMessage::Lfs) => {
                    data[3] = IplMessage::LfsAck.kind();
                    iop.cards[k].load_steps += 1;
                    let n = iop.cards[k].load_steps;
                    // `+2` bit 0x80 marks the load's last step: the card then starts what it
                    // was given and announces OLC, as after an ISL
                    if door.wire[2] & LFS_LAST != 0 {
                        iop.cards[k].install = InstallPhase::Loading { olc_at: step + IOP_LOAD_STEPS };
                        format!("{} {n}, the last: answered {}, status 0; the card's OLC follows in {IOP_LOAD_STEPS} steps", IplMessage::Lfs.name(), IplMessage::LfsAck.name())
                    } else if n > 1 {
                        // the steps between the first and the last answer alike, untraced
                        String::new()
                    } else {
                        format!("{} {n}: answered {}, status 0 (so is each step after it)", IplMessage::Lfs.name(), IplMessage::LfsAck.name())
                    }
                }
                Some(IplMessage::Gld) => {
                    data[3] = IplMessage::GldAck.kind();
                    data[4..8].copy_from_slice(&iop.cards[k].lid.value().to_be_bytes());
                    iop.cards[k].install = InstallPhase::LidGiven;
                    iop.cards[k].load_steps = 0;
                    format!("{}: the LID it needs, {:#010x}", IplMessage::Gld.name(), iop.cards[k].lid.value())
                }
                Some(IplMessage::Isl) => {
                    data[3] = IplMessage::IslAck.kind();
                    iop.cards[k].install = InstallPhase::Loading { olc_at: step + IOP_LOAD_STEPS };
                    format!("{}: accepted; the card's OLC follows in {IOP_LOAD_STEPS} steps", IplMessage::Isl.name())
                }
                _ => {
                    sink.trace(format!("SPD| IOP| step {step}: card {card} unit {unit}: IPL message kind {kind:#04x} (wire {}): declined", to_hex(&door.wire)));
                    decline(sink, iop, door, format!("card {card}: IPL message kind {kind:#04x}: not modelled"));
                    return false;
                }
            };
            (data[3], data, what)
        }
        wire::BTM_CLASS if kind == BUIP_TYPE => {
            // `+8..+11` the card's type, the type the system builds its hardware object by
            let mut buip = door.wire.to_vec();
            buip[8..12].copy_from_slice(&iop.cards[k].ccin.value().to_be_bytes());
            if iop.cards[k].install == InstallPhase::Loaded {
                iop.cards[k].install = InstallPhase::Initialized;
            }
            (BUIP_TYPE, buip, format!("BUIP: answered with the card's, the same parameters and the card's type {:#010x}", iop.cards[k].ccin.value()))
        }
        wire::BTM_CLASS if kind == ADJUST_BUS_PARMS_TYPE => (ADJUST_BUS_PARMS_TYPE, door.wire.to_vec(), "adjust bus parameters: taken, answered with the same message".to_string()),
        wire::BTM_CLASS => return false,
        _ => {
            sink.trace(format!("SPD| IOP| step {step}: card {card} unit {unit}: a class {class:#04x} message of kind {kind:#04x} (wire {}): declined", to_hex(&door.wire)));
            decline(sink, iop, door, format!("card {card}: class {class:#04x} kind {kind:#04x}: not modelled"));
            return false;
        }
    };
    iop.counters.doorbells += 1;
    if !what.is_empty() {
        sink.trace(format!("SPD| IOP| step {step}: card {card} unit {unit}: class {class:#04x} kind {kind:#04x} (wire {}): {what}", to_hex(&door.wire)));
    }
    answer_after_completion(
        iop,
        unit,
        InboundRecord {
            class,
            mtype,
            msgdata,
            conn: wire::DEFAULT_CONN,
            why: format!("card {card}'s answer to class {class:#04x} kind {kind:#04x}"),
            ..Default::default()
        },
    );
    true
}

/// The unit's OLC (class [`wire::IPL_CLASS`] type `0x71`, the rest 0): the load is complete.
fn iop_olc(unit: BusUnit) -> InboundRecord {
    let mut olc = vec![0u8; 12];
    olc[3] = IplMessage::Olc.kind();
    InboundRecord {
        class: wire::IPL_CLASS,
        mtype: IplMessage::Olc.kind(),
        msgdata: olc,
        conn: wire::DEFAULT_CONN,
        why: "the IOP's OLC: operational load complete".into(),
        from_unit: Some(unit),
        ..Default::default()
    }
}

/// Where the IOP's install stands when the licensed internal code first reads its status under
/// the hardware environment: loaded.  On a real system unit the service processor reads the
/// licensed internal code off the load source for the IPL, so the IOP the load source is behind
/// is already loaded and running when the system starts; a release that asks the unit's status
/// first (V4R3) then skips that IOP's install.  A UnitReset of the IOP's card clears it
/// ([`InstallPhase::Walked`]), so the installer loads the IOP again.  Inferred, not decoded from
/// a real machine.
pub const IOP_INSTALL_AT_IPL: Declared<InstallPhase> = Declared::new(
    InstallPhase::Loaded,
    "declared — inferred: the service processor host-loads the IOP behind the load source to read the licensed internal code off it, so that IOP is loaded when the system starts",
);

impl InstallPhase {
    pub fn is_loaded(self) -> bool {
        matches!(self, InstallPhase::Loaded | InstallPhase::Initialized)
    }
}

/// The LID the unit names in its GLD ack (`+0x04`): the load it needs.  The load source's own
/// card-firmware table (object `a1700fff`) gives CCIN 6756 -- the 9401-150's IOP with the
/// service processor on it -- five LIDs: `a1700f00` (the card's base code), `a1700f04/05/06`
/// and `a1700f03` (the service processor's).  The IOP names the first, the table's first, its
/// base code.  The system stores the word and echoes it in the ISL (`+0x08`).
const IOP_LID: u32 = 0xa170_0f00;

/// An IPL message (class [`wire::IPL_CLASS`]) to the walked IOP's unit.  GLD is answered with a
/// GLD ack naming [`IOP_LID`]; ISL with an ISL ack (accepted) followed by the unit's OLC: the
/// unit "loads" at once, there being no IOP code to load; message 0x01 with its ack, `+0x02`
/// 0x00 (the CISC system's; the RISC system does not send it).  Anything else of the class is
/// declined.  `true` when answered.
fn ipl_message(iop: &mut Iop, door: Doorbell, msg: IplMessage, unit: SpUnit, step: u64, sink: &mut Outbox) -> bool {
    let send = |iop: &mut Iop, reply: IplMessage, msgdata: Vec<u8>, why: &str| {
        answer_after_completion(
            iop,
            unit.unit(),
            InboundRecord {
                class: wire::IPL_CLASS,
                mtype: reply.kind(),
                msgdata,
                conn: wire::DEFAULT_CONN,
                why: why.into(),
                ..Default::default()
            },
        );
    };
    match msg {
        IplMessage::Gld => {
            let mut ack = vec![0u8; 12];
            ack[3] = IplMessage::GldAck.kind();
            ack[4..8].copy_from_slice(&IOP_LID.to_be_bytes());
            sink.trace(format!(
                "SPD| IOP| step {step}: {} (class {:#04x} type {:#04x}) to unit {} (wire {}): answered {} (type {:#04x}) +2 0x00 LID {IOP_LID:#010x}",
                msg.name(),
                wire::IPL_CLASS,
                msg.kind(),
                unit.unit(),
                to_hex(&door.wire),
                IplMessage::GldAck.name(),
                IplMessage::GldAck.kind()
            ));
            send(iop, IplMessage::GldAck, ack, "the IOP's GLD ack: the LID it needs");
            iop.install = InstallPhase::LidGiven;
            true
        }
        IplMessage::Isl => {
            let lid = u32::from_be_bytes([door.wire[8], door.wire[9], door.wire[10], door.wire[11]]);
            let mut ack = vec![0u8; 12];
            ack[3] = IplMessage::IslAck.kind();
            sink.trace(format!(
                "SPD| IOP| step {step}: {} (class {:#04x} type {:#04x}) to unit {} (wire {}): flags {:#04x} address size {:#04x} unit address {:#06x} LID {lid:#010x} -- answered {} (type {:#04x}) +2 0x00; the unit's {} (type {:#04x}) follows in {IOP_LOAD_STEPS} steps",
                msg.name(),
                wire::IPL_CLASS,
                msg.kind(),
                unit.unit(),
                to_hex(&door.wire),
                door.wire[2],
                door.wire[4],
                u16::from_be_bytes([door.wire[6], door.wire[7]]),
                IplMessage::IslAck.name(),
                IplMessage::IslAck.kind(),
                IplMessage::Olc.name(),
                IplMessage::Olc.kind()
            ));
            send(iop, IplMessage::IslAck, ack, "the IOP's ISL ack: load accepted");
            iop.install = InstallPhase::Loading { olc_at: step + IOP_LOAD_STEPS };
            true
        }
        IplMessage::Cf01 => {
            let mut ack = vec![0u8; 12];
            ack[3] = IplMessage::Cf01Ack.kind();
            sink.trace(format!(
                "SPD| IOP| step {step}: {} (class {:#04x} type {:#04x}) to unit {} (wire {}): answered {} (type {:#04x}) +2 0x00",
                msg.name(),
                wire::IPL_CLASS,
                msg.kind(),
                unit.unit(),
                to_hex(&door.wire),
                IplMessage::Cf01Ack.name(),
                IplMessage::Cf01Ack.kind()
            ));
            send(iop, IplMessage::Cf01Ack, ack, "the IOP's answer to IPL message 0x01");
            true
        }
        other => {
            sink.trace(format!(
                "SPD| IOP| step {step}: {} (class {:#04x} type {:#04x}) to unit {} (wire {}): declined",
                other.name(),
                wire::IPL_CLASS,
                other.kind(),
                unit.unit(),
                to_hex(&door.wire)
            ));
            decline(sink, iop, door, format!("IPL message {} (class {:#04x} type {:#04x}): not modelled", other.name(), wire::IPL_CLASS, other.kind()));
            false
        }
    }
}

/// The OLC request ([`wire::OLC_CLASS`]) the system's service-processor unit sends at IPL:
/// answered with the one message its interrupt factory accepts, class [`wire::MAINT_CLASS`]
/// with `+0x03` = [`wire::OLC_ANSWER`].  The request's data (`00000071 F0F0F0F0 0F0F0F0F`) is
/// traced, not decoded: the answer is to the request's kind.
fn olc_request(iop: &mut Iop, door: Doorbell, unit: SpUnit, step: u64, sink: &mut Outbox) {
    let mut msgdata = vec![0u8; 12];
    msgdata[3] = wire::OLC_ANSWER;
    sink.trace(format!(
        "SPD| SP| step {step}: OLC request (class {:#04x}) to unit {} (wire {}): answered, class {:#04x} +3 {:#04x}",
        wire::OLC_CLASS,
        unit.unit(),
        to_hex(&door.wire),
        wire::MAINT_CLASS,
        wire::OLC_ANSWER
    ));
    answer_after_completion(
        iop,
        unit.unit(),
        InboundRecord {
            class: wire::MAINT_CLASS,
            mtype: wire::OLC_ANSWER,
            msgdata,
            conn: wire::DEFAULT_CONN,
            why: "the service processor's OLC answer".into(),
            ..Default::default()
        },
    );
}

/// A CE message to the service processor's unit: the doorbell's twelve data bytes ARE the
/// message (`+0` the type word, `+4`, `+8`).  The service processor answers; the bus posts the
/// acknowledgement as an inbound message of the same class whose type word is the request's
/// upper halfword, byte 2 the return code and byte 3 `0x80 | (type & 0x7f)` -- the byte the
/// system's router matches a waiter by -- and `+4`/`+8` the payload.
fn ce_message(iop: &mut Iop, sp: &mut dyn ServiceProcessorUnit, door: Doorbell, unit: SpUnit, step: u64, sink: &mut Outbox) {
    let ce = CeMessageBytes::from(door.wire);
    let typ = ce.type_word();
    let ack = match sp.ce_message(ce, step) {
        crate::spunit::CeAnswer::Ack(ack) => ack,
        crate::spunit::CeAnswer::Takes(takes) => {
            sink.trace(format!(
                "SPD| SP| step {step}: CE message type {typ:#010x} to unit {} (wire {}): the service processor takes the machine ({takes:?}); no acknowledgement",
                unit.unit(),
                to_hex(ce.bytes())
            ));
            sink.push(Event::ServiceProcessorTakes { message: typ, takes });
            return;
        }
    };
    let answer = ce.acknowledgement(ack);
    sink.trace(format!(
        "SPD| SP| step {step}: CE message type {typ:#010x} to unit {} (wire {}): ack rc {} type byte {:#04x} w4 {:#010x} w8 {:#010x}",
        unit.unit(),
        to_hex(ce.bytes()),
        ack.rc,
        answer.type_byte(),
        ack.w4,
        ack.w8
    ));
    let (mtype, msgdata) = (answer.type_byte(), answer.bytes().to_vec());
    answer_after_completion(
        iop,
        unit.unit(),
        InboundRecord {
            class: wire::MAINT_CLASS,
            mtype,
            msgdata,
            conn: wire::DEFAULT_CONN,
            why: "the service processor's CE acknowledgement".into(),
            ..Default::default()
        },
    );
}

/// A message outside the bus transport (its class not [`wire::BTM_CLASS`]).  The one the
/// unit answers is the maintenance GET DATA: this unit keeps no maintenance data, so it says
/// the data ends with none ([`wire::maint::LAST_BLOCK`], 0 bytes), and the system's request
/// ends there instead of waiting for an answer that never comes.  Any other is declined.
///
/// The answer goes after the GET DATA's own flow-control completion, which [`SpdBus::store`]
/// owes once this returns, behind those already owed.
fn maintenance(iop: &mut Iop, door: Doorbell, step: u64, sink: &mut Outbox) {
    let kind = door.wire[wire::wire_off::FORM];
    if door.to.class() != wire::MAINT_CLASS || kind != wire::maint::GET_DATA {
        sink.trace(format!(
            "SPD| step {step}: a class {:#04x} message of kind {kind:#04x}, declined: wire {}",
            door.to.class(),
            to_hex(&door.wire)
        ));
        decline(sink, iop, door, format!("class {:#04x} kind {kind:#04x}: not modelled", door.to.class()));
        return;
    }
    // +0x02 the status, +0x04 the bytes given (none); the kind at +0x03 is the record's mtype.
    let asked = match door.to {
        Addressee::Unit { unit, .. } => unit,
        Addressee::Card { .. } => iop.unit,
    };
    let mut msgdata = vec![0u8; 12];
    msgdata[2] = wire::maint::LAST_BLOCK;
    sink.trace(format!(
        "SPD| step {step}: maintenance GET DATA (class 0xce, wire {}): answered, the data ends with none",
        to_hex(&door.wire)
    ));
    answer_after_completion(
        iop,
        asked,
        InboundRecord {
            class: wire::MAINT_CLASS,
            mtype: wire::maint::GET_DATA_ACK,
            msgdata,
            conn: wire::DEFAULT_CONN,
            why: "maintenance GET DATA ack: no data".into(),
            // No buffer: the ack takes no page.
            ..Default::default()
        },
    );
}

fn decline(sink: &mut Outbox, iop: &mut Iop, door: Doorbell, reason: String) {
    iop.counters.declined += 1;
    sink.push(Event::Declined(Decline { reason, wire: Some(door.wire) }));
}

fn halt(sink: &mut Outbox, door: Doorbell, command: Option<u16>, block: &[u8], what: String) {
    sink.push(Event::Halt(Halt {
        what,
        wire: Some(door.wire),
        command,
        block: block.to_vec(),
    }));
}

#[cfg(test)]
mod maintenance_tests {
    use super::*;
    use crate::mem::FlatMemory;

    const RING: u64 = 0x2ba_6000;
    /// A maintenance GET DATA to unit 1: class 0xce in word0's high half, kind 0x00 at +3,
    /// 0x1000 bytes wanted at +0x0a.
    const GET_DATA: (u64, u64) = (0x0670_0000_0000_0900, 0x0000_0000_0009_1000);

    fn unit() -> (SpdBus, FlatMemory) {
        let mut bus = SpdBus::new(1).with_unit(Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test")));
        let mut mem = FlatMemory::new();
        for i in 0..0x40 {
            mem.place(RING + i * 0x40, &[ring::FREE]);
        }
        bus.store(VioAddress::compose(1, wire::reg::STACK_BASE), RING, 0, &mut mem, &mut Outbox::new());
        (bus, mem)
    }

    fn doorbell(bus: &mut SpdBus, mem: &mut FlatMemory, (w0, w1): (u64, u64), step: u64) -> Outbox {
        let mut sink = Outbox::new();
        bus.store(VioAddress::compose(1, wire::reg::DOORBELL), w0, step, mem, &mut sink);
        bus.store(VioAddress::compose(1, wire::reg::DOORBELL + 8), w1, step, mem, &mut sink);
        sink
    }

    /// Ticks at every deadline the bus names from `from` up to `until`: what it posted, by
    /// kind and record.
    fn run(bus: &mut SpdBus, mem: &mut FlatMemory, from: u64, until: u64) -> Vec<(&'static str, Vec<u8>)> {
        let mut out = Vec::new();
        let mut at = from;
        while at <= until {
            let mut sink = Outbox::new();
            bus.tick(at, mem, &mut sink);
            out.extend(sink.drain().into_iter().filter_map(|e| match e {
                Event::Posted { kind, record, .. } => Some((kind, record)),
                _ => None,
            }));
            match bus.next_deadline() {
                Some(d) => at = d.max(at + 1),
                None => break,
            }
        }
        out
    }

    fn kinds(posted: &[(&'static str, Vec<u8>)]) -> Vec<&'static str> {
        posted.iter().map(|(k, _)| *k).collect()
    }

    /// An IPCF open sent by doorbell, through the TCE table the bus was named: the RRCB at real
    /// 0x6_0000 (token 0x1000) names its extended status at token `ext` (page 2, real
    /// 0x7_0000).  What the open's op-end posted, and the extended status's 16 bytes after it.
    fn open_with_extended_status(ext: u32) -> (Vec<(&'static str, Vec<u8>)>, Vec<u8>) {
        const TCE_TABLE: u64 = 0x50_0000;
        let (mut bus, mut mem) = unit();
        for (page, real) in [(1u64, 0x6_0000u64), (2, 0x7_0000)] {
            let entry = ((real >> 12) << 4 | 0x8) << 8;
            mem.place(TCE_TABLE + page * 8, &entry.to_be_bytes());
        }
        bus.store(VioAddress::compose(1, crate::access::TceAddress::REGISTER), TCE_TABLE, 500, &mut mem, &mut Outbox::new());
        // the header (length 0x48, the default connection, request id 0x1a000, the extended
        // status at +0x14), the request descriptor and the open block (the IOP's control service)
        let mut rrcb = vec![0u8; 0x48];
        rrcb[0..4].copy_from_slice(&[0x00, 0x48, 0x00, 0x01]);
        rrcb[4..8].copy_from_slice(&wire::DEFAULT_CONN.to_be_bytes());
        rrcb[0x0c..0x10].copy_from_slice(&0x1a000u32.to_be_bytes());
        rrcb[0x14..0x18].copy_from_slice(&ext.to_be_bytes());
        rrcb[0x18..0x1c].copy_from_slice(&[0x30, 0x00, 0x00, 0x28]);
        rrcb[0x1c..0x2c].copy_from_slice(&[0x00, 0x28, 0x01, 0x00, 0x00, 0x01, 0xc0, 0x00, 0x00, 0x05, 0x00, 0x05, 0x00, 0x04, 0xff, 0xff]);
        mem.place(0x6_0000, &rrcb);
        let words = (0x0600_0000_0000_4801, 0x0000_1000_0000_0000 | u64::from(wire::DEFAULT_CONN));
        let sink = doorbell(&mut bus, &mut mem, words, 1_000);
        assert!(sink.declines().next().is_none() && sink.halted().is_none(), "{:?}", sink.events);
        let posted = run(&mut bus, &mut mem, 1_001, 1_000 + 10 * DEFAULT_LATENCY);
        (posted, mem.read_vec(Real::new(0x7_0058), crate::rrcb::EXT_STATUS_LEN).unwrap())
    }

    #[test]
    fn a_store_through_the_window_follows_each_io_page_to_its_own_frame() {
        // I/O pages 1 and 2 map to frames that are not consecutive: 0x9000 and 0x5000
        const TCE_TABLE: u64 = 0x50_0000;
        let mut mem = FlatMemory::new();
        for (page, real) in [(1u64, 0x9000u64), (2, 0x5000)] {
            mem.place(TCE_TABLE + page * 8, &(((real >> 12) << 4 | 0x8) << 8).to_be_bytes());
        }
        let mut iommu = Iommu::default();
        iommu.program(0, crate::iommu::Window { table: TCE_TABLE, start: 0, size: 0x10 });
        let bytes: Vec<u8> = (1..=16).collect();
        store_through_window(&mut mem, &iommu, IoAddress::from(0x1ff8), &bytes).unwrap();
        assert_eq!(mem.read_vec(Real::new(0x9ff8), 8).unwrap(), &bytes[..8], "the first eight in page 1's frame");
        assert_eq!(mem.read_vec(Real::new(0x5000), 8).unwrap(), &bytes[8..], "the rest in page 2's");
        assert!(store_through_window(&mut mem, &iommu, IoAddress::from(0x20_0000), &bytes).is_err(), "outside the window");
    }

    #[test]
    fn an_answers_reply_is_also_stored_at_the_extended_status_the_request_names() {
        let (posted, ext) = open_with_extended_status(0x2058);
        let open = &posted.iter().find(|(k, _)| *k == "open").expect("the open's op-end").1;
        // the op-end carries the reply in line (the gate, the connection the IOP assigned) ...
        assert_eq!(open[ring::OFF_REPLY_GATE] & 0x80, 0x80);
        let reply = &open[ring::OFF_REPLY_BLOB..ring::OFF_REPLY_BLOB + ring::REPLY_BLOB_LEN];
        assert_eq!(&reply[0..4], &1u32.to_be_bytes(), "connection 1, the IOP's control connection");
        // ... and the same 16 bytes are where the request named its extended status
        assert_eq!(ext, reply);
        // a request that names none has nothing stored for it
        let (_, nothing) = open_with_extended_status(0);
        assert_eq!(nothing, vec![0; crate::rrcb::EXT_STATUS_LEN]);
    }

    #[test]
    fn a_maintenance_get_data_is_answered_that_the_data_ends() {
        let (mut bus, mut mem) = unit();
        let step = 1_000;
        let sink = doorbell(&mut bus, &mut mem, GET_DATA, step);
        assert!(sink.declines().next().is_none(), "{:?}", sink.events);

        // The answer waits for the flow-control completion of the message it answers.
        assert!(run(&mut bus, &mut mem, step + 1, step + 1).is_empty());
        let out = run(&mut bus, &mut mem, step + DEFAULT_SUOPC_LATENCY, step + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["suopc", "inbound"], "the completion first, then the ack");
        let ack = &out[1].1;
        assert_eq!((ack[0x09], ack[0x0f]), (wire::MAINT_CLASS, wire::maint::GET_DATA_ACK));
        // From +0x0c: status 1 (the last block) at +2, the kind at +3, 0 bytes at +4.
        assert_eq!(&ack[0x0c..0x18], &[0, 0, wire::maint::LAST_BLOCK, 0x80, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(bus.units[0].inbound_pages.is_empty(), "the ack takes no page");
        assert_eq!(bus.units[0].counters.declined, 0);
    }

    #[test]
    fn the_ack_waits_for_its_own_completion_and_no_later_one() {
        let (mut bus, mut mem) = unit();
        doorbell(&mut bus, &mut mem, GET_DATA, 1_000);
        // Another doorbell before the GET DATA's completion is due (one the bus declines; it
        // is owed its completion all the same).
        doorbell(&mut bus, &mut mem, (0x55, 0), 1_500);
        let out = run(&mut bus, &mut mem, 1_000 + DEFAULT_SUOPC_LATENCY, 1_000 + DEFAULT_SUOPC_LATENCY + 10);
        assert_eq!(kinds(&out), ["suopc", "inbound"], "the ack goes before the later completion");
        assert_eq!(bus.units[0].suopc_due.len(), 1);
        let out = run(&mut bus, &mut mem, 1_500 + DEFAULT_SUOPC_LATENCY, 1_500 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["suopc"]);
    }

    /// A doorbell the unit declines: one decline, its flow-control completion, and no answer.
    fn declined_alone(words: (u64, u64), why: &str) {
        let (mut bus, mut mem) = unit();
        let sink = doorbell(&mut bus, &mut mem, words, 1_000);
        let reasons: Vec<_> = sink.declines().map(|d| d.reason.clone()).collect();
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert!(reasons[0].contains(why), "{reasons:?}");
        assert!(bus.units[0].inbound.is_empty());
        let out = run(&mut bus, &mut mem, 1_001, 1_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["suopc"]);
    }

    #[test]
    fn two_get_datas_are_answered_in_order_each_after_its_own_completion() {
        let (mut bus, mut mem) = unit();
        doorbell(&mut bus, &mut mem, GET_DATA, 1_000);
        doorbell(&mut bus, &mut mem, GET_DATA, 1_500);
        let first = run(&mut bus, &mut mem, 1_000 + DEFAULT_SUOPC_LATENCY, 1_000 + DEFAULT_SUOPC_LATENCY + 10);
        assert_eq!(kinds(&first), ["suopc", "inbound"], "the first is not held by the second's completion");
        let second = run(&mut bus, &mut mem, 1_500 + DEFAULT_SUOPC_LATENCY, 1_500 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&second), ["suopc", "inbound"]);
        assert!(bus.units[0].maint_acks.is_empty() && bus.units[0].inbound.is_empty());
    }

    #[test]
    fn starting_over_forgets_an_ack_not_yet_queued() {
        let (mut bus, mut mem) = unit();
        doorbell(&mut bus, &mut mem, GET_DATA, 1_000);
        assert_eq!(bus.units[0].maint_acks.len(), 1);
        bus.units[0].start_over(1_100);
        assert!(bus.units[0].maint_acks.is_empty());
        assert!(run(&mut bus, &mut mem, 1_101, 1_000 + 10 * DEFAULT_SUOPC_LATENCY).is_empty());
    }

    #[test]
    fn another_maintenance_kind_is_declined_and_not_answered() {
        declined_alone((0x0670_0000_0000_0901, 0), "class 0xce kind 0x01");
    }

    #[test]
    fn a_class_neither_the_bus_transports_nor_maintenance_is_declined_and_not_answered() {
        // Class 0xc2 (bits 51..57 0x42), kind 0x00.
        declined_alone((0x0610_0000_0000_0900, 0x0000_0000_0009_1000), "class 0xc2 kind 0x00");
    }

    /// The CE messages a service processor was sent, in order.
    type CeMessagesSent = std::rc::Rc<std::cell::RefCell<Vec<CeMessageBytes>>>;

    /// A service processor that acknowledges every CE message with rc 0 and echoes its type
    /// word in `w4`, and remembers what it was sent.
    struct EchoSp(CeMessagesSent);
    impl ServiceProcessorUnit for EchoSp {
        fn ce_message(&mut self, ce: CeMessageBytes, _step: u64) -> crate::spunit::CeAnswer {
            self.0.borrow_mut().push(ce);
            crate::spunit::CeAnswer::Ack(crate::spunit::CeAck { rc: 0, w4: ce.type_word(), w8: 0 })
        }
        fn dma_to_sp(&mut self, _bytes: &[u8], _sp_addr: crate::spunit::SpAddress, _step: u64) -> u32 {
            0
        }
        fn dma_from_sp(&mut self, _sp_addr: crate::spunit::SpAddress, len: usize, _step: u64) -> crate::spunit::SpStorageRead {
            crate::spunit::SpStorageRead::Bytes(vec![0x5a; len])
        }
    }

    fn unit_with_sp() -> (SpdBus, FlatMemory, CeMessagesSent) {
        let (bus, mem) = unit();
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        (bus.with_service_processor(Box::new(EchoSp(seen.clone()))), mem, seen)
    }

    #[test]
    fn panel_notifications_use_the_normal_ring_without_an_ack_bit_or_dma_page() {
        let (mut bus, mut mem, seen) = unit_with_sp();
        for f in [65u8, 21] {
            let mut ce = [0u8; 12];
            ce[3] = 0x5d;
            ce[5] = f;
            bus.notify_service_processor(ce.into(), 100).unwrap();
        }
        let posted = run(&mut bus, &mut mem, 101, 1000);
        assert_eq!(kinds(&posted), ["inbound", "inbound"]);
        for ((_, r), f) in posted.iter().zip([65, 21]) {
            assert_eq!((r[8], r[9], r[15], r[17]), (0, wire::MAINT_CLASS, 0x5d, f));
        }
        assert!(seen.borrow().is_empty(), "notifications are not outgoing CE requests");
        assert!(bus.units[0].inbound_pages.is_empty(), "inline notifications own no DMA pages");
    }

    #[test]
    fn a_panel_notification_waits_for_a_free_ring_slot_without_raising_early() {
        let (mut bus, mut mem, _) = unit_with_sp();
        mem.place(RING, &[0]);
        bus.notify_service_processor([0, 0, 0, 0x5d, 0, 65, 0, 0, 0, 0, 0, 0].into(), 100).unwrap();
        let mut sink = Outbox::new();
        bus.tick(101, &mut mem, &mut sink);
        assert!(!sink.events.iter().any(|e| matches!(e, Event::RaiseExternal { .. } | Event::Posted { .. })));
        assert_eq!(bus.units[0].inbound.len(), 1);
        mem.place(RING, &[ring::FREE]);
        assert_eq!(kinds(&run(&mut bus, &mut mem, 102, 1000)), ["inbound"]);
        assert!(bus.units[0].inbound.is_empty());
        let (mut absent, _) = unit();
        assert!(absent.notify_service_processor([0; 12].into(), 0).is_err());
    }

    #[test]
    fn queued_panel_notifications_survive_a_snapshot_and_deliver_once_in_order() {
        let (mut bus, mut mem, _) = unit_with_sp();
        mem.place(RING, &[0]);
        for f in [0, 255] {
            bus.notify_service_processor([0, 0, 0, 0x5d, 0, f, 0, 0, 0, 0, 0, 0].into(), 100).unwrap();
        }
        bus.tick(101, &mut mem, &mut Outbox::new());
        let mut writer = Writer::new();
        bus.save_state(&mut writer, STATE_VERSION).unwrap();
        let bytes = writer.into_bytes();
        let (mut resumed, _, _) = unit_with_sp();
        let mut reader = Reader::new(&bytes, "panel-bus");
        resumed.load_state(&mut reader, STATE_VERSION).unwrap();
        reader.finish().unwrap();
        mem.place(RING, &[ring::FREE]);
        let posted = run(&mut resumed, &mut mem, 102, 1000);
        assert_eq!(kinds(&posted), ["inbound", "inbound"]);
        assert_eq!(posted.iter().map(|(_, record)| record[17]).collect::<Vec<_>>(), [0, 255]);
        assert!(resumed.units[0].inbound.is_empty());
        assert!(run(&mut resumed, &mut mem, 1001, 2000).is_empty());
    }

    #[test]
    fn panel_notifications_refuse_an_unprogrammed_ring_without_queuing() {
        let (mut bus, _, _) = unit_with_sp();
        bus.units[0].ring = Default::default();
        assert!(bus.notify_service_processor([0; 12].into(), 100).is_err());
        assert!(bus.units[0].inbound.is_empty());
    }

    /// The service-processor unit's own IPL: the UnitReset of its unit 0 (mask 0), the OLC
    /// request to unit 0, a ReadAddress of card 1 (8-byte doorbell) and the service-processor unit
    /// IPL message (type 0x57) to unit 1 -- each answered with one completion, the OLC request
    /// also with an inbound class-0xce record; the unit IPL message with its completion alone.
    #[test]
    fn the_service_processor_units_ipl_exchanges_are_each_answered_once_in_order() {
        let (mut bus, mut mem, seen) = unit_with_sp();
        // 1. UnitReset, card mask 0, unit 0, as the wire carries it.
        let sink = doorbell(&mut bus, &mut mem, (0x07f8_0000_0000_0000, 0), 1_000);
        assert!(sink.declines().next().is_none(), "{:?}", sink.events);
        let out = run(&mut bus, &mut mem, 1_001, 1_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["direct-select"]);
        let rec = &out[0].1;
        assert_eq!((rec[0], rec[0x0a], rec[0x0c], rec[0x10], rec[0x12]), (ring::OPCODE_SUOPC, 0, 0x03, 0x81, 0), "present as unit 0");
        // 2. The OLC request to unit 0: class 0xcf, data 00000071 f0f0f0f0 0f0f0f0f.
        doorbell(&mut bus, &mut mem, (0x0278_0000_0000_0071, 0xf0f0_f0f0_0f0f_0f0f), 2_000);
        let out = run(&mut bus, &mut mem, 2_001, 2_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["suopc", "inbound"], "the completion, then the answer");
        let ans = &out[1].1;
        assert_eq!((ans[0x08], ans[0x09], ans[0x0f]), (0, wire::MAINT_CLASS, wire::OLC_ANSWER));
        assert_eq!(&ans[0x0c..0x18], &[0, 0, 0, 0x70, 0, 0, 0, 0, 0, 0, 0, 0]);
        // 3. ReadAddress of card 1 to unit 1: an 8-byte doorbell -- word 0 alone rings.
        let mut sink = Outbox::new();
        bus.store(VioAddress::compose(1, wire::reg::DOORBELL), 0x0580_0000_4000_0000, 3_000, &mut mem, &mut sink);
        let out = run(&mut bus, &mut mem, 3_001, 3_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["direct-select"]);
        assert_eq!((out[0].1[0x0a], out[0].1[0x0c], out[0].1[0x10]), (1 << 3, 0x03, 0x81), "card 1 holds unit 1");
        // 4. The service-processor unit IPL message: type 0x57 to unit 1, class 0xce -- its
        // completion, no CE acknowledgement, and the service processor's interface not asked.
        let sink = doorbell(&mut bus, &mut mem, (0x0670_0000_0000_0057, 0), 4_000);
        assert!(sink.declines().next().is_none(), "{:?}", sink.events);
        let out = run(&mut bus, &mut mem, 4_001, 4_000 + 100 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["suopc"], "the completion alone");
        assert!(seen.borrow().is_empty(), "not a CE interface message");
        // A 16-byte doorbell's first word did not ring: the ReadAddress was the only 8-byte one.
        assert_eq!(bus.units[0].counters.doorbells, 4);
        assert_eq!(bus.units[0].counters.declined, 0);
    }

    /// The unit-1 IPL message is the type word 0x57 alone: the same type to unit 0 is a CE
    /// interface message, and 0x657 to unit 1 another type -- both go to the service processor
    /// and are acknowledged.
    #[test]
    fn only_the_unit_1_type_0x57_message_goes_without_a_ce_acknowledgement() {
        for (words, ce) in [
            ((0x0270_0000_0000_0057, 0), [0, 0, 0, 0x57, 0, 0, 0, 0, 0, 0, 0, 0]),
            ((0x0670_0000_0000_0657, 0), [0, 0, 6, 0x57, 0, 0, 0, 0, 0, 0, 0, 0]),
        ] {
            let (mut bus, mut mem, seen) = unit_with_sp();
            doorbell(&mut bus, &mut mem, words, 1_000);
            let out = run(&mut bus, &mut mem, 1_001, 1_000 + 100 * DEFAULT_SUOPC_LATENCY);
            assert_eq!(kinds(&out), ["suopc", "inbound"], "{words:x?}");
            assert_eq!((out[1].1[0x09], out[1].1[0x0f]), (wire::MAINT_CLASS, 0xd7), "type byte 0x80 | 0x57");
            assert_eq!(seen.borrow().as_slice(), &[CeMessageBytes::from(ce)]);
        }
    }

    /// IPL message 0x01 to the walked IOP (class 0xcf, unit 1): answered with its ack, type
    /// 0x81, `+0x02` 0x00 and the rest zero; the install phase is not touched.
    #[test]
    fn ipl_message_0x01_is_answered_0x81_status_0() {
        let (mut bus, mut mem, _) = unit_with_sp();
        let before = bus.units[0].install;
        let sink = doorbell(&mut bus, &mut mem, (0x0678_0000_0000_0001, 0), 1_000);
        assert!(sink.declines().next().is_none(), "{:?}", sink.events);
        let out = run(&mut bus, &mut mem, 1_001, 1_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["suopc", "inbound"], "the completion, then the answer");
        let ack = &out[1].1;
        assert_eq!((ack[0x09], ack[0x0f]), (wire::IPL_CLASS, 0x81));
        assert_eq!(&ack[0x0c..0x18], &[0, 0, 0, 0x81, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(bus.units[0].install, before);
        assert_eq!(bus.units[0].counters.declined, 0);
    }

    #[test]
    fn a_probe_of_an_empty_card_is_answered_absent_and_the_maintenance_get_data_stays_the_buses() {
        let (mut bus, mut mem, seen) = unit_with_sp();
        // ReadImmStatus of card 5 (mask 0x0400): absent, the request suppressed.
        let mut sink = Outbox::new();
        bus.store(VioAddress::compose(1, wire::reg::DOORBELL), 0x0588_0000_0400_0000, 1_000, &mut mem, &mut sink);
        let out = run(&mut bus, &mut mem, 1_001, 1_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["direct-select"]);
        assert_eq!(out[0].1[0x0c], ring::REQUEST_SUPPRESSED);
        // A WriteAddress assigning unit 2 to card 15 completes present as unit 2.
        doorbell(&mut bus, &mut mem, (0x0b80_0000_0001_0000, 0), 2_000);
        let out = run(&mut bus, &mut mem, 2_001, 2_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!((out[0].0, out[0].1[0x0a], out[0].1[0x0c]), ("direct-select", 2 << 3, 0x03));
        // GET DATA (kind 0) is the bus transport's, not a CE message.
        doorbell(&mut bus, &mut mem, GET_DATA, 3_000);
        let out = run(&mut bus, &mut mem, 3_001, 3_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["suopc", "inbound"]);
        assert_eq!(out[1].1[0x0f], wire::maint::GET_DATA_ACK);
        assert!(seen.borrow().is_empty(), "no CE message reached the service processor");
    }

    /// A word0 that addresses card `card` with direct-select `command` and unit field `unit`.
    fn select(command: DirectSelect, unit: u64, card: u8) -> (u64, u64) {
        (unit << 58 | u64::from(command.class() & 0x7f) << 51 | u64::from(0x4000u16 >> (card - 1)) << 16, 0)
    }

    /// A message of class `class` to unit `unit`: its twelve wire bytes.
    fn message(unit: u64, class: u8, wire: [u8; 12]) -> (u64, u64) {
        let class = if class == wire::BTM_CLASS { 0 } else { u64::from(class & 0x7f) };
        let w0 = unit << 58 | class << 51 | u64::from(u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]));
        (w0, u64::from_be_bytes([wire[4], wire[5], wire[6], wire[7], wire[8], wire[9], wire[10], wire[11]]))
    }

    #[test]
    fn an_iop_of_its_own_is_walked_numbered_enabled_loaded_and_answers_at_its_unit() {
        let (mut bus, mut mem, _) = unit_with_sp();
        bus.units[0].cards.push(CardIop::new(3, Declared::new(0xf2f6_f1f7, "test"), Declared::new(0xa100_0000, "test")));
        let mut at = 1_000;
        let mut step = |bus: &mut SpdBus, mem: &mut FlatMemory, (w0, w1): (u64, u64)| {
            doorbell(bus, mem, (w0, w1), at);
            let out = run(bus, mem, at + 1, at + 10 * DEFAULT_SUOPC_LATENCY + 2 * IOP_LOAD_STEPS);
            at += 10 * DEFAULT_SUOPC_LATENCY + 2 * IOP_LOAD_STEPS + 1;
            out
        };
        // the walk finds the card unaddressed and not loaded; its first address does not stick
        fn reported(out: &[(&'static str, Vec<u8>)]) -> (&'static str, u8, u8, bool) {
            (out[0].0, out[0].1[0x0a] >> 3, out[0].1[0x0c], out[0].1[0x11] & 0x40 != 0)
        }
        assert_eq!(reported(&step(&mut bus, &mut mem, select(DirectSelect::ReadImmStatus, 0, 3))), ("direct-select", 0, 0x03, false));
        assert_eq!(reported(&step(&mut bus, &mut mem, select(DirectSelect::WriteAddress, 4, 3))), ("direct-select", 0, 0x03, false));
        assert_eq!(bus.units[0].card_of_unit(BusUnit::new(4).unwrap()), Some(3), "its messages go by the unit given");
        step(&mut bus, &mut mem, select(DirectSelect::Enable, 4, 3));
        assert_eq!(reported(&step(&mut bus, &mut mem, select(DirectSelect::WriteAddress, 4, 3))), ("direct-select", 4, 0x03, false));
        // its install: the message wrap echoed, IPL message 0x01, the GLD naming its LID, the load
        // steps, and its OLC after the last
        let answer = |out: &[(&str, Vec<u8>)]| out.iter().find(|(k, _)| *k == "inbound").map(|(_, r)| (r[0x08], r[0x0f], r[ring::OFF_MSGDATA..ring::OFF_MSGDATA + 12].to_vec())).unwrap();
        let wrap = [0, 0, 0, 0, 0xa0, 0xa0, 0xa0, 0xa0, 0xff, 0xff, 0xff, 0xff];
        let (u, kind, data) = answer(&step(&mut bus, &mut mem, message(4, wire::IPL_CLASS, wrap)));
        assert_eq!((u, kind, &data[4..]), (4, 0x80, &wrap[4..]), "the wrap returns the system's bytes");
        assert_eq!(answer(&step(&mut bus, &mut mem, message(4, wire::IPL_CLASS, [0, 0, 0x80, 0x01, 0, 0xff, 0, 0, 0, 5, 0x18, 0]))).1, 0x81);
        let (_, kind, data) = answer(&step(&mut bus, &mut mem, message(4, wire::IPL_CLASS, [0, 0, 4, 2, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert_eq!((kind, &data[4..8]), (0x82, &[0xa1, 0, 0, 0][..]));
        assert_eq!(answer(&step(&mut bus, &mut mem, message(4, wire::IPL_CLASS, [0, 0, 0x40, 3, 0, 8, 0, 0, 0, 9, 0x10, 0]))).1, 0x83);
        assert!(!bus.units[0].cards[0].install.is_loaded());
        let out = step(&mut bus, &mut mem, message(4, wire::IPL_CLASS, [0, 0, 0xc0, 3, 0, 2, 0, 8, 0, 9, 0x10, 0]));
        let olc: Vec<_> = out.iter().filter(|(k, r)| *k == "inbound" && r[0x0f] == IplMessage::Olc.kind()).collect();
        assert_eq!((olc.len(), olc[0].1[0x08]), (1, 4), "the last load step: the card's OLC, from its unit");
        assert!(bus.units[0].cards[0].install.is_loaded());
        // its BUIP names its type; the IOP's own unit is untouched
        let buip = [0, 0, 0xe8, 0x0e, 0x34, 0xf0, 0xf4, 0x04, 0xf2, 0xf6, 0xf8, 0xf2];
        let (u, kind, data) = answer(&step(&mut bus, &mut mem, message(4, wire::BTM_CLASS, buip)));
        assert_eq!((u, kind, &data[8..12]), (4, BUIP_TYPE, &[0xf2, 0xf6, 0xf1, 0xf7][..]));
        assert_eq!(bus.units[0].cards[0].install, InstallPhase::Initialized);
        assert_eq!(bus.units[0].install, InstallPhase::Loaded);
        assert_eq!(bus.units[0].counters.declined, 0);
        // a UnitReset disables it, unloads it and forgets the address it reported
        assert_eq!(reported(&step(&mut bus, &mut mem, select(DirectSelect::UnitReset, 0, 3))), ("direct-select", 0, 0x03, false));
    }

    /// The status a ReadImmStatus of card 1 (the IOP's) completes with, at `step`.
    fn card_1_status(bus: &mut SpdBus, mem: &mut FlatMemory, step: u64) -> Vec<u8> {
        let mut sink = Outbox::new();
        bus.store(VioAddress::compose(1, wire::reg::DOORBELL), 0x0588_0000_4000_0000, step, mem, &mut sink);
        let out = run(bus, mem, step + 1, step + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(kinds(&out), ["direct-select"]);
        out[0].1.clone()
    }

    #[test]
    fn with_the_service_processor_on_the_bus_the_iop_reports_loaded_from_the_first_status_read() {
        let (mut bus, mut mem, _) = unit_with_sp();
        assert_eq!(bus.units[0].install, InstallPhase::Loaded);
        let rec = card_1_status(&mut bus, &mut mem, 1_000);
        assert_eq!((rec[0x0a], rec[0x10], rec[0x11]), (1 << 3, 0x81, 0x40), "present as unit 1, loaded, before any GLD or ISL");
        // the bus report declares it, as inferred
        let d = bus.declarations();
        let (_, v) = d.iter().find(|(k, _)| k == "bus1.unit1.install").expect("the install declared");
        assert!(v.starts_with("Loaded at the first status read (declared — inferred: "), "{v}");
        // without the service processor (the simulator environment) the IOP is walked, not
        // loaded, and nothing is declared
        let (mut bus, mut mem) = unit();
        assert_eq!(bus.units[0].install, InstallPhase::Walked);
        assert_eq!(card_1_status(&mut bus, &mut mem, 1_000)[0x11], 0);
        assert!(!bus.declarations().iter().any(|(k, _)| k.ends_with(".install")));
    }

    #[test]
    fn a_unitreset_of_the_iops_card_leaves_it_not_loaded_for_the_installer_to_load_again() {
        let (mut bus, mut mem, _) = unit_with_sp();
        // UnitReset, card 1 (mask 0x4000), unit 1: the reset's own completion says not loaded
        doorbell(&mut bus, &mut mem, (0x07f8_0000_4000_0000, 0), 1_000);
        let out = run(&mut bus, &mut mem, 1_001, 1_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!((out[0].0, out[0].1[0x0a], out[0].1[0x11]), ("direct-select", 1 << 3, 0));
        assert_eq!(bus.units[0].install, InstallPhase::Walked);
        assert_eq!(card_1_status(&mut bus, &mut mem, 2_000)[0x11], 0, "and so does the status read after it");
        // the service processor's own UnitReset (mask 0) leaves the IOP as it is
        bus.units[0].install = InstallPhase::Loaded;
        doorbell(&mut bus, &mut mem, (0x07f8_0000_0000_0000, 0), 3_000);
        run(&mut bus, &mut mem, 3_001, 3_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!(bus.units[0].install, InstallPhase::Loaded);
    }

    #[test]
    fn without_a_service_processor_on_the_bus_the_olc_and_a_ce_message_are_declined_as_before() {
        declined_alone((0x0278_0000_0000_0071, 0xf0f0_f0f0_0f0f_0f0f), "class 0xcf kind 0x71");
        declined_alone((0x0670_0000_0000_0057, 0), "class 0xce kind 0x57");
        // ...but a direct-select of card 1 is the controller's own answer: present as unit 1.
        let (mut bus, mut mem) = unit();
        doorbell(&mut bus, &mut mem, (0x07f8_0000_4000_0000, 0), 1_000);
        let out = run(&mut bus, &mut mem, 1_001, 1_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!((out[0].0, out[0].1[0x0a], out[0].1[0x0c]), ("direct-select", 1 << 3, 0x03));
        // and the mask-0 UnitReset, with no service processor, finds nothing.
        doorbell(&mut bus, &mut mem, (0x07f8_0000_0000_0000, 0), 2_000);
        let out = run(&mut bus, &mut mem, 2_001, 2_000 + 10 * DEFAULT_SUOPC_LATENCY);
        assert_eq!((out[0].0, out[0].1[0x0c]), ("direct-select", ring::REQUEST_SUPPRESSED));
    }

    #[test]
    fn a_select_no_card_answers_ends_in_a_bus_time_out_at_the_next_tick() {
        use crate::access::BusTimeout;
        let (mut bus, mut mem, _) = unit_with_sp();
        // ReadImmStatus of card 5 (mask 0x0400): no card
        let mut sink = Outbox::new();
        bus.store(VioAddress::compose(1, wire::reg::DOORBELL), 0x0588_0000_0400_0000, 1_000, &mut mem, &mut sink);
        let mut events = Vec::new();
        let mut at = 1_001;
        while at <= 1_000 + 10 * DEFAULT_SUOPC_LATENCY {
            let mut sink = Outbox::new();
            bus.tick(at, &mut mem, &mut sink);
            events.extend(sink.drain().into_iter().filter(|e| matches!(e, Event::Posted { .. } | Event::RaiseExternal { .. } | Event::RegisterSet { .. })));
            match bus.next_deadline() {
                Some(d) => at = d.max(at + 1),
                None => break,
            }
        }
        // the suppressed completion and its interrupt, then the time-out: the Sbsr's bit, then
        // its own interrupt, source 0xb
        let xirr = bus.xirr();
        assert!(matches!(&events[0], Event::Posted { kind: "direct-select", .. }), "{events:?}");
        assert_eq!(events[1], Event::RaiseExternal { xirr });
        assert_eq!(events[2], Event::RegisterSet { ea: VioAddress::compose(1, wire::reg::SBSR), bits: BusTimeout::SBSR_TIME_OUT });
        assert_eq!(events[3], Event::RaiseExternal { xirr: xirr | BusTimeout::SOURCE });
        assert_eq!(events.len(), 4, "one time-out for one select");
        assert_eq!(bus.access.time_out.raised, 1);
        // a card that answers ends in no time-out
        card_1_status(&mut bus, &mut mem, 5_000);
        assert_eq!(bus.access.time_out.raised, 1);
    }

    fn short_doorbell(bus: &mut SpdBus, mem: &mut FlatMemory, words: [u64; wire::SHORT_MESSAGE_WORDS], step: u64) -> Outbox {
        let mut sink = Outbox::new();
        for (i, w) in words.iter().enumerate() {
            bus.store(VioAddress::compose(1, wire::reg::DOORBELL_SHORT + 8 * i as u32), *w, step, mem, &mut sink);
        }
        sink
    }

    #[test]
    fn the_interval_timer_raises_source_9_at_its_deadline_and_names_an_expiry_never_ended() {
        use crate::access::Sit;
        // the processor-capacity monitor's one-second timer: 0xf4238002 = 999,992 us
        assert_eq!(Sit::interval_us(0xf423_8002), 999_992);
        assert_eq!(Sit::EOI, 0x0001_0448);
        let (mut bus, mut mem) = unit();
        let mut sink = Outbox::new();
        bus.store(VioAddress::compose(1, Sit::REGISTER), 0xf423_8002, 1_000, &mut mem, &mut sink);
        let deadline = Sit::deadline_of(1_000, 0xf423_8002);
        assert_eq!(bus.next_deadline(), Some(deadline));
        bus.tick(deadline - 1, &mut mem, &mut sink);
        assert!(!sink.drain().iter().any(|e| matches!(e, Event::RaiseExternal { .. })));
        bus.tick(deadline, &mut mem, &mut sink);
        let xirr = bus.xirr() | 9;
        assert!(sink.drain().iter().any(|e| matches!(e, Event::RaiseExternal { xirr: x } if *x == xirr)));
        // its EOI ends it; a due-now set (0x2, as setting the time of day makes) expires at the
        // next tick
        bus.store(VioAddress::compose(1, Sit::EOI), 0, deadline + 5, &mut mem, &mut sink);
        assert_eq!(bus.access.sit.eois, 1);
        bus.store(VioAddress::compose(1, Sit::REGISTER), 0x2, deadline + 10, &mut mem, &mut sink);
        bus.tick(deadline + 11, &mut mem, &mut sink);
        assert_eq!(bus.access.sit.expiries, 2);
        // no EOI for a minute of guest time: the run stops by name
        bus.tick(deadline + 11 + (Sit::UNTAKEN_SECONDS + 1) * Sit::STEPS_PER_SECOND, &mut mem, &mut sink);
        assert!(sink.halted().map(|h| h.what.starts_with("SIT EXPIRY NOT TAKEN")).unwrap_or(false));
    }

    #[test]
    fn the_tce_table_address_register_programs_every_units_window() {
        use crate::access::TceAddress;
        // the values the releases write: the table in the page bits, 0x10 << code pages
        let window = |table, size| Some(crate::iommu::Window { table, start: 0, size });
        assert_eq!(TceAddress::decode(0x00c4_0002), window(0xc4_0000, 0x40));
        assert_eq!(TceAddress::decode(0x0280_0003), window(0x280_0000, 0x80));
        assert_eq!(TceAddress::decode(0x0280_0005), window(0x280_0000, 0x200));
        assert_eq!(TceAddress::decode(0x0280_0007), window(0x280_0000, 0x800));
        assert_eq!(TceAddress::decode(0x0280_0008), None, "no size code past 7");
        assert_eq!(TceAddress::decode(0x0000_0003), None, "no table at 0");
        let (mut bus, mut mem) = unit();
        let mut sink = Outbox::new();
        assert!(!bus.units[0].iommu.programmed());
        bus.store(VioAddress::compose(1, TceAddress::REGISTER), 0x00c4_0002, 1_000, &mut mem, &mut sink);
        assert_eq!(bus.units[0].iommu.window(0), window(0xc4_0000, 0x40));
        assert_eq!(bus.tce, window(0xc4_0000, 0x40));
        // a value that names no table is not taken: the window stays as it was
        bus.store(VioAddress::compose(1, TceAddress::REGISTER), 0x0280_0009, 2_000, &mut mem, &mut sink);
        assert_eq!(bus.tce, window(0xc4_0000, 0x40));
        assert_eq!(bus.access.unhandled.values().map(|e| e.1).sum::<u64>(), 1, "ledgered as unhandled");
    }

    #[test]
    fn the_processor_capacity_signal_window_takes_its_stores_and_nothing_else_outside_the_band_is_taken() {
        let (mut bus, mut mem) = unit();
        let mut sink = Outbox::new();
        bus.access.policy = UnhandledAccess::Stop;
        bus.access.origin = crate::access::Origin { pc: 0x4d1c20c, size: 1 };
        // the processor-capacity signal's byte at base 0x8018000000000000 + 0x14 << 8
        bus.store(0x8018_0000_0000_1400, 0, 10, &mut mem, &mut sink);
        bus.store(0x8018_0000_0001_3700, 0, 11, &mut mem, &mut sink);
        // the tagged signal: its span's first byte, two complemented tags (the low byte ff; the
        // second the store that stopped the run before the span was taken) and its last byte
        bus.store(0x8018_0000_0002_0000, 0, 12, &mut mem, &mut sink);
        bus.store(0x8018_0000_0002_3700, 0, 12, &mut mem, &mut sink);
        bus.store(0x8018_0000_0002_94ff, 0, 12, &mut mem, &mut sink);
        bus.store(0x8018_0000_0002_bbff, 0, 12, &mut mem, &mut sink);
        bus.store(0x8018_0000_0002_ffff, 0, 13, &mut mem, &mut sink);
        assert!(sink.halted().is_none());
        assert_eq!(bus.access.capacity_signal.get(&0x8018_0000_0000_1400), Some(&1));
        assert_eq!(bus.access.capacity_signal.get(&0x8018_0000_0001_3700), Some(&1));
        assert_eq!(bus.access.capacity_signal.get(&0x8018_0000_0002_0000), Some(&1));
        assert_eq!(bus.access.capacity_signal.get(&0x8018_0000_0002_3700), Some(&1));
        assert_eq!(bus.access.capacity_signal.get(&0x8018_0000_0002_94ff), Some(&1));
        assert_eq!(bus.access.capacity_signal.get(&0x8018_0000_0002_bbff), Some(&1));
        assert_eq!(bus.access.capacity_signal.get(&0x8018_0000_0002_ffff), Some(&1));
        // past the three spans it is unhandled, and stops the run
        bus.store(0x8018_0000_0003_0000, 0, 14, &mut mem, &mut sink);
        assert!(sink.halted().map(|h| h.what.contains("UNHANDLED BUS ACCESS")).unwrap_or(false));
    }

    #[test]
    fn a_store_the_bus_does_not_act_on_is_named_counted_or_under_stop_halts_the_run() {
        let (mut bus, mut mem) = unit();
        let mut sink = Outbox::new();
        // a no-effect register (Sbsr OR) is counted under either policy
        bus.access.policy = UnhandledAccess::Stop;
        bus.store(VioAddress::compose(1, 0x0032_0b00), 1, 10, &mut mem, &mut sink);
        assert!(sink.halted().is_none());
        assert_eq!(bus.access.no_effect.get(&(0, 0x0032_0b00)), Some(&1));
        // an unknown register halts under Stop, naming it
        bus.store(VioAddress::compose(1, 0x0012_3450), 7, 11, &mut mem, &mut sink);
        assert!(sink.halted().map(|h| h.what.contains("UNHANDLED BUS ACCESS") && h.what.contains("0x123450")).unwrap_or(false));
        // and is only counted under Count, as is a store that reaches no unit
        let (mut bus, mut mem) = unit();
        let mut sink = Outbox::new();
        bus.store(VioAddress::compose(1, 0x0012_3450), 7, 11, &mut mem, &mut sink);
        bus.store(VioAddress::compose(5, 0x0012_3450), 7, 12, &mut mem, &mut sink);
        assert!(sink.halted().is_none());
        assert_eq!(bus.access.unhandled.len(), 2);
    }

    #[test]
    fn a_dma_with_the_service_processor_is_completed_by_an_ssopc_in_either_direction_and_nothing_else_on_the_short_doorbell_is() {
        // the SP communication area's read, 0x80 bytes FROM the SP; a VPD write's record, 0x64
        // bytes TO the SP.
        let from = [0x0100_0000_0000_0080, 0x21000, 0, 0, 0];
        let to = [0x0300_0000_0000_0064, 0x21000, 0, 0, 0];
        assert_eq!(wire::DmaRequest::decode(from).direction, wire::DmaDirection::FromSp);
        assert_eq!(wire::DmaRequest::decode(to).direction, wire::DmaDirection::ToSp);
        let req = wire::DmaRequest::decode(to);
        assert_eq!((req.len, req.field(), req.unit, req.io_addr.get(), req.sp_addr.get()), (0x64, 4, SpUnit::Unit0.unit(), 0x21000, 0));
        for dma in [from, to] {
            let (mut bus, mut mem, _) = unit_with_sp();
            short_doorbell(&mut bus, &mut mem, dma, 1_000);
            let out = run(&mut bus, &mut mem, 1_001, 1_000 + 10 * DEFAULT_SUOPC_LATENCY);
            assert_eq!(out.len(), 1);
            assert_eq!((out[0].0, out[0].1[0], out[0].1[ring::OFF_FLAGS]), ("ssopc", ring::OPCODE_SSOPC, 0x03));
        }
        // without a service processor, or to another unit, it is declined: nothing posted
        let (mut bus, mut mem) = unit();
        short_doorbell(&mut bus, &mut mem, from, 1_000);
        assert!(run(&mut bus, &mut mem, 1_001, 1_000 + 10 * DEFAULT_SUOPC_LATENCY).is_empty());
        let (mut bus, mut mem, _) = unit_with_sp();
        short_doorbell(&mut bus, &mut mem, [0x0500_0000_0000_0080, 0x21000, 0, 0, 0], 1_000);
        assert!(run(&mut bus, &mut mem, 1_001, 1_000 + 10 * DEFAULT_SUOPC_LATENCY).is_empty());
    }
}

#[cfg(test)]
mod next_owed_tests {
    use super::*;

    fn owed(due: u64) -> Owed {
        Owed {
            key: RequestKey { rrcb: 0x1000, command: 0x2001, id: due as u32 },
            kind: Kind::Command,
            conn: 1,
            status: 0,
            due,
            armed_at: 0,
            assign_conn: None,
            station_id: None,
            blob: None,
            tries: 0,
        }
    }


    /// Memory that refuses every access: a ring base programmed where no storage answers.
    struct Refusing;
    impl GuestMemory for Refusing {
        fn read(&mut self, at: Real, into: &mut [u8]) -> Result<(), crate::mem::MemError> {
            Err(crate::mem::MemError { real: at.get(), len: into.len(), what: "test: no storage" })
        }
        fn write(&mut self, at: Real, from: &[u8]) -> Result<(), crate::mem::MemError> {
            Err(crate::mem::MemError { real: at.get(), len: from.len(), what: "test: no storage" })
        }
    }

    /// Ticks an op-end owed at step 100 to a unit whose ring is at `base` (or never programmed)
    /// in `mem`, at every deadline the bus names for up to 1000 ticks: the halts and declines
    /// it reported, the ticks it was given, and whether it is still busy after.
    fn refused_op_end(base: Option<u64>, mem: &mut dyn GuestMemory) -> (Vec<String>, usize, u32, bool) {
        let mut iop = Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test"));
        iop.owed.push(owed(100));
        let mut bus = SpdBus::new(1).with_unit(iop);
        if let Some(base) = base {
            bus.store(VioAddress::compose(1, wire::reg::STACK_BASE), base, 0, mem, &mut Outbox::new());
        }
        let (mut at, mut halts, mut declines, mut ticks) = (100u64, Vec::new(), 0usize, 0u32);
        while ticks < 1000 {
            let mut sink = Outbox::new();
            bus.tick(at, mem, &mut sink);
            ticks += 1;
            declines += sink.declines().count();
            halts.extend(sink.drain().into_iter().filter_map(|e| match e {
                Event::Halt(h) => Some(h.what),
                _ => None,
            }));
            match bus.next_deadline() {
                Some(d) => at = d.max(at + 1),
                None => break,
            }
        }
        assert!(bus.units[0].owed.is_empty(), "the op-end is not kept to be retried");
        (halts, declines, ticks, bus.busy(at + 1, 1))
    }

    #[test]
    fn an_op_end_a_ring_at_storage_that_does_not_answer_refuses_stops_the_run_once() {
        let (halts, declines, ticks, busy) = refused_op_end(Some(0xdead_0000), &mut Refusing);
        assert_eq!(halts.len(), 1, "{halts:?}");
        assert!(halts[0].contains("0x64") && halts[0].contains("slot 0xdead0000"), "{}", halts[0]);
        assert_eq!(declines, 0);
        assert_eq!(ticks, 1, "nothing is left to come back for");
        assert!(!busy, "the unit is not left busy");
    }

    #[test]
    fn an_op_end_with_no_ring_programmed_stops_the_run_once() {
        let (halts, declines, ticks, busy) = refused_op_end(None, &mut crate::mem::FlatMemory::new());
        assert_eq!(halts.len(), 1, "{halts:?}");
        assert!(halts[0].contains("never programmed"), "{}", halts[0]);
        assert_eq!((declines, ticks, busy), (0, 1, false));
    }

    #[test]
    fn nothing_owed_is_none_even_with_a_deadline_scheduled() {
        let mut bus = SpdBus::new(1).with_unit(Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test")));
        bus.scheduler.at(5_000); // a retry / controller deadline: not something owed
        assert_eq!(bus.next_owed(), None);
    }

    #[test]
    fn the_earliest_op_end_or_flow_control_completion_is_owed() {
        let mut iop = Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test"));
        iop.owed.push(owed(9_000));
        iop.owed.push(owed(7_000));
        iop.suopc_due.push(Suopc::taken(8_000));
        let bus = SpdBus::new(1).with_unit(iop);
        assert_eq!(bus.next_owed(), Some(7_000));

        let mut iop = Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test"));
        iop.owed.push(owed(9_000));
        iop.suopc_due.push(Suopc::taken(6_500));
        let bus = SpdBus::new(1).with_unit(iop);
        assert_eq!(bus.next_owed(), Some(6_500));
    }

    /// A controller that only polls (a quiet wire), or also has a deadline of its own; it
    /// records the backlog the bus told it.
    struct Poller {
        poll: Option<u64>,
        deadline: Option<u64>,
        queued: std::rc::Rc<std::cell::Cell<Option<usize>>>,
    }
    impl crate::ioa::Ioa for Poller {
        fn name(&self) -> String {
            "poller".into()
        }
        fn accepts(&self, _s: crate::ipcf::ServiceSelector) -> bool {
            false
        }
        fn command(&mut self, cmd: &crate::ioa::Command<'_>, _d: &mut crate::rrcb::DataIn<'_>) -> crate::ioa::Outcome {
            crate::ioa::Outcome::Halt(cmd.dump())
        }
        fn next_deadline(&self) -> Option<u64> {
            self.deadline
        }
        fn next_poll(&self) -> Option<u64> {
            self.poll
        }
        fn inbound_queued(&mut self, queued: usize) {
            self.queued.set(Some(queued));
        }
    }

    /// A controller far from its own deadline, counting the ticks it is given.
    struct Undue {
        ticks: std::rc::Rc<std::cell::Cell<u32>>,
    }
    impl crate::ioa::Ioa for Undue {
        fn name(&self) -> String {
            "undue".into()
        }
        fn accepts(&self, _s: crate::ipcf::ServiceSelector) -> bool {
            false
        }
        fn command(&mut self, cmd: &crate::ioa::Command<'_>, _d: &mut crate::rrcb::DataIn<'_>) -> crate::ioa::Outcome {
            crate::ioa::Outcome::Halt(cmd.dump())
        }
        fn tick(&mut self, _step: u64) -> Vec<InboundRecord> {
            self.ticks.set(self.ticks.get() + 1);
            Vec::new()
        }
        fn next_deadline(&self) -> Option<u64> {
            Some(u64::MAX / 2)
        }
    }

    /// The workstation controller's rare backstop look rests on this: the machine hands an
    /// operator record to the display and ticks the bus, and the bus ticks every controller,
    /// not only those whose deadline has come.
    #[test]
    fn every_controller_is_ticked_at_a_bus_tick_due_or_not() {
        let ticks = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut iop = Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test"));
        iop.ioas.push(Box::new(Undue { ticks: ticks.clone() }));
        let mut bus = SpdBus::new(1).with_unit(iop);
        let (mut mem, mut sink) = (crate::mem::FlatMemory::new(), Outbox::new());
        bus.tick(1_000, &mut mem, &mut sink);
        bus.tick(2_000, &mut mem, &mut sink);
        assert_eq!(ticks.get(), 2);
    }

    #[test]
    fn a_controllers_poll_is_ticked_at_but_does_not_make_the_bus_busy() {
        let seen = std::rc::Rc::new(std::cell::Cell::new(None));
        let mut iop = Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test"));
        iop.ioas.push(Box::new(Poller { poll: Some(20_000), deadline: None, queued: seen.clone() }));
        let mut bus = SpdBus::new(1).with_unit(iop);
        let (mut mem, mut sink) = (crate::mem::FlatMemory::new(), Outbox::new());
        bus.tick(1_000_000, &mut mem, &mut sink);
        assert_eq!(seen.get(), Some(0), "the controller is told the unit's backlog before its tick");
        assert_eq!(bus.next_deadline(), Some(20_000), "the poll is ticked at");
        assert!(!bus.busy(1_000_000, 0), "a poll is not work");
        // A deadline of the controller's own is.
        bus.units[0].ioas[0] = Box::new(Poller { poll: Some(20_000), deadline: Some(30_000), queued: seen });
        bus.tick(1_000_000, &mut mem, &mut sink);
        assert_eq!(bus.next_deadline(), Some(20_000));
        assert!(bus.busy(1_000_000, 0));
    }
    #[test]
    fn a_controller_attaches_in_front_of_the_last_and_not_once_a_connection_is_open() {
        let mut iop = Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test"));
        iop.ioas.push(Box::new(Speaker(0)));
        iop.ioas.push(Box::new(crate::ioa::LastResortIoa));
        iop.attach_before_last(Box::new(Speaker(1))).unwrap();
        let names: Vec<String> = iop.ioas.iter().map(|a| a.name()).collect();
        assert_eq!(names.len(), 3);
        assert!(names[2].contains("last resort"), "{names:?}");
        iop.conns.open(0x1c002, crate::ipcf::ServiceSelector::IOP_CONTROL, Some(0), 0);
        let why = iop.attach_before_last(Box::new(Speaker(0))).unwrap_err();
        assert!(why.contains("1 connections are open"), "{why}");
        assert_eq!(iop.ioas.len(), 3);
    }

    /// A controller that counts its resets.
    struct Resettable(std::rc::Rc<std::cell::Cell<u32>>);
    impl crate::ioa::Ioa for Resettable {
        fn name(&self) -> String {
            "resettable".into()
        }
        fn accepts(&self, _s: crate::ipcf::ServiceSelector) -> bool {
            false
        }
        fn command(&mut self, cmd: &crate::ioa::Command<'_>, _d: &mut crate::rrcb::DataIn<'_>) -> crate::ioa::Outcome {
            crate::ioa::Outcome::Halt(cmd.dump())
        }
        fn reset(&mut self, _step: u64) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn starting_over_resets_the_controllers_and_forgets_the_buses_own_state() {
        let resets = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut iop = Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test"));
        iop.ioas.push(Box::new(Resettable(resets.clone())));
        let first = iop.conns.open(0x1c002, crate::ipcf::ServiceSelector::IOP_CONTROL, Some(0), 0);
        iop.owned_pages.extend([4, 5]);
        iop.inbound_pages.push(5);
        iop.suopc_due.push(Suopc::taken(9_000));
        iop.inbound.push((
            InboundRecord { class: 0, mtype: 0, msgdata: vec![0; 12], buffer: Vec::new(), spill: Vec::new(), conn: first, why: "test".into(), from_unit: None, answer: None },
            1,
            false,
        ));
        let key = RequestKey { rrcb: 0x1000, command: 0x0d10, id: 7 };
        iop.owed.push(Owed { key, kind: Kind::Command, conn: first, status: 0, due: 9_500, armed_at: 9_000, assign_conn: None, station_id: None, blob: None, tries: 0 });
        iop.completed.insert(RequestKey { rrcb: 0x2000, command: 0x0d10, id: 8 }, 8_000);
        let what = iop.start_over(10_000);
        assert_eq!(resets.get(), 1);
        assert!(what.contains("2 pages, 1 of them outstanding, 1 queued records, 1 op-ends and 1 flow-control completions owed, 0 parked commands and 1 connections"), "{what}");
        assert!(iop.owned_pages.is_empty() && iop.inbound_pages.is_empty());
        assert!(iop.inbound.is_empty() && iop.suopc_due.is_empty() && iop.conns.is_empty());
        // The IPL before's op-ends are not posted into the new IPL's ring.
        assert!(iop.owed.is_empty() && iop.completed.is_empty());
        assert!(!iop.work_pending());
        // The new IPL's connections are new ids: nothing it opens is mistaken for an old one.
        let again = iop.conns.open(0x1c002, crate::ipcf::ServiceSelector::IOP_CONTROL, Some(0), 10_000);
        assert!(again > first);
    }

    /// A controller whose tick hands the bus one record with a buffer of `len` bytes.
    struct Speaker(usize);
    impl crate::ioa::Ioa for Speaker {
        fn name(&self) -> String {
            "speaker".into()
        }
        fn accepts(&self, _s: crate::ipcf::ServiceSelector) -> bool {
            false
        }
        fn command(&mut self, cmd: &crate::ioa::Command<'_>, _d: &mut crate::rrcb::DataIn<'_>) -> crate::ioa::Outcome {
            crate::ioa::Outcome::Halt(cmd.dump())
        }
        fn tick(&mut self, _step: u64) -> Vec<InboundRecord> {
            let len = std::mem::take(&mut self.0);
            if len == 0 {
                return Vec::new();
            }
            vec![InboundRecord { class: 0, mtype: 0, msgdata: vec![0; 12], buffer: vec![0x5a; len], spill: Vec::new(), conn: 3, why: "test".into(), from_unit: None, answer: None }]
        }
    }

    #[test]
    fn an_inbound_buffer_longer_than_its_page_halts_and_is_never_queued() {
        // A buffer with no in-line data to move out of line: it fits only when it ends short of
        // its page.
        let max = IN_LINE_MAX.value();
        for (len, halts) in [(max, false), (max + 1, true), (PAGE_LEN, true), (PAGE_LEN + 1, true), (65_536, true)] {
            let longer = len > PAGE_LEN;
            let mut iop = Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test"));
            iop.ioas.push(Box::new(Speaker(len)));
            let mut bus = SpdBus::new(1).with_unit(iop);
            let (mut mem, mut sink) = (crate::mem::FlatMemory::new(), Outbox::new());
            bus.tick(1_000, &mut mem, &mut sink);
            match sink.halted() {
                Some(h) => {
                    assert!(halts, "{len}: {h:?}");
                    assert!(h.what.contains("speaker")
                            && h.what.contains(if longer { "longer than the 4096-byte page" } else { "fills the 4096-byte page" }), "{}", h.what);
                }
                None => assert!(!halts, "{len} bytes were not refused"),
            }
            assert_eq!(bus.units[0].inbound.len(), usize::from(!halts), "{len}: queued only when it fits");
        }
    }
}

#[cfg(test)]
mod inbound_flow_tests {
    //! The system's side of the records a unit posts: a response releases a page, a refusal
    //! (form 0x82) releases it and -- queue full -- keeps the record for the RestartQ the
    //! system's queue-available (form 0x0f) asks for, and a window with every page out waits
    //! rather than scanning again at every tick.
    use super::*;
    use crate::iommu::Window;
    use crate::mem::FlatMemory;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    const TABLE: u64 = 0x10_0000;
    const RING: u64 = 0x20_0000;
    const FRAME0: u64 = 0x3000;

    /// A controller that hands the bus whatever the test queued for it, and keeps the wire,
    /// extended status and reply length of every answer it is told of.
    type Told = Rc<RefCell<Vec<([u8; 12], Option<[u8; 16]>, usize)>>>;
    struct Feeder(Rc<RefCell<VecDeque<InboundRecord>>>, Told);
    impl crate::ioa::Ioa for Feeder {
        fn inbound_taken(&mut self, t: &crate::ioa::Taken<'_>) {
            self.1.borrow_mut().push((*t.wire, t.ext, t.reply.len()));
        }
        fn name(&self) -> String {
            "feeder".into()
        }
        fn accepts(&self, _s: ServiceSelector) -> bool {
            false
        }
        fn command(&mut self, cmd: &Command<'_>, _d: &mut DataIn<'_>) -> Outcome {
            Outcome::Halt(cmd.dump())
        }
        fn tick(&mut self, _step: u64) -> Vec<InboundRecord> {
            self.0.borrow_mut().drain(..).collect()
        }
    }

    /// A record whose RRCB starts with `tag` and leaves +0x0c..+0x0f zero, as a controller's does.
    fn record(conn: u32, tag: u8) -> InboundRecord {
        let mut buffer = vec![tag; 0x20];
        buffer[0x0c..0x10].fill(0);
        InboundRecord { class: 0xc0, mtype: 0x81, msgdata: vec![0; 12], buffer, spill: Vec::new(), conn, why: format!("{tag}"), from_unit: None, answer: None }
    }

    struct Rig {
        bus: SpdBus,
        mem: FlatMemory,
        feed: Rc<RefCell<VecDeque<InboundRecord>>>,
        told: Told,
        step: u64,
    }

    /// A unit the system has given `pages` pages of its window (and asked for no more), and a
    /// free ring.
    fn rig(pages: u64) -> Rig {
        let mut r = bare(pages);
        let iop = &mut r.bus.units[0];
        iop.given_pages = (0..pages as u32).map(|i| 0x40 + i).collect();
        iop.storage = Storage::Asking { asked: None, more: false };
        r
    }

    /// A unit with `pages` valid, unused pages in its window, none given, and a free ring.
    fn bare(pages: u64) -> Rig {
        let mut mem = FlatMemory::new();
        for i in 0..pages {
            let v48 = ((FRAME0 + i) << 4) | 0x8;
            let mut e = [0u8; 8];
            e[1..7].copy_from_slice(&v48.to_be_bytes()[2..8]);
            mem.place(TABLE + (0x40 + i) * 8, &e);
        }
        let mut iop = Iop::new(1, BusUnit::new(1).unwrap(), Declared::new(0, "test"));
        iop.iommu.program(0, Window { table: TABLE, start: 0x40, size: 1 });
        iop.ring.program_base(RING);
        let feed = Rc::new(RefCell::new(VecDeque::new()));
        let told = Told::default();
        iop.ioas.push(Box::new(Feeder(feed.clone(), told.clone())));
        let mut r = Rig { bus: SpdBus::new(1).with_unit(iop), mem, feed, told, step: 1_000 };
        r.free_ring();
        r
    }

    impl Rig {
        /// The guest drains the interrupt stack.
        fn free_ring(&mut self) {
            let (slots, stride) = (self.bus.units[0].ring.slots(), self.bus.units[0].ring.geometry.stride);
            for i in 0..slots {
                self.mem.place(RING + i * stride, &[ring::FREE]);
            }
        }
        /// Tick `n` times, the guest draining between: the inbound records posted.
        fn run(&mut self, n: usize) -> (Vec<Vec<u8>>, Outbox) {
            let mut sink = Outbox::new();
            let mut got = Vec::new();
            for _ in 0..n {
                self.step += 1;
                self.bus.tick(self.step, &mut self.mem, &mut sink);
                for e in &sink.events {
                    if let Event::Posted { kind: "inbound", record, .. } = e {
                        got.push(record.clone());
                    }
                }
                sink.events.retain(|e| !matches!(e, Event::Posted { .. }));
                self.free_ring();
            }
            (got, sink)
        }
        fn doorbell(&mut self, wire: [u8; 12]) -> Outbox {
            let mut sink = Outbox::new();
            let w0 = u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]) as u64;
            let w1 = u64::from_be_bytes(wire[4..12].try_into().unwrap());
            self.step += 1;
            self.bus.store(VioAddress::compose(1, wire::reg::DOORBELL), w0, self.step, &mut self.mem, &mut sink);
            self.bus.store(VioAddress::compose(1, wire::reg::DOORBELL + 8), w1, self.step, &mut self.mem, &mut sink);
            sink
        }
        fn iop(&self) -> &Iop {
            &self.bus.units[0]
        }
        /// The RRCB a record points at, as the guest reads it.
        fn rrcb_of(&mut self, rec: &[u8]) -> Vec<u8> {
            let token = token_of(rec);
            let real = (FRAME0 + u64::from((token >> 12) - 0x40)) << 12;
            self.mem.snapshot(real, 0x20)
        }
        fn buffer_of(&mut self, rec: &[u8]) -> u8 {
            self.rrcb_of(rec)[0]
        }
        /// The id the bus named a record by: its RRCB's +0x0c, which the system echoes.
        fn id_of(&mut self, rec: &[u8]) -> u32 {
            u32::from_be_bytes(self.rrcb_of(rec)[0x0c..0x10].try_into().unwrap())
        }
    }

    fn token_of(rec: &[u8]) -> u32 {
        u32::from_be_bytes(rec[0x10..0x14].try_into().unwrap())
    }

    /// The system's queue-full refusal: +4 the refused RRCB's +0x0c, +8 10 01 gg 00.
    fn refusal(id: u32, group: u8) -> [u8; 12] {
        let t = id.to_be_bytes();
        [0, 0, 0, 0x82, t[0], t[1], t[2], t[3], 0x10, 0x01, group, 0]
    }

    const RESPONSE: [u8; 12] = [0, 0, 0, 0x02, 0, 0, 0, 0, 0, 0, 0, 0];

    #[test]
    fn a_queue_full_refusal_releases_the_page_and_the_restart_sends_the_record_again_in_order() {
        let mut r = rig(8);
        r.feed.borrow_mut().extend([record(3, 0xa), record(3, 0xb)]);
        let (posted, _) = r.run(4);
        assert_eq!(posted.len(), 2);
        let (ta, tb) = (token_of(&posted[0]), token_of(&posted[1]));
        let (ia, ib) = (r.id_of(&posted[0]), r.id_of(&posted[1]));
        assert!(ia != 0 && ib != 0 && ia != ib, "every request is named at its header's +0x0c");

        // The system refuses B, naming it.  Its page is free again, the record is held, the
        // group stops.
        let sink = r.doorbell(refusal(ib, 7));
        assert!(sink.declines().next().is_none(), "a refusal is not a decline");
        assert_eq!(r.iop().inbound_pages, vec![ta >> 12]);
        assert!(!r.iop().inbound_pages.contains(&(tb >> 12)));
        assert_eq!((r.iop().counters.refused, r.iop().refused.len()), (1, 1));
        assert_eq!(r.iop().full_groups, vec![7]);

        // Nothing newer on that connection overtakes it, and the controller is told it is held.
        r.feed.borrow_mut().push_back(record(3, 0xd));
        let (posted, _) = r.run(5);
        assert!(posted.is_empty(), "the group refuses: nothing on its connection is posted");
        assert_eq!(r.iop().backlog(), 2);
        // Another connection, in no group known to refuse, still goes.
        r.feed.borrow_mut().push_back(record(9, 0xe));
        assert_eq!(r.run(3).0.len(), 1);

        // A response releases the OLDEST page still out: A's.
        r.doorbell(RESPONSE);
        assert!(!r.iop().inbound_pages.contains(&(ta >> 12)));
        assert_eq!(r.iop().inbound_pages.len(), 1, "E's");

        // Queue space available: the RestartQ first, then B, then D.
        let sink = r.doorbell([0, 0, 0, 0x0f, 0, 0, 0, 7, 0, 0, 0, 0]);
        assert!(sink.declines().next().is_none());
        let (posted, _) = r.run(6);
        assert_eq!(posted.len(), 3, "{posted:02x?}");
        assert_eq!((posted[0][0x09], posted[0][0x0f], posted[0][0x13]), (ring::BTM_CLASS, wire::RESTART_Q, 7));
        assert_eq!(&posted[0][0x10..0x13], &[0, 0, 0], "the RestartQ has no buffer: +4..+6 zero, +7 the group");
        assert_eq!(r.buffer_of(&posted[1]), 0xb);
        assert_eq!(r.buffer_of(&posted[2]), 0xd);
        assert!(r.iop().full_groups.is_empty() && r.iop().refused.is_empty());
        assert_eq!(r.iop().counters.restarts, 1);
    }

    #[test]
    fn a_refusal_from_before_the_restart_goes_again_behind_it_without_waiting() {
        // The group refused A; its queue-available arrives; a record on another of its
        // connections, posted before the RestartQ, is refused by the group as it still was.
        let mut r = rig(8);
        r.feed.borrow_mut().push_back(record(3, 0xa));
        let (posted, _) = r.run(2);
        let ia = r.id_of(&posted[0]);
        r.doorbell(refusal(ia, 7));
        r.feed.borrow_mut().push_back(record(4, 0xc));
        let (posted, _) = r.run(2);
        assert_eq!(posted.len(), 1, "connection 4 is in no group known to refuse: C goes");
        let ic = r.id_of(&posted[0]);
        r.doorbell([0, 0, 0, 0x0f, 0, 0, 0, 7, 0, 0, 0, 0]);
        // Before the RestartQ goes, the group refuses C, posted before it.
        r.doorbell(refusal(ic, 7));
        assert!(r.iop().full_groups.is_empty(), "not a new queue-full: the RestartQ is on its way");
        let (posted, _) = r.run(6);
        let order: Vec<u8> = posted
            .iter()
            .map(|p| if p[0x0f] == wire::RESTART_Q { 0 } else { r.rrcb_of(p)[0] })
            .collect();
        assert_eq!(order, vec![0, 0xa, 0xc], "the RestartQ, then A, then C");
        // A refusal of a record posted AFTER the RestartQ is the group full again.
        let ic = r.id_of(&posted[2]);
        r.doorbell(refusal(ic, 7));
        assert_eq!(r.iop().full_groups, vec![7]);
    }

    /// The buffer of each record posted, the RestartQ as 0.
    fn order_of(r: &mut Rig, posted: &[Vec<u8>]) -> Vec<u8> {
        posted.iter().map(|p| if p[0x0f] == wire::RESTART_Q { 0 } else { r.rrcb_of(p)[0] }).collect()
    }

    const QUEUE_AVAILABLE_7: [u8; 12] = [0, 0, 0, 0x0f, 0, 0, 0, 7, 0, 0, 0, 0];

    #[test]
    fn a_late_refusal_goes_again_ahead_of_its_connections_records_never_posted() {
        // A and B are out on connection 3; the group refuses A, and D, newer, waits.  The
        // queue-available comes, then the group refuses B, posted before the RestartQ.
        let mut r = rig(8);
        r.feed.borrow_mut().extend([record(3, 0xa), record(3, 0xb)]);
        let (posted, _) = r.run(4);
        let (ia, ib) = (r.id_of(&posted[0]), r.id_of(&posted[1]));
        r.doorbell(refusal(ia, 7));
        r.feed.borrow_mut().push_back(record(3, 0xd));
        assert!(r.run(4).0.is_empty(), "D waits while the group refuses");
        r.doorbell(QUEUE_AVAILABLE_7);
        let sink = r.doorbell(refusal(ib, 7));
        let traced = sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("sent again on connection 3, queued at 2 of 3")));
        assert!(traced, "the trace names where it went");
        let (posted, _) = r.run(8);
        assert_eq!(order_of(&mut r, &posted), vec![0, 0xa, 0xb, 0xd], "the connection's records in the order they came");
    }

    #[test]
    fn a_late_refusal_after_a_record_sent_again_has_gone_goes_behind_the_ones_still_queued() {
        // A, B and C are out on connection 3; the group refuses A and B; E, newer, waits.  The
        // RestartQ and A go; then the group refuses C, posted before the RestartQ.
        let mut r = rig(8);
        r.feed.borrow_mut().extend([record(3, 0xa), record(3, 0xb), record(3, 0xc)]);
        let (posted, _) = r.run(6);
        let ids: Vec<u32> = posted.iter().map(|p| r.id_of(p)).collect();
        r.doorbell(refusal(ids[0], 7));
        r.doorbell(refusal(ids[1], 7));
        r.feed.borrow_mut().push_back(record(3, 0xe));
        assert!(r.run(4).0.is_empty());
        r.doorbell(QUEUE_AVAILABLE_7);
        let (first, _) = r.run(2);
        let mut order = order_of(&mut r, &first);
        assert_eq!(order, vec![0, 0xa], "the RestartQ and A have gone");
        let flags: Vec<(u32, bool)> = r.iop().inbound.iter().map(|(q, _, again)| (q.conn, *again)).collect();
        assert_eq!(flags, vec![(3, true), (3, false)], "B sent again, E never posted");
        r.doorbell(refusal(ids[2], 7));
        let (rest, _) = r.run(8);
        order.extend(order_of(&mut r, &rest));
        assert_eq!(order, vec![0, 0xa, 0xb, 0xc, 0xe]);
    }

    #[test]
    fn two_late_refusals_on_a_connection_keep_their_order() {
        let mut r = rig(8);
        r.feed.borrow_mut().extend([record(3, 0xa), record(3, 0xb), record(3, 0xc)]);
        let (posted, _) = r.run(6);
        let ids: Vec<u32> = posted.iter().map(|p| r.id_of(p)).collect();
        r.doorbell(refusal(ids[0], 7));
        r.feed.borrow_mut().push_back(record(3, 0xd));
        assert!(r.run(4).0.is_empty());
        r.doorbell(QUEUE_AVAILABLE_7);
        r.doorbell(refusal(ids[1], 7));
        r.doorbell(refusal(ids[2], 7));
        let (posted, _) = r.run(8);
        assert_eq!(order_of(&mut r, &posted), vec![0, 0xa, 0xb, 0xc, 0xd]);
    }

    #[test]
    fn a_late_refusal_on_a_connection_with_only_records_sent_again_goes_behind_them() {
        let mut r = rig(8);
        r.feed.borrow_mut().extend([record(3, 0xa), record(3, 0xb)]);
        let (posted, _) = r.run(4);
        let (ia, ib) = (r.id_of(&posted[0]), r.id_of(&posted[1]));
        r.doorbell(refusal(ia, 7));
        r.doorbell(QUEUE_AVAILABLE_7);
        r.doorbell(refusal(ib, 7));
        let (posted, _) = r.run(6);
        assert_eq!(order_of(&mut r, &posted), vec![0, 0xa, 0xb]);
    }

    /// A record on `conn` for the queue, sent again or not.
    fn queued(conn: u32, again: bool) -> (InboundRecord, u8, bool) {
        let mut q = record(conn, 0);
        q.conn = conn;
        (q, 0, again)
    }

    #[test]
    fn the_place_of_a_late_refusal_follows_its_own_connections_records() {
        let groups: HashMap<u32, u8> = [(3, 7), (4, 7)].into_iter().collect();
        let rq = (restart_q(7), NO_OWNER, false);
        // behind its records sent again, ahead of its records never posted
        let q = vec![rq.clone(), queued(3, true), queued(4, true), queued(3, true), queued(3, false)];
        assert_eq!(late_refusal_at(&q, &groups, 7, 3), 4);
        // only records sent again: behind the last, even past another connection's record
        let q = vec![rq.clone(), queued(3, true), queued(9, false), queued(3, true)];
        assert_eq!(late_refusal_at(&q, &groups, 7, 3), 4);
        // none of its own: behind the RestartQ and the group's run
        let q = vec![rq.clone(), queued(3, true), queued(4, false), queued(9, false), queued(3, false)];
        assert_eq!(late_refusal_at(&q, &groups, 7, 8), 3);
        // the RestartQ gone already: the run from the front
        let q = vec![queued(4, true), queued(9, false)];
        assert_eq!(late_refusal_at(&q, &groups, 7, 8), 1);
    }

    #[test]
    fn the_state_saves_and_reads_at_version_1_without_the_flags_at_2_with_them_at_3_with_the_addresses_at_4_with_the_cards_and_at_6_with_pieces() {
        use solstice_formats::state::{Reader, Writer};
        let mut r = rig(8);
        r.feed.borrow_mut().extend([record(3, 0xa), record(3, 0xb)]);
        let (posted, _) = r.run(4);
        let ia = r.id_of(&posted[0]);
        r.doorbell(refusal(ia, 7));
        r.doorbell(QUEUE_AVAILABLE_7);
        assert!(r.iop().inbound.iter().any(|(_, _, again)| *again), "A is queued, sent again");
        // the IOP's own fields: its controllers (a test feeder keeps no state) set aside
        r.bus.units[0].ioas.clear();
        let save = |iop: &Iop, version: u16| {
            let mut w = Writer::new();
            iop.save_state(&mut w, version).unwrap();
            w.into_bytes()
        };
        let (v1, v2) = (save(r.iop(), 1), save(r.iop(), 2));
        let mut back = rig(8);
        back.bus.units[0].ioas.clear();
        let mut rd = Reader::new(&v1, "v1");
        back.bus.units[0].load_state(&mut rd, 1).unwrap();
        rd.finish().unwrap();
        assert!(back.iop().inbound.iter().all(|(_, _, again)| !again), "version 1 marks none sent again");
        assert_eq!(save(back.iop(), 1), v1, "and saves again at version 1 as it read");
        let mut rd = Reader::new(&v2, "v2");
        back.bus.units[0].load_state(&mut rd, 2).unwrap();
        rd.finish().unwrap();
        assert_eq!(save(back.iop(), 2), v2, "version 2 keeps the flags");
        assert!(back.iop().ext_status.is_empty(), "version 2 names no extended status");
        // version 3: the extended-status addresses of the requests not yet posted
        r.bus.units[0].ext_status.insert(RequestKey { rrcb: 0x1d000, command: 0x0100, id: 0x1a000 }, IoAddress::from(0x41058));
        let v3 = save(r.iop(), 3);
        let mut rd = Reader::new(&v3, "v3");
        back.bus.units[0].load_state(&mut rd, 3).unwrap();
        rd.finish().unwrap();
        assert_eq!(back.iop().ext_status.get(&RequestKey { rrcb: 0x1d000, command: 0x0100, id: 0x1a000 }), Some(&IoAddress::from(0x41058)));
        assert_eq!(save(back.iop(), 3), v3, "version 3 keeps the addresses");
        // version 4 changes only what a controller writes (a display's Text Assist screen);
        // version 5: an IOP of its own's unit, its state, and the requests rung to it
        let card = |iop: Iop| iop.with_card(CardIop::new(3, Declared::new(0xf2f6_f1f7, "test"), Declared::new(0xa100_0000, "test")));
        r.bus.units[0] = card(std::mem::replace(&mut r.bus.units[0], Iop::new(0, BusUnit::default(), Declared::new(0, "test"))));
        back.bus.units[0] = card(std::mem::replace(&mut back.bus.units[0], Iop::new(0, BusUnit::default(), Declared::new(0, "test"))));
        let four = BusUnit::new(4).unwrap();
        r.bus.units[0].cards[0].unit = Some(four);
        r.bus.units[0].cards[0].enabled = true;
        r.bus.units[0].cards[0].reported = Some(four);
        r.bus.units[0].cards[0].install = InstallPhase::Initialized;
        r.bus.units[0].card_requests.insert(RequestKey { rrcb: 0x1e000, command: 0x0100, id: 0x1b000 }, four);
        let v5 = save(r.iop(), 5);
        let mut rd = Reader::new(&v5, "v5");
        back.bus.units[0].load_state(&mut rd, 5).unwrap();
        rd.finish().unwrap();
        assert_eq!(back.iop().cards, r.iop().cards, "the card's unit, enabled, reported and loaded");
        assert_eq!(back.iop().card_of_unit(four), Some(3));
        assert_eq!(save(back.iop(), 5), v5, "version 5 keeps the cards");
        // version 6: a held command's DATA-IN buffer in the pieces of real storage it occupies
        let owed = Owed {
            key: RequestKey { rrcb: 0x1f000, command: 0x2000, id: 0x1c000 },
            kind: Kind::Command,
            conn: 3,
            status: 0,
            due: PARKED,
            armed_at: 7,
            assign_conn: None,
            station_id: None,
            blob: None,
            tries: 0,
        };
        let two = vec![vec![(Real::new(0x60ff8), 8), (Real::new(0x80000), 0x1000)], vec![(Real::new(0x90000), 0x200)]];
        r.bus.units[0].parked.push(Parked { ioa: 0, ticket: 9, owed, segs: two.clone() });
        r.bus.units[0].parking = Some((0, 10, two.clone()));
        let v6 = save(r.iop(), 6);
        let mut rd = Reader::new(&v6, "v6");
        back.bus.units[0].load_state(&mut rd, 6).unwrap();
        rd.finish().unwrap();
        assert_eq!(back.iop().parked[0].segs, two, "each buffer's pieces");
        assert_eq!(back.iop().parking.as_ref().map(|p| &p.2), Some(&two));
        assert_eq!(save(back.iop(), 6), v6, "version 6 keeps the pieces");
        // ...and version 5 holds one (address, length) per buffer, read as one piece apiece
        let one = vec![vec![(Real::new(0x60ff8), 0x1008)], vec![(Real::new(0x90000), 0x200)]];
        let v5 = save(r.iop(), 5);
        let mut rd = Reader::new(&v5, "v5 held");
        back.bus.units[0].load_state(&mut rd, 5).unwrap();
        rd.finish().unwrap();
        assert_eq!(back.iop().parked[0].segs, one);
        assert_eq!(back.iop().parking.as_ref().map(|p| &p.2), Some(&one));
        assert_eq!(save(back.iop(), 5), v5);
        assert_eq!(STATE_VERSION, 6);
    }

    #[test]
    fn a_refusal_for_a_fault_in_the_record_releases_the_page_and_drops_it() {
        let mut r = rig(4);
        r.feed.borrow_mut().push_back(record(3, 0xa));
        let (posted, _) = r.run(2);
        let t = r.id_of(&posted[0]).to_be_bytes();
        let sink = r.doorbell([0, 0, 0, 0x82, t[0], t[1], t[2], t[3], 0x11, 0x22, 0, 0]);
        assert!(sink.declines().next().is_none());
        assert!(r.iop().inbound_pages.is_empty() && r.iop().refused.is_empty() && r.iop().full_groups.is_empty());
        assert_eq!(r.iop().counters.refused_dropped, 1);
        // A refusal naming no request outstanding is declined, not guessed at.
        let sink = r.doorbell(refusal(0x999, 1));
        assert_eq!(sink.declines().count(), 1);
        let sink = r.doorbell(refusal(0, 1));
        assert_eq!(sink.declines().count(), 1);
    }

    #[test]
    fn a_window_with_every_page_out_waits_for_a_response_rather_than_scanning_each_tick() {
        let mut r = rig(2);
        r.feed.borrow_mut().extend([record(3, 1), record(3, 2), record(3, 3)]);
        let (posted, sink) = r.run(1_000);
        assert_eq!(posted.len(), 2, "two pages, two records out");
        assert_eq!(sink.declines().count(), 1, "one look found no page; the next is not before the wait ends");
        let until = r.iop().pages_wait.expect("waiting for a page");
        assert!(until > r.step);
        assert_eq!(r.bus.next_deadline(), Some(until), "ticked again at the wait's end, not at the next poll");

        // A response frees a page and ends the wait: the third goes at the next tick.
        r.doorbell(RESPONSE);
        assert!(r.iop().pages_wait.is_none());
        let (posted, sink) = r.run(3);
        assert_eq!((posted.len(), sink.declines().count()), (1, 0));
        assert_eq!(r.buffer_of(&posted[0]), 3);
    }

    #[test]
    fn a_record_without_a_buffer_goes_while_every_page_is_out() {
        let mut r = rig(1);
        r.feed.borrow_mut().extend([record(3, 1), record(3, 2)]);
        r.run(4);
        assert!(r.iop().pages_wait.is_some());
        // Queue space available for a group never refused: the RestartQ goes all the same.
        r.doorbell([0, 0, 0, 0x0f, 0, 0, 0, 5, 0, 0, 0, 0]);
        let (posted, _) = r.run(3);
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0][0x0f], wire::RESTART_Q);
    }

    /// A tick with every page out and a queue of records that need one ends after ONE look:
    /// the page wait puts every buffered record off, whatever their number, and the tick
    /// declines once, not once per record and not forever.  (The `no_page_for` backstop in
    /// `tick` is never reached while the wait is set; run under `ulimit -v` and a timeout.)
    #[test]
    fn a_tick_with_every_page_out_ends_after_one_look_however_many_records_wait() {
        let mut r = rig(1);
        r.feed.borrow_mut().extend((1..=64).map(|k| record(3, k)));
        let (posted, sink) = r.run(1_000);
        assert_eq!(posted.len(), 1, "the one page, one record out");
        assert_eq!(sink.declines().count(), 1, "one look found no page; none after it before the wait ends");
        assert_eq!(r.iop().inbound.len(), 63, "the rest wait, none dropped");
        let until = r.iop().pages_wait.expect("waiting for a page");
        assert!(until > r.step);
        assert_eq!(r.bus.next_deadline(), Some(until));
        // A response frees the page: one more goes, and the look after it is again one.
        r.doorbell(RESPONSE);
        let (posted, sink) = r.run(1_000);
        assert_eq!((posted.len(), sink.declines().count(), r.iop().inbound.len()), (1, 1, 62));
    }

    /// Places an SLCB naming `pages` (indices of the window) at entry 0x60 of the window and
    /// returns the 0x07 answer that names it.
    fn slcb(r: &mut Rig, pages: &[u32]) -> [u8; 12] {
        let frame = 0x5000u64;
        let v48 = (frame << 4) | 0x8;
        let mut e = [0u8; 8];
        e[1..7].copy_from_slice(&v48.to_be_bytes()[2..8]);
        r.mem.place(TABLE + 0x60 * 8, &e);
        let mut b = vec![0u8; 8];
        b[4..6].copy_from_slice(&(pages.len() as u16).to_be_bytes());
        b[6..8].copy_from_slice(&0x1000u16.to_be_bytes());
        for p in pages {
            b.extend_from_slice(&(p << 12).to_be_bytes());
        }
        r.mem.place(frame << 12, &b);
        let len = (b.len() as u16).to_be_bytes();
        [0, STORAGE_REQUESTER, 0, 0x07, 0x00, 0x06, 0x00, 0x00, 0, 0, len[0], len[1]]
    }

    #[test]
    fn the_unit_asks_the_system_for_storage_and_writes_only_into_the_pages_it_gives() {
        let mut r = bare(8);
        r.feed.borrow_mut().extend([record(3, 1), record(3, 2), record(3, 3)]);
        let (posted, sink) = r.run(3);
        // The storage request goes first, and nothing is written anywhere.
        assert_eq!(posted.len(), 1, "{posted:02x?}");
        let q = &posted[0];
        assert_eq!((q[0x09], q[0x0d], q[0x0f]), (ring::BTM_CLASS, STORAGE_REQUESTER, wire::STORAGE_REQUEST));
        assert_eq!(&q[0x12..0x14], &STORAGE_ASK.to_be_bytes(), "+6 the bytes wanted");
        assert_eq!(&q[0x16..0x18], &0x1000u16.to_be_bytes(), "+0xa one buffer, a page");
        assert_eq!(&q[0x14..0x16], &[0, 0], "+8 zero");
        assert_eq!(sink.declines().count(), 0, "waiting for the answer is not a decline");
        assert!(r.iop().inbound_pages.is_empty());

        // The system gives pages 0x44 and 0x45: the records go there, and only there.
        let answer = slcb(&mut r, &[0x44, 0x45]);
        let sink = r.doorbell(answer);
        assert!(sink.declines().next().is_none());
        assert_eq!(r.iop().given_pages, vec![0x44, 0x45]);
        let (posted, _) = r.run(3);
        let pages: Vec<u32> = posted.iter().filter(|p| p[0x0f] == 0x81).map(|p| token_of(p) >> 12).collect();
        assert_eq!(pages, vec![0x44, 0x45]);
        // Both out: the unit asks for more rather than taking a page of its own.
        assert_eq!(posted.iter().filter(|p| p[0x0f] == wire::STORAGE_REQUEST).count(), 1);
        assert!(r.iop().owned_pages.is_empty(), "no page taken by scanning");
        // A response frees one: the third record goes into it.
        r.doorbell(RESPONSE);
        let (posted, _) = r.run(3);
        assert_eq!(posted.len(), 1);
        assert_eq!(token_of(&posted[0]) >> 12, 0x44);
        assert_eq!(r.buffer_of(&posted[0]), 3);
    }

    #[test]
    fn an_answer_that_leaves_the_requester_byte_zero_gives_its_pages_and_another_requesters_does_not() {
        // V4R3's answer: +0x01 zero, status 0, the SLCB listing the pages
        let mut r = bare(8);
        r.feed.borrow_mut().extend([record(3, 1)]);
        r.run(3);
        let mut answer = slcb(&mut r, &[0x44, 0x45]);
        answer[1] = 0;
        let sink = r.doorbell(answer);
        assert!(sink.declines().next().is_none());
        assert_eq!(r.iop().given_pages, vec![0x44, 0x45]);
        let (posted, _) = r.run(3);
        assert_eq!(posted.iter().filter(|p| p[0x0f] == 0x81).map(|p| token_of(p) >> 12).collect::<Vec<_>>(), vec![0x44]);
        // an answer naming another requester gives the unit nothing
        let mut r = bare(8);
        r.feed.borrow_mut().extend([record(3, 1)]);
        r.run(3);
        let mut answer = slcb(&mut r, &[0x44, 0x45]);
        answer[1] = 2;
        r.doorbell(answer);
        assert!(r.iop().given_pages.is_empty());
    }

    #[test]
    fn a_system_that_gives_no_storage_leaves_the_unit_scanning_its_window() {
        // Refused outright: the unit takes pages of its window at once.
        let mut r = bare(4);
        r.feed.borrow_mut().push_back(record(3, 1));
        r.run(2);
        r.doorbell([0, STORAGE_REQUESTER, 1, 0x07, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(r.iop().storage, Storage::Scanning);
        let (posted, _) = r.run(2);
        assert_eq!(posted.len(), 1);
        assert_eq!(r.iop().owned_pages.len(), 1);

        // Never answered: the unit waits STORAGE_ANSWER_WAIT, then scans.
        let mut r = bare(4);
        r.feed.borrow_mut().push_back(record(3, 1));
        let (posted, _) = r.run(3);
        assert_eq!(posted.len(), 1, "the request");
        assert_eq!(r.run(10).0.len(), 0, "waiting for the answer");
        r.step += STORAGE_ANSWER_WAIT;
        let (posted, sink) = r.run(2);
        assert_eq!(posted.len(), 1);
        assert_eq!(r.iop().storage, Storage::Scanning);
        assert!(sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("has no answer"))));
    }

    #[test]
    fn an_unanswered_storage_request_after_some_pages_were_given_ends_at_the_wait() {
        // Ten pages given, a record that needs seventeen, and the request for more is never
        // answered: at the wait's end no more are coming, and the record halts, naming why.
        let mut r = given(24, 10, true);
        r.feed.borrow_mut().push_back(piu(3, 65_536));
        let (posted, _) = r.run(3);
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0][0x0f], wire::STORAGE_REQUEST);
        let (_, sink) = r.run(10);
        assert!(sink.halted().is_none(), "waiting for the answer");
        r.step += STORAGE_ANSWER_WAIT;
        let (posted, sink) = r.run(3);
        assert!(posted.is_empty());
        let h = sink.halted().expect("halts once the wait is over");
        assert!(h.what.contains("needs 17 pages") && h.what.contains("gave the unit 10"), "{}", h.what);
        assert!(sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("has no answer") && t.contains("keeps the 10 page(s)"))));
        assert_eq!(r.iop().storage, Storage::Asking { asked: None, more: false }, "nothing is asked any more");
        let until = r.iop().pages_wait.expect("a wait, not a wake every step");
        assert!(until > r.step + 1, "{until} at step {}", r.step);
        assert_eq!(r.bus.next_deadline(), Some(until));

        // Two pages given, both out, a third record: at the wait's end the unit keeps its two,
        // waits for a response like any unit given all it gets, and the record goes into one.
        let mut r = given(24, 2, true);
        r.feed.borrow_mut().extend([record(3, 1), record(3, 2), record(3, 3)]);
        let (posted, _) = r.run(4);
        assert_eq!(posted.iter().filter(|p| p[0x0f] == wire::STORAGE_REQUEST).count(), 1);
        r.step += STORAGE_ANSWER_WAIT;
        let (posted, sink) = r.run(3);
        assert!(posted.is_empty() && sink.halted().is_none());
        assert_eq!(r.iop().storage, Storage::Asking { asked: None, more: false });
        let until = r.iop().pages_wait.expect("waiting for a page");
        assert!(until > r.step + 1);
        assert_eq!(r.bus.next_deadline(), Some(until), "no wake every step");
        r.doorbell(RESPONSE);
        let (posted, _) = r.run(3);
        assert_eq!(posted.len(), 1);
        assert_eq!(r.buffer_of(&posted[0]), 3);
        assert!(r.iop().owned_pages.is_empty(), "only pages the system gave");
    }

    #[test]
    fn a_refused_storage_request_is_no_longer_waited_for() {
        // None given: the refusal sends the unit to its window at once.
        let mut r = bare(4);
        r.feed.borrow_mut().push_back(record(3, 1));
        let (posted, _) = r.run(3);
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0][0x0f], wire::STORAGE_REQUEST);
        let sink = r.doorbell(refusal(0, 1));
        assert!(sink.declines().next().is_none(), "the storage request's refusal is not a decline");
        assert!(sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("refused the storage request"))));
        assert_eq!(r.iop().storage, Storage::Scanning);
        assert!(r.iop().pages_wait.is_none());
        let (posted, _) = r.run(2);
        assert_eq!(posted.len(), 1, "the record goes at once, into a page of the window");
        assert_eq!(r.iop().owned_pages.len(), 1);

        // Some given: the unit keeps them, and a record they cannot hold halts at once.
        let mut r = given(24, 10, true);
        r.feed.borrow_mut().push_back(piu(3, 65_536));
        r.run(3);
        r.doorbell(refusal(0, 1));
        assert_eq!(r.iop().storage, Storage::Asking { asked: None, more: false });
        let (_, sink) = r.run(2);
        let h = sink.halted().expect("halts");
        assert!(h.what.contains("needs 17 pages"), "{}", h.what);

        // With no storage request out, a refusal naming nothing is still declined.
        let mut r = given(24, 10, false);
        assert_eq!(r.doorbell(refusal(0, 1)).declines().count(), 1);
    }

    #[test]
    fn a_scanned_page_the_guest_has_written_since_is_given_up_not_reused() {
        let mut r = bare(4);
        r.bus.units[0].storage = Storage::Scanning;
        r.feed.borrow_mut().push_back(record(3, 1));
        let (posted, _) = r.run(2);
        let first = token_of(&posted[0]) >> 12;
        r.doorbell(RESPONSE);
        // Untouched, the page is the unit's still and is taken again.
        r.feed.borrow_mut().push_back(record(3, 2));
        let (posted, _) = r.run(2);
        assert_eq!(token_of(&posted[0]) >> 12, first);
        r.doorbell(RESPONSE);
        // The guest writes into it: it is the guest's now.
        let real = (FRAME0 + u64::from(first - 0x40)) << 12;
        r.mem.place(real + 4, &[0xee]);
        r.feed.borrow_mut().push_back(record(3, 3));
        let (posted, sink) = r.run(2);
        assert_ne!(token_of(&posted[0]) >> 12, first, "a page the guest wrote is not written over");
        assert_eq!(r.iop().counters.pages_given_up, 1);
        assert!(!r.iop().owned_pages.contains(&first));
        assert!(sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("is the guest's now"))));
    }

    #[test]
    fn the_first_doorbell_of_an_unknown_form_is_traced_whole() {
        let mut r = rig(1);
        let wire = [0, 0, 0, 0x55, 1, 2, 3, 4, 5, 6, 7, 8];
        let traced = |s: &Outbox| s.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("000000550102030405060708")));
        assert!(traced(&r.doorbell(wire)));
        assert!(!traced(&r.doorbell(wire)), "only the first");
        assert_eq!(r.iop().counters.declined, 2);
    }

    // ------------------------------------------------------------ multi-page records

    /// The in-line request a received PIU's record carries: a 0x1c-byte block, `+4` the RU's
    /// length.
    fn piu_block(ru_len: usize) -> Vec<u8> {
        let mut b = vec![0u8; 0x1c];
        b[0..4].copy_from_slice(&[0x00, 0x1c, 0x4d, 0x12]);
        b[4..8].copy_from_slice(&(ru_len as u32).to_be_bytes());
        b
    }

    /// The RU of `len` bytes: no two pages of it alike.
    fn ru(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u8) ^ ((i >> 12) as u8).wrapping_mul(0x35)).collect()
    }

    /// A PIU's record on `conn`, as a controller composes it: the header, the request in line,
    /// and the RU in line when the whole fits its page, else as spill.
    fn piu(conn: u32, ru_len: usize) -> InboundRecord {
        piu_composed(conn, ru_len, false)
    }

    /// The same with the RU in line whatever its length, as the twinax controller composes
    /// a Save Screen image: the bus sends what runs past the page out of line.
    fn piu_in_line(conn: u32, ru_len: usize) -> InboundRecord {
        piu_composed(conn, ru_len, true)
    }

    fn piu_composed(conn: u32, ru_len: usize, always_in_line: bool) -> InboundRecord {
        let block = piu_block(ru_len);
        let mut buffer = vec![0u8; 0x18];
        buffer[0..2].copy_from_slice(&0x1000u16.to_be_bytes());
        buffer.extend_from_slice(&[0x30, 0x00, 0x00, 0x1c]);
        buffer.extend_from_slice(&block);
        let data = ru(ru_len);
        let in_line = buffer.len() + ((ru_len + 4 + 7) & !7);
        let spill = if always_in_line || in_line <= PAGE_LEN {
            buffer.extend_from_slice(&[0x70, 0x00]);
            buffer.extend_from_slice(&(ru_len as u16).to_be_bytes());
            buffer.extend_from_slice(&data);
            buffer.resize(in_line, 0);
            Vec::new()
        } else {
            data
        };
        let mut msgdata = vec![0u8; 12];
        msgdata[1..3].copy_from_slice(&(buffer.len() as u16).to_be_bytes());
        InboundRecord { class: 0xc0, mtype: 0x81, msgdata, buffer, spill, conn, why: format!("RU {ru_len}"), from_unit: None, answer: None }
    }

    /// A unit given `pages` pages of `window` mapped ones, asking for more or not.
    fn given(window: u64, pages: u32, more: bool) -> Rig {
        let mut r = bare(window);
        let iop = &mut r.bus.units[0];
        iop.given_pages = (0..pages).map(|i| 0x40 + i).collect();
        iop.storage = Storage::Asking { asked: None, more };
        r
    }

    fn real_of(token: u32) -> u64 {
        (FRAME0 + u64::from((token >> 12) - 0x40)) << 12
    }

    /// Reads the posted record `rec` back as the guest reads it: its first page,
    /// then every out-of-line data descriptor's bytes.  Checks every descriptor stays in its
    /// page and every page is one the system gave, none twice; returns the data and the pages.
    fn read_back(r: &mut Rig, rec: &[u8]) -> (Vec<u8>, Vec<u32>) {
        let t0 = token_of(rec);
        let mlen = u16::from_be_bytes([rec[0x0d], rec[0x0e]]) as usize;
        let page0 = r.mem.snapshot(real_of(t0), mlen);
        let mut pages = vec![t0 >> 12];
        let mut data = Vec::new();
        let mut at = 0x18;
        while at < mlen {
            let (b, len) = (page0[at], u16::from_be_bytes([page0[at + 2], page0[at + 3]]) as usize);
            match b {
                0x30 => at += (len + 4 + 7) & !7,
                0x70 => {
                    data.extend_from_slice(&page0[at + 4..at + 4 + len]);
                    at += (len + 4 + 7) & !7;
                }
                0x68 => {
                    let token = u32::from_be_bytes(page0[at + 4..at + 8].try_into().unwrap());
                    assert!((token & 0xfff) as usize + len <= PAGE_LEN, "descriptor at {at:#x} crosses its page");
                    assert!(r.iop().given_pages.contains(&(token >> 12)), "page {:#x} was not given", token >> 12);
                    assert!(!pages.contains(&(token >> 12)), "page {:#x} twice", token >> 12);
                    pages.push(token >> 12);
                    data.extend(r.mem.snapshot(real_of(token), len));
                    at += 8;
                }
                other => panic!("descriptor {other:#04x} at {at:#x}"),
            }
        }
        assert_eq!(at, mlen, "the walk ends at the message's length");
        assert_eq!(&page0[0x1c..0x1c + 0x1c][4..8], &piu_block(data.len())[4..8], "+4 the RU's length");
        (data, pages)
    }

    #[test]
    fn a_record_too_long_for_its_page_goes_out_of_line_one_descriptor_per_page() {
        for (len, pages) in [(4028, 1), (4029, 2), (4036, 2), (4037, 2), (4095, 2), (4097, 3), (16_384, 5), (65_536, 17)] {
            let mut r = given(24, 24, false);
            r.feed.borrow_mut().push_back(piu(3, len));
            let (posted, sink) = r.run(3);
            assert!(sink.halted().is_none(), "{len}: {:?}", sink.halted());
            assert_eq!(posted.len(), 1, "{len}");
            let rec = &posted[0];
            let mlen = u16::from_be_bytes([rec[0x0d], rec[0x0e]]) as usize;
            if pages == 1 {
                assert_eq!(mlen, 0xff8, "{len}: in line, short of the page's end");
            } else {
                assert_eq!(mlen, 0x18 + 0x20 + 8 * (pages - 1), "{len}: header, request, one descriptor per page");
            }
            let (data, used) = read_back(&mut r, rec);
            assert_eq!(data, ru(len), "{len}: every page holds its slice");
            assert_eq!(used.len(), pages, "{len}");
            assert_eq!(r.iop().inbound_pages, used, "{len}: every page is out with the guest");
            assert_eq!(r.iop().posted[0].pages, used);
            if pages > 1 {
                // Page-aligned: the first descriptor is a whole page, the last the rest.
                let p0 = r.mem.snapshot(real_of(token_of(rec)), mlen);
                let last = len - (pages - 2) * PAGE_LEN;
                assert_eq!(&p0[0x38..0x3c], &[0x68, 0, (len.min(PAGE_LEN) >> 8) as u8, len.min(PAGE_LEN) as u8]);
                let d = 0x38 + 8 * (pages - 2);
                assert_eq!(u16::from_be_bytes([p0[d + 2], p0[d + 3]]) as usize, last);
            }
        }
        // 4037: one 0x6800 of all of it.
        let mut r = given(4, 4, false);
        r.feed.borrow_mut().push_back(piu(3, 4037));
        let (posted, _) = r.run(2);
        let p0 = r.mem.snapshot(real_of(token_of(&posted[0])), 0x40);
        assert_eq!(&p0[0x38..0x3c], &[0x68, 0x00, 0x0f, 0xc5]);
        assert_eq!(r.iop().counters.multi_page_records(), 1);
        // A record that fits its page is not counted.
        r.doorbell(RESPONSE);
        r.feed.borrow_mut().push_back(piu(3, 4028));
        assert_eq!(r.run(2).0.len(), 1);
        assert_eq!(r.iop().counters.multi_page_records(), 1);
        r.doorbell(RESPONSE);
        r.feed.borrow_mut().push_back(piu(3, 9000));
        assert_eq!(r.run(2).0.len(), 1);
        assert_eq!(r.iop().counters.multi_page_records(), 2);
    }

    #[test]
    fn a_record_composed_to_fill_its_page_goes_up_with_its_data_out_of_line() {
        // RUs of 0xfbd..0xfc4 bytes compose, in line, to a buffer of exactly the page: the
        // system halts on a message that fills its page, so the RU goes out of line.
        for len in 4000..=PAGE_LEN {
            let rec = piu(3, len);
            let whole = rec.spill.is_empty() && rec.buffer.len() == PAGE_LEN;
            assert_eq!(whole, (0xfbd..=0xfc4).contains(&len), "{len}: composed to {:#x}", rec.buffer.len());
            let mut r = given(4, 4, false);
            r.feed.borrow_mut().push_back(rec);
            let (posted, sink) = r.run(2);
            assert!(sink.halted().is_none(), "{len}: {:?}", sink.halted());
            assert_eq!(posted.len(), 1, "{len}");
            let mlen = u16::from_be_bytes([posted[0][0x0d], posted[0][0x0e]]) as usize;
            assert!(mlen <= IN_LINE_MAX.value(), "{len}: a message of {mlen:#x} bytes");
            let (data, used) = read_back(&mut r, &posted[0]);
            assert_eq!(data, ru(len), "{len}: the RU, whole");
            assert_eq!((mlen, used.len()), if len <= 4028 { (0x38 + ((len + 4 + 7) & !7), 1) } else { (0x40, 2) }, "{len}");
        }
    }

    #[test]
    fn a_record_composed_in_line_past_its_page_goes_up_with_its_data_out_of_line() {
        // A controller that composes its RU in line whatever its length -- the twinax
        // controller's Save Screen image, up to 6,142 bytes: the bus sends the RU out of line,
        // one page per 4 KB of it, rather than halt or write past the page.
        for (len, pages) in [(4037, 2), (PAGE_LEN, 2), (6142, 3), (9000, 4)] {
            let mut r = given(8, 8, false);
            r.feed.borrow_mut().push_back(piu_in_line(3, len));
            let (posted, sink) = r.run(2);
            assert!(sink.halted().is_none(), "{len}: {:?}", sink.halted());
            assert_eq!(posted.len(), 1, "{len}");
            let mlen = u16::from_be_bytes([posted[0][0x0d], posted[0][0x0e]]) as usize;
            assert_eq!(mlen, 0x38 + 8 * (pages - 1), "{len}: the header, the request, one descriptor per page out");
            let (data, used) = read_back(&mut r, &posted[0]);
            assert_eq!(data, ru(len), "{len}: the RU, whole");
            assert_eq!(used.len(), pages, "{len}");
        }
    }

    #[test]
    fn a_record_that_fills_its_page_with_no_data_to_move_halts_unwritten() {
        // A header and one in-line request of the rest of the page: nothing can go out of
        // line, and the system takes no message of the whole page.
        let mut buffer = vec![0u8; 0x18];
        buffer[0..2].copy_from_slice(&0x1000u16.to_be_bytes());
        let len = PAGE_LEN - 0x18 - 4;
        buffer.extend_from_slice(&[0x30, 0x00]);
        buffer.extend_from_slice(&(len as u16).to_be_bytes());
        buffer.resize(PAGE_LEN, 0x11);
        let mut msgdata = vec![0u8; 12];
        msgdata[1..3].copy_from_slice(&(PAGE_LEN as u16).to_be_bytes());
        let mut r = given(4, 4, false);
        r.feed.borrow_mut().push_back(InboundRecord { class: 0xc0, mtype: 0x81, msgdata, buffer, spill: Vec::new(), conn: 3, why: "request".into(), from_unit: None, answer: None });
        let (posted, sink) = r.run(2);
        let h = sink.halted().expect("halted");
        assert!(h.what.contains("4096 bytes in line") && h.what.contains("fills") && h.what.contains("at most 4088"), "{}", h.what);
        assert!(posted.is_empty());
        assert!(r.iop().inbound.is_empty() && r.iop().inbound_pages.is_empty(), "never queued, no page taken");
    }

    #[test]
    fn a_long_record_waits_until_all_its_pages_are_free_and_writes_nothing_meanwhile() {
        // Twenty pages given, ten out with the guest: a 64 KB record needs seventeen.
        let mut r = given(24, 20, false);
        for k in 0..10 {
            r.feed.borrow_mut().push_back(record(4, k));
        }
        assert_eq!(r.run(12).0.len(), 10);
        let free: Vec<u32> = r.iop().given_pages.iter().copied().filter(|p| !r.iop().inbound_pages.contains(p)).collect();
        assert_eq!(free.len(), 10);
        r.feed.borrow_mut().push_back(piu(3, 65_536));
        let (posted, sink) = r.run(5);
        assert!(posted.is_empty() && sink.halted().is_none());
        assert!(r.iop().pages_wait.is_some(), "it waits");
        assert_eq!(r.iop().inbound.len(), 1, "still queued");
        assert_eq!(r.iop().inbound_pages.len(), 10, "no page taken for it");
        for p in &free {
            assert!(r.mem.snapshot(real_of(p << 12), PAGE_LEN).iter().all(|b| *b == 0), "page {p:#x} written");
        }
        // Responses free pages; at seventeen free it goes, whole.
        for k in 0..7 {
            r.doorbell(RESPONSE);
            let (posted, _) = r.run(2);
            assert_eq!(posted.len(), usize::from(k == 6), "after {} responses", k + 1);
            if k == 6 {
                let (data, used) = read_back(&mut r, &posted[0]);
                assert_eq!((data.len(), used.len()), (65_536, 17));
            }
        }
    }

    #[test]
    fn too_few_pages_given_asks_the_system_for_storage_first() {
        let mut r = given(24, 10, true);
        r.feed.borrow_mut().push_back(piu(3, 65_536));
        let (posted, _) = r.run(3);
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0][0x0f], wire::STORAGE_REQUEST, "it asks for storage");
        assert!(r.iop().inbound_pages.is_empty());
        for p in 0x40..0x4a {
            assert!(r.mem.snapshot(real_of(p << 12), 0x80).iter().all(|b| *b == 0), "page {p:#x} written");
        }
        // The system gives ten more: it goes.
        let answer = slcb(&mut r, &(0x4a..0x54).collect::<Vec<u32>>());
        r.doorbell(answer);
        let (posted, _) = r.run(3);
        assert_eq!(posted.len(), 1);
        assert_eq!(read_back(&mut r, &posted[0]).1.len(), 17);
    }

    #[test]
    fn a_long_record_the_system_can_never_hold_halts_naming_it() {
        // More pages than the unit ever asks for.
        let mut r = given(4, 4, false);
        let mut big = piu(3, 65_536);
        big.spill = vec![1; STORAGE_PAGES_MAX * PAGE_LEN];
        r.feed.borrow_mut().push_back(big);
        let (posted, sink) = r.run(2);
        let h = sink.halted().expect("halts");
        assert!(h.what.contains("feeder") && h.what.contains("61 pages") && h.what.contains("RU 65536"), "{}", h.what);
        assert!(posted.is_empty() && r.iop().inbound.is_empty());
        // More pages than the system gave, when it gives no more.
        let mut r = given(24, 12, false);
        r.feed.borrow_mut().push_back(piu(3, 65_536));
        let (posted, sink) = r.run(2);
        let h = sink.halted().expect("halts");
        assert!(h.what.contains("needs 17 pages") && h.what.contains("gave the unit 12"), "{}", h.what);
        assert!(posted.is_empty());
    }

    #[test]
    fn a_response_releases_every_page_of_a_long_record() {
        let mut r = given(24, 20, false);
        r.feed.borrow_mut().push_back(piu(3, 65_536));
        let (posted, _) = r.run(2);
        assert_eq!(r.iop().inbound_pages.len(), 17);
        let id = r.id_of(&posted[0]).to_be_bytes();
        r.doorbell([0, 0, 0, 0x02, id[0], id[1], id[2], id[3], 0, 0, 0, 0]);
        assert!(r.iop().inbound_pages.is_empty() && r.iop().posted.is_empty());
        assert!(r.iop().pages_wait.is_none());
    }

    #[test]
    fn a_refused_long_record_releases_every_page_and_goes_again_into_fresh_ones() {
        let mut r = given(24, 20, false);
        r.feed.borrow_mut().push_back(piu(3, 65_536));
        let (posted, _) = r.run(2);
        let (first, ia) = (read_back(&mut r, &posted[0]).1, r.id_of(&posted[0]));
        r.doorbell(refusal(ia, 7));
        assert!(r.iop().inbound_pages.is_empty(), "all seventeen free");
        assert_eq!(r.iop().refused.len(), 1);
        // Meanwhile a short record on another connection takes a page.
        r.feed.borrow_mut().push_back(record(9, 0xe));
        assert_eq!(r.run(2).0.len(), 1);
        r.doorbell([0, 0, 0, 0x0f, 0, 0, 0, 7, 0, 0, 0, 0]);
        let (posted, _) = r.run(4);
        assert_eq!(posted.len(), 2, "the RestartQ, then the record");
        let (data, again) = read_back(&mut r, &posted[1]);
        assert_eq!(data, ru(65_536));
        assert_eq!(again.len(), 17);
        assert_ne!(again, first, "pages taken afresh");
        assert_ne!(r.id_of(&posted[1]), ia, "a new id");
        assert_eq!(r.iop().inbound_pages.len(), 18);
        let mut unique = r.iop().inbound_pages.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), 18, "no page out twice");
    }

    #[test]
    fn a_connection_close_releases_a_long_record_once() {
        let mut r = given(24, 20, false);
        r.feed.borrow_mut().extend([piu(3, 65_536), record(4, 0xa)]);
        let (posted, _) = r.run(4);
        assert_eq!(posted.len(), 2);
        let big = r.id_of(&posted[0]).to_be_bytes();
        assert_eq!(r.iop().inbound_pages.len(), 18);
        let mut sink = Outbox::new();
        r.bus.units[0].release_closed(3, r.step, &mut sink);
        assert_eq!(r.iop().inbound_pages.len(), 1, "the seventeen are free; connection 4's is not");
        assert_eq!(r.iop().posted.len(), 1);
        // A late response naming the dropped record frees nothing, and is not taken as the
        // other record's.
        let sink = r.doorbell([0, 0, 0, 0x02, big[0], big[1], big[2], big[3], 0, 0, 0, 0]);
        assert!(sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("already released"))));
        assert_eq!((r.iop().posted.len(), r.iop().inbound_pages.len()), (1, 1));
        // Nor a refusal naming it.
        r.feed.borrow_mut().push_back(piu(3, 65_536));
        let (posted, _) = r.run(2);
        let again = r.id_of(&posted[0]).to_be_bytes();
        r.bus.units[0].release_closed(3, r.step, &mut Outbox::new());
        let sink = r.doorbell(refusal(u32::from_be_bytes(again), 7));
        assert!(sink.declines().next().is_none());
        assert_eq!((r.iop().posted.len(), r.iop().inbound_pages.len(), r.iop().refused.len()), (1, 1, 0));
        // A record queued for the closed connection, not yet posted, is dropped with no page.
        r.feed.borrow_mut().push_back(piu(3, 65_536));
        r.bus.units[0].given_pages.truncate(1);
        r.bus.units[0].storage = Storage::Asking { asked: Some(r.step), more: false };
        r.run(2);
        assert_eq!(r.iop().inbound.len(), 1);
        r.bus.units[0].release_closed(3, r.step, &mut Outbox::new());
        assert!(r.iop().inbound.is_empty());
        assert_eq!(r.iop().inbound_pages.len(), 1);
    }

    /// The system's error completion of a record: +4 its id, +8 the status.
    fn error_answer(id: u32) -> [u8; 12] {
        let t = id.to_be_bytes();
        [0, 0, 0, 0xc2, t[0], t[1], t[2], t[3], 0x00, 0x1a, 0, 0]
    }

    #[test]
    fn an_error_completion_releases_the_record_and_its_pages_and_the_close_after_is_clean() {
        let mut r = given(24, 20, false);
        r.feed.borrow_mut().extend([piu(3, 65_536), record(4, 0xa)]);
        let (posted, _) = r.run(4);
        assert_eq!(posted.len(), 2);
        let big = r.id_of(&posted[0]);
        assert_eq!(r.iop().inbound_pages.len(), 18);
        let sink = r.doorbell(error_answer(big));
        assert!(sink.declines().next().is_none(), "taken, not declined");
        assert!(
            sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("in error (form 0xc2, status 0x001a0000,"))),
            "the trace names the status the system ended it with (+8): {:?}",
            sink.events
        );
        assert_eq!(r.iop().counters.declined, 0);
        assert_eq!(r.iop().counters.error_answers, 1);
        assert_eq!(r.iop().inbound_pages.len(), 1, "the seventeen are free at once; connection 4's is not");
        assert_eq!(r.iop().posted.len(), 1);
        let other = r.id_of(&posted[1]);
        assert_eq!(r.iop().posted[0].id, other, "the other record is still out");
        assert!(r.iop().pages_wait.is_none());
        // Its controller is told: the error, no extended status, no reply.
        let told = r.told.borrow().clone();
        assert_eq!(told.len(), 1);
        assert_eq!((told[0].0[3], told[0].1, told[0].2), (0xc2, None, 0));
        // The close that follows finds nothing of it left: no page freed twice, no decline.
        let mut sink = Outbox::new();
        r.bus.units[0].release_closed(3, r.step, &mut sink);
        assert!(sink.declines().next().is_none());
        assert!(!sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("released: it closed"))));
        assert_eq!((r.iop().posted.len(), r.iop().inbound_pages.len()), (1, 1));
        // A late answer naming it frees nothing, and is not taken as the other record's.
        let b = big.to_be_bytes();
        let sink = r.doorbell([0, 0, 0, 0x02, b[0], b[1], b[2], b[3], 0, 0, 0, 0]);
        assert!(sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("already released"))));
        assert_eq!((r.iop().posted.len(), r.iop().inbound_pages.len()), (1, 1));
        assert_eq!(r.told.borrow().len(), 1, "nobody told twice");
    }

    #[test]
    fn an_error_completion_after_the_close_releases_nothing() {
        let mut r = given(24, 20, false);
        r.feed.borrow_mut().extend([piu(3, 65_536), record(4, 0xa)]);
        let (posted, _) = r.run(4);
        let big = r.id_of(&posted[0]);
        r.bus.units[0].release_closed(3, r.step, &mut Outbox::new());
        assert_eq!((r.iop().posted.len(), r.iop().inbound_pages.len()), (1, 1));
        let sink = r.doorbell(error_answer(big));
        assert!(sink.declines().next().is_none());
        assert_eq!((r.iop().posted.len(), r.iop().inbound_pages.len()), (1, 1));
        assert_eq!(r.iop().counters.error_answers, 0);
        assert!(r.told.borrow().is_empty());
    }

    #[test]
    fn an_error_completion_naming_no_record_is_declined_and_frees_nothing() {
        let mut r = given(24, 20, false);
        r.feed.borrow_mut().push_back(record(4, 0xa));
        let (posted, _) = r.run(2);
        let id = r.id_of(&posted[0]);
        for stray in [id ^ 0x55, 0] {
            let sink = r.doorbell(error_answer(stray));
            assert!(sink.declines().next().is_some(), "{stray:#x}");
            assert_eq!((r.iop().posted.len(), r.iop().inbound_pages.len()), (1, 1), "not taken as the oldest's");
        }
        assert!(r.told.borrow().is_empty());
    }

    #[test]
    fn a_form_0x42_answer_releases_the_record_like_a_response_with_no_extended_status() {
        let mut r = given(24, 20, false);
        r.feed.borrow_mut().extend([piu(3, 65_536), record(4, 0xa)]);
        let (posted, _) = r.run(4);
        let big = r.id_of(&posted[0]).to_be_bytes();
        // +2 0x80 is not acted on for a 0x42: the unit fetches no extended status.
        let sink = r.doorbell([0, 0, 0x80, 0x42, big[0], big[1], big[2], big[3], 0, 0, 0, 0]);
        assert!(sink.declines().next().is_none());
        assert_eq!(r.iop().counters.taken, 1);
        assert_eq!((r.iop().posted.len(), r.iop().inbound_pages.len()), (1, 1));
        let told = r.told.borrow().clone();
        assert_eq!(told.len(), 1);
        assert_eq!((told[0].0[3], told[0].1), (0x42, None));
        // The close after is clean.
        let mut sink = Outbox::new();
        r.bus.units[0].release_closed(3, r.step, &mut sink);
        assert!(sink.declines().next().is_none());
        assert_eq!((r.iop().posted.len(), r.iop().inbound_pages.len()), (1, 1));
    }

    #[test]
    fn starting_over_forgets_every_page_of_a_long_record() {
        let mut r = given(24, 20, false);
        r.feed.borrow_mut().push_back(piu(3, 16_384));
        r.run(2);
        assert_eq!(r.iop().inbound_pages.len(), 5);
        r.bus.units[0].start_over(r.step);
        assert!(r.iop().inbound_pages.is_empty() && r.iop().posted.is_empty() && r.iop().given_pages.is_empty());
    }

    #[test]
    fn a_long_record_taken_by_scanning_takes_distinct_unused_pages() {
        let mut r = bare(24);
        r.bus.units[0].storage = Storage::Scanning;
        r.feed.borrow_mut().push_back(piu(3, 16_384));
        let (posted, _) = r.run(2);
        assert_eq!(posted.len(), 1);
        r.bus.units[0].given_pages = (0x40..0x40 + 24).collect(); // for read_back's check only
        let (data, pages) = read_back(&mut r, &posted[0]);
        assert_eq!((data, pages.len()), (ru(16_384), 5));
        assert_eq!(r.iop().owned_pages.len(), 5);
    }

    #[test]
    fn the_exceptions_count_every_refusal_restart_and_error_completion_exactly() {
        let mut r = rig(8);
        assert_eq!(r.iop().counters.exceptions(), (0, 0, 0, 0));
        // Queue full: refused, then a RestartQ answers the queue-available.
        r.feed.borrow_mut().push_back(record(3, 0xa));
        let (posted, _) = r.run(2);
        let ia = r.id_of(&posted[0]);
        r.doorbell(refusal(ia, 7));
        r.doorbell([0, 0, 0, 0x0f, 0, 0, 0, 7, 0, 0, 0, 0]);
        let (posted, _) = r.run(4);
        assert_eq!(posted.len(), 2, "the RestartQ, then A again");
        // A fault in the record: refused and dropped.
        r.feed.borrow_mut().push_back(record(4, 0xb));
        let (posted, _) = r.run(2);
        let t = r.id_of(&posted[0]).to_be_bytes();
        r.doorbell([0, 0, 0, 0x82, t[0], t[1], t[2], t[3], 0x11, 0x22, 0, 0]);
        // An error completion.
        r.feed.borrow_mut().push_back(record(5, 0xc));
        let (posted, _) = r.run(2);
        let ic = r.id_of(&posted[0]);
        let sink = r.doorbell(error_answer(ic));
        assert!(sink.declines().next().is_none());
        let c = &r.iop().counters;
        assert_eq!(c.exceptions(), (1, 1, 1, 1));
        assert_eq!(c.exceptions(), (c.refused, c.refused_dropped, c.restarts, c.error_answers));
    }
}

// -- the state file (`solstice_formats::state`)

use solstice_formats::state::{Reader, State, StateError, Writer};

impl State for Storage {
    fn put(&self, w: &mut Writer) {
        match *self {
            Storage::Asking { asked, more } => {
                w.u8(0);
                w.put(&asked);
                w.bool(more);
            }
            Storage::Scanning => w.u8(1),
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(match r.u8()? {
            0 => Storage::Asking { asked: r.get()?, more: r.bool()? },
            1 => Storage::Scanning,
            _ => return Err(r.error("not a storage state")),
        })
    }
}

solstice_formats::state_struct!(RequestKey { rrcb, command, id });
solstice_formats::state_struct!(Completed { at, order, next });
solstice_formats::state_enum!(Kind { Open, Close, Command });
solstice_formats::state_struct!(Owed { key, kind, conn, status, due, armed_at, assign_conn, station_id, blob, tries });

/// A held command's DATA-IN buffers at bus state `version`: from 6 each buffer's pieces; before
/// it one (address, length) per buffer, which is what a buffer of one piece is.
fn put_segs(w: &mut Writer, segs: &[Pieces], version: u16) {
    if version >= 6 {
        w.put(&segs.to_vec());
    } else {
        // A buffer of more than one piece has no form here: its first piece and the whole
        // length, as the versions before 6 moved it.
        let flat: Vec<(Real, usize)> =
            segs.iter().filter_map(|p| p.first().map(|&(at, _)| (at, p.iter().map(|x| x.1).sum()))).collect();
        w.put(&flat);
    }
}

fn get_segs(r: &mut Reader, version: u16) -> Result<Vec<Pieces>, StateError> {
    Ok(if version >= 6 { r.get()? } else { r.get::<Vec<(Real, usize)>>()?.into_iter().map(|s| vec![s]).collect() })
}

fn put_parked(w: &mut Writer, parked: &[Parked], version: u16) {
    w.count(parked.len());
    for p in parked {
        w.put(&p.ioa);
        w.put(&p.ticket);
        w.put(&p.owed);
        put_segs(w, &p.segs, version);
    }
}

fn get_parked(r: &mut Reader, version: u16) -> Result<Vec<Parked>, StateError> {
    let n = r.count()?;
    let mut out = Vec::new();
    for _ in 0..n {
        out.push(Parked { ioa: r.get()?, ticket: r.get()?, owed: r.get()?, segs: get_segs(r, version)? });
    }
    Ok(out)
}

fn put_parking(w: &mut Writer, parking: &Option<Parking>, version: u16) {
    // An `Option`'s encoding: 0, or 1 and the value.
    match parking {
        None => w.u8(0),
        Some((ioa, ticket, segs)) => {
            w.u8(1);
            w.put(ioa);
            w.put(ticket);
            put_segs(w, segs, version);
        }
    }
}

fn get_parking(r: &mut Reader, version: u16) -> Result<Option<Parking>, StateError> {
    match r.u8()? {
        0 => Ok(None),
        1 => Ok(Some((r.get()?, r.get()?, get_segs(r, version)?))),
        b => Err(r.error(&format!("an option reads {b}"))),
    }
}
solstice_formats::state_struct!(PostedRecord { owner, conn, base, len, pages, exchange, id, seq, record });
solstice_formats::state_struct!(Counters {
    doorbells, answered, posted, declined, suopc, inbound, taken, refused, refused_dropped, error_answers,
    multi_page, restarts, pages_given_up, max_answer_gap, dma_ops, dma_crossings, dma_crossed_pages, dma_discontiguous
});

impl Iop {
    /// The IOP's state: its own fields, then each controller's, by its place and name, as a
    /// length-prefixed payload -- a controller whose state does not read back exactly is
    /// refused by name.
    pub fn save_state(&self, w: &mut Writer, version: u16) -> Result<(), StateError> {
        w.u8(self.bus);
        w.put(&self.unit);
        w.put(&self.inbound_unit);
        w.put(&self.ccin);
        w.put(&self.conns);
        w.put(&self.iommu);
        w.put(&self.ring);
        w.u64(self.latency);
        w.u64(self.poll);
        w.u64(self.suopc_latency);
        // The dues alone: a direct-select completion in flight is not saved (the state file
        // predates it, and no run saves state mid-walk).
        w.put(&self.suopc_due.iter().map(|s| s.due).collect::<Vec<u64>>());
        w.put(&self.owed);
        w.put(&self.completed);
        if version >= 2 {
            w.put(&self.inbound);
        } else {
            let pairs: Vec<(InboundRecord, u8)> = self.inbound.iter().map(|(r, owner, _)| (r.clone(), *owner)).collect();
            w.put(&pairs);
        }
        if version >= 2 {
            w.put(&self.maint_acks);
        }
        w.put(&self.inbound_pages);
        put_parked(w, &self.parked, version);
        put_parking(w, &self.parking, version);
        w.put(&self.posted);
        w.put(&self.closed_ids);
        w.u32(self.last_exchange);
        w.put(&self.owned_pages);
        w.put(&self.owned_marks);
        w.put(&self.pages_wait);
        w.put(&self.restart_at);
        w.put(&self.refused);
        w.put(&self.full_groups);
        w.put(&self.conn_group);
        w.put(&self.forms_declined);
        w.put(&self.given_pages);
        w.u64(self.last_inbound_post);
        w.bool(self.stall_noted);
        w.put(&self.storage);
        w.u64(self.pending_word0);
        w.u64(self.last_activity);
        w.put(&self.counters);
        w.u32(self.control_opens);
        if version >= 3 {
            w.put(&self.ext_status);
        }
        if version >= 5 {
            w.count(self.cards.len());
            for k in &self.cards {
                w.u8(k.card);
                w.put(&k.unit);
                w.bool(k.enabled);
                w.put(&k.reported);
                w.bool(k.install.is_loaded());
            }
            w.put(&self.card_requests);
        }
        w.count(self.ioas.len());
        for ioa in &self.ioas {
            let mut sub = Writer::with_layout(version);
            ioa.save_state(&mut sub)?;
            w.str(&ioa.name());
            w.bytes(&sub.into_bytes());
        }
        Ok(())
    }

    /// The state [`Iop::save_state`] wrote at `version`, read over an IOP built with the same
    /// controllers in the same places.
    pub fn load_state(&mut self, r: &mut Reader, version: u16) -> Result<(), StateError> {
        self.bus = r.u8()?;
        self.unit = r.get()?;
        self.inbound_unit = r.get()?;
        self.ccin = r.get()?;
        self.conns = r.get()?;
        self.iommu = r.get()?;
        self.ring = r.get()?;
        self.latency = r.u64()?;
        self.poll = r.u64()?;
        self.suopc_latency = r.u64()?;
        self.suopc_due = r.get::<Vec<u64>>()?.into_iter().map(Suopc::taken).collect();
        self.owed = r.get()?;
        self.completed = r.get()?;
        self.inbound = if version >= 2 {
            r.get()?
        } else {
            let pairs: Vec<(InboundRecord, u8)> = r.get()?;
            pairs.into_iter().map(|(r, owner)| (r, owner, false)).collect()
        };
        self.maint_acks = if version >= 2 { r.get()? } else { VecDeque::new() };
        self.inbound_pages = r.get()?;
        self.parked = get_parked(r, version)?;
        self.parking = get_parking(r, version)?;
        self.posted = r.get()?;
        self.closed_ids = r.get()?;
        self.last_exchange = r.u32()?;
        self.owned_pages = r.get()?;
        self.owned_marks = r.get()?;
        self.pages_wait = r.get()?;
        self.restart_at = r.get()?;
        self.refused = r.get()?;
        self.full_groups = r.get()?;
        self.conn_group = r.get()?;
        self.forms_declined = r.get()?;
        self.given_pages = r.get()?;
        self.last_inbound_post = r.u64()?;
        self.stall_noted = r.bool()?;
        self.storage = r.get()?;
        self.pending_word0 = r.u64()?;
        self.last_activity = r.u64()?;
        self.counters = r.get()?;
        self.control_opens = r.u32()?;
        self.ext_status = if version >= 3 { r.get()? } else { BTreeMap::new() };
        if version >= 5 {
            let n = r.count()?;
            if n != self.cards.len() {
                return Err(r.error(&format!("{n} IOP card(s) of their own in the state, {} on this bus", self.cards.len())));
            }
            for k in self.cards.iter_mut() {
                let card = r.u8()?;
                if card != k.card {
                    return Err(r.error(&format!("an IOP of its own at card {card} in the state, at card {} on this bus", k.card)));
                }
                k.unit = r.get()?;
                k.enabled = r.bool()?;
                k.reported = r.get()?;
                k.install = if r.bool()? { InstallPhase::Initialized } else { InstallPhase::Walked };
            }
            self.card_requests = r.get()?;
        }
        let n = r.count()?;
        if n != self.ioas.len() {
            return Err(r.error(&format!("{n} controller(s) in the state, {} on this IOP", self.ioas.len())));
        }
        // A controller's name may describe its state ("... (station id 1, up, ...)"): the kind
        // before any parenthesis is what must match.
        let kind = |n: &str| n.split(" (").next().unwrap_or("").to_string();
        for (i, ioa) in self.ioas.iter_mut().enumerate() {
            let name = r.str()?;
            let payload = r.bytes()?;
            if kind(&name) != kind(&ioa.name()) {
                return Err(r.error(&format!("controller {i} is '{name}' in the state, '{}' here", ioa.name())));
            }
            let mut sub = Reader::with_layout(payload, &format!("controller {i} '{name}'"), version);
            ioa.load_state(&mut sub)?;
            sub.finish()?;
        }
        Ok(())
    }
}

impl SpdBus {
    /// The bus at state version `version` ([`STATE_VERSION`], or 1): its number, its
    /// scheduler, every IOP on it.
    pub fn save_state(&self, w: &mut Writer, version: u16) -> Result<(), StateError> {
        w.u8(self.number);
        w.put(&self.scheduler);
        w.count(self.units.len());
        for u in &self.units {
            u.save_state(w, version)?;
        }
        Ok(())
    }

    /// The state [`SpdBus::save_state`] wrote at `version`.
    pub fn load_state(&mut self, r: &mut Reader, version: u16) -> Result<(), StateError> {
        self.number = r.u8()?;
        self.scheduler = r.get()?;
        let n = r.count()?;
        if n != self.units.len() {
            return Err(r.error(&format!("{n} IOP(s) in the state, {} on this bus", self.units.len())));
        }
        for u in &mut self.units {
            u.load_state(r, version)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod completed_tests {
    use super::*;

    fn key(id: u32) -> RequestKey {
        RequestKey { rrcb: 0x1000 + u64::from(id & 0xff) * 0x100, command: 0x2001, id }
    }

    #[test]
    fn a_million_completions_stay_within_the_window() {
        let mut c = Completed::default();
        for n in 0..1_000_000u32 {
            c.insert(key(n), u64::from(n));
        }
        assert_eq!(c.len(), COMPLETED_WINDOW);
        assert_eq!(c.order.len(), COMPLETED_WINDOW);
        // A recent id is still recognised; an old one has aged out.
        assert_eq!(c.get(&key(999_999)), Some(&999_999));
        let oldest = 1_000_000 - COMPLETED_WINDOW as u32;
        assert_eq!(c.get(&key(oldest)), Some(&u64::from(oldest)));
        assert_eq!(c.get(&key(oldest - 1)), None);
        assert_eq!(c.get(&key(0)), None);
    }

    #[test]
    fn a_recycled_key_keeps_its_latest_completion() {
        let mut c = Completed::default();
        c.insert(key(7), 100);
        for n in 1..COMPLETED_WINDOW as u32 {
            c.insert(key(1_000 + n), 200 + u64::from(n));
        }
        // The same key, completed again: its first entry ages out of the
        // window as this one is recorded, and must not take the newer with it.
        c.insert(key(7), 50_000);
        c.insert(key(9_999), 60_000);
        assert_eq!(c.get(&key(7)), Some(&50_000));
        assert!(c.len() <= COMPLETED_WINDOW);
    }

    #[test]
    fn a_key_completed_twice_at_one_step_outlives_its_first_entry() {
        let mut c = Completed::default();
        c.insert(key(7), 100);
        c.insert(key(7), 100);
        // Push the first entry out; the second is now the oldest in the window.
        for n in 1..COMPLETED_WINDOW as u32 {
            c.insert(key(1_000 + n), 200 + u64::from(n));
        }
        assert_eq!(c.order.len(), COMPLETED_WINDOW);
        assert_eq!(c.get(&key(7)), Some(&100));
        // It goes once its last entry does.
        c.insert(key(9_999), 60_000);
        assert_eq!(c.get(&key(7)), None);
        assert_eq!(c.len(), COMPLETED_WINDOW);
    }

    #[test]
    fn clear_forgets_every_completion() {
        let mut c = Completed::default();
        for n in 0..10u32 {
            c.insert(key(n), u64::from(n));
        }
        c.clear();
        assert!(c.is_empty() && c.order.is_empty());
        assert_eq!(c.get(&key(9)), None);
    }
}
