//! **solstice-sp** — the service processor, as the object the guest already has
//! an interface for.
//!
//! On a real AS/400 the service processor is a second processor on the planar
//! with its own battery-backed clock, the front panel, the SPCN power network
//! and the machine's asset record.  The operating system reaches it over the
//! **CE bus**, and the whole of that wire is five virtual methods on one
//! service-processor interface object:
//!
//! | slot | method | this crate |
//! |---|---|---|
//! | `+0x08` | CE-bus message send `(msg, flag)` | [`ServiceProcessor::send`] |
//! | `+0x10` | CE-bus message send, resident `(msg, buf)` | [`ServiceProcessor::send_resident`] |
//! | `+0x18` | ack receive, synchronous `(ack)` | [`ServiceProcessor::ack_synch_receive`] |
//! | `+0x20` | ack receive, asynchronous `()` | [`ServiceProcessor::ack_asynch_receive`] |
//! | `+0x28` | DMA to SP `(len, buf, spAddr, flag)` | [`ServiceProcessor::dma_to_sp`] |
//!
//! This crate is not a stand-in above the interface: it **is** the
//! interface's implementation, the place the SPD-bus hardware implementation
//! sits on a real machine.
//!
//! **Two rules are visible in the code:**
//!
//! 1. A request type the table does not model is a **named, counted**
//!    [`Answer::Decline`] returning the interface's own failing rc — never a
//!    silent zero.  The next unanswered message names itself in the end-of-run
//!    ledger instead of hiding behind a generic `0xff`: do not answer a request
//!    you cannot decode.
//! 2. The device never writes into guest memory itself — it has no way to name a
//!    guest address.  It returns the **bytes** a reply consists of
//!    ([`AckReply`]), and the host writes them through its one sanctioned write
//!    path.
//!
//! It depends on nothing: the SP is not on the SPD bus, has no RRCB, no IOMMU,
//! no TCE and no ring.  Its one DMA is into *SP* address space.
//!
//! **Its non-volatile storage** keeps every record the operating system writes
//! to it, byte for byte: the system record (serial, type, unique ID, the counts
//! that tie its copies together, and the load-source disk), the operator
//! panel's copy of that record, and the system unit's VPD ([`ServiceProcessor::nv`]).
//! The host keeps the store with the chassis and loads it back before the next
//! power-on ([`ServiceProcessor::load_nv`]).

use std::collections::BTreeMap;
use std::fmt;

// ---------------------------------------------------------------------------
// The wire
// ---------------------------------------------------------------------------

/// A CE-bus message: 12 bytes, and the same shape for a request and an ack.
///
/// The message object stores `+0x00` the type and `+0x04`/`+0x08` the
/// subclass payload; an ack adds no fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CeMessage {
    pub typ: u32,
    pub w4: u32,
    pub w8: u32,
}

impl CeMessage {
    pub const fn new(typ: u32, w4: u32, w8: u32) -> Self {
        CeMessage { typ, w4, w8 }
    }
}

/// Why a request was declined.  Every variant NAMES itself in the ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The type is not in the table and has never been seen: do not answer a
    /// request you cannot decode.
    UnknownType,
    /// Seen, decoded far enough to name, and deliberately not modelled.
    NotModelled(&'static str),
    /// An ack was asked for and none is owed.
    NoAckPending,
    /// `0x40 TODRead` with no battery clock declared — the guest's read fails
    /// and it falls back to its built-in date, 1988-01-01 12:00:00.
    NoClockDeclared,
    /// No service processor was declared at all: the system's interface has
    /// nothing behind it.
    NoServiceProcessor,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::UnknownType => write!(f, "a CE type the table does not know"),
            Reason::NotModelled(w) => write!(f, "not modelled: {w}"),
            Reason::NoAckPending => write!(f, "no ack owed"),
            Reason::NoClockDeclared => write!(f, "no battery clock declared"),
            Reason::NoServiceProcessor => write!(f, "no service processor declared"),
        }
    }
}

/// What a CE message sent over the bus comes to ([`ServiceProcessor::send_on_the_bus`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// Performed, and the acknowledgement it owed taken: its fields.
    Acknowledged(AckReply),
    /// The service processor removes power.
    PowerOff,
    /// The service processor cycles the processor's power and starts the IPL it holds.
    Ipl,
    /// Declined: the failing return code, and why.
    Declined(Reason),
}

/// What the service processor does with a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Performed.  `send` returns **rc 0**, and an ack is owed: the caller's
    /// `ackSynchReceive` will take it.  `reply` is the `(w4, w8)` payload the SP
    /// puts in the ack, or `None` when the ack carries only its status.
    ///
    /// The caller's return code is byte 2 of the ack's `+0x00` word, which the
    /// caller's own constructor already leaves zero — so an ack returned with
    /// its type word untouched reads as rc 0.  This is why the device never
    /// writes the caller's reply byte.
    Performed { reply: Option<(u32, u32)> },
    /// The SP removes power.  Nothing runs after it takes this message.
    PowerOff,
    /// The SP cycles the processor's power and starts an IPL of the type it holds
    /// ([`ServiceProcessor::ipl_type`]).  Nothing of this IPL runs after it takes this
    /// message.
    Ipl,
    /// Not performed.  `send` returns **rc 1** — the interface's own failing
    /// path.
    Decline(Reason),
}

/// What the host writes into the guest's ack object — and nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AckReply {
    /// No ack is owed: `ackSynchReceive` returns rc 1 and the caller's reply
    /// byte keeps the `0xff` it preset.
    None,
    /// rc 0, and the ack is left exactly as the caller constructed it.  Its type
    /// word's byte 2 is already zero, so the caller reads rc 0.
    AsConstructed,
    /// rc 0, and these two words are written into the ack at `+0x04`/`+0x08`: a
    /// time-of-day read's fields, beside which the host puts its auxiliary byte.
    Fields { w4: u32, w8: u32 },
    /// rc 0, and this word is written into the ack at `+0x04`, zero at `+0x08`.
    Word { w4: u32 },
}

impl AckReply {
    /// The acknowledgement's payload words, zero where it carries none.
    pub fn words(&self) -> (u32, u32) {
        match *self {
            AckReply::Fields { w4, w8 } => (w4, w8),
            AckReply::Word { w4 } => (w4, 0),
            AckReply::AsConstructed | AckReply::None => (0, 0),
        }
    }

    /// The first payload word, of an acknowledgement that carries one.
    pub fn word(&self) -> Option<u32> {
        match *self {
            AckReply::Fields { w4, .. } | AckReply::Word { w4 } => Some(w4),
            AckReply::AsConstructed | AckReply::None => None,
        }
    }
}

// ---------------------------------------------------------------------------
// The battery clock
// ---------------------------------------------------------------------------

/// The constantly-powered (battery-backed) time of day, as six civil fields.
///
/// The host declares them from the same declaration that drives SPR 1022, so
/// the date arithmetic stays in one place and this crate needs no calendar.  It
/// does NOT advance during a run: the operating system reads it once or twice
/// per IPL, and every reading in a run is the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockFields {
    pub year: u32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// Two BCD digits.
fn bcd2(v: u32) -> u32 {
    ((v / 10 % 10) << 4) | (v % 10)
}

/// Four BCD digits.
fn bcd4(v: u32) -> u32 {
    (bcd2(v / 100) << 8) | bcd2(v)
}

impl ClockFields {
    /// The two payload words of a TOD-read ack: `w4>>16` is the four-digit
    /// year, `w4>>8` the second, `w4` the minute, `w8>>24` the hour, `w8>>16` a
    /// byte the guest never reads, `w8>>8` the day and `w8` the month.  BCD, not
    /// binary: with binary fields the guest renders `"07EA"` for 2026 and
    /// rejects the record (rc `0x1703`).
    pub fn tod_ack_words(&self) -> (u32, u32) {
        let w4 = (bcd4(self.year) << 16) | (bcd2(self.second) << 8) | bcd2(self.minute);
        let w8 = (bcd2(self.hour) << 24) | (bcd2(self.day) << 8) | bcd2(self.month);
        (w4, w8)
    }
}

// ---------------------------------------------------------------------------
// The front panel
// ---------------------------------------------------------------------------

/// The nine 32-bit words of the operator panel: function 11 shows word 1, the
/// System Reference Code, and functions 12-19 show words 2-9.
#[derive(Clone, Debug, Default)]
pub struct Panel {
    pub words: [u32; 9],
    pub count: usize,
    /// The last SRC the panel changed to, and the step it arrived.
    pub last_src: Option<(u32, u64)>,
    pub displays: u64,
}

// ---------------------------------------------------------------------------
// Declaration and counters
// ---------------------------------------------------------------------------

/// What the host declares about this service processor.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpDeclaration {
    /// The battery clock, or `None` — no clock declared, the guest's fallback date.
    pub clock: Option<ClockFields>,
}

/// The keylock in manual, one-hot as the IPL parameter block and the panel's status carry it.
pub const KEYLOCK_MANUAL: u8 = 0x2;
/// The keylock in normal, one-hot.
pub const KEYLOCK_NORMAL: u8 = 0x4;

/// The panel's status word, as a panel-status read's ack carries it at `+0x04`:
/// bit `0x0200_0000` always set; the keylock one-hot at bits 16-19 (`0x1` secure,
/// `0x2` manual, `0x4` normal, `0x8` auto -- the IPL parameter block's encoding);
/// and at bits 8-11 `0x8` with the IPL type in the low two bits (0 A, 1 B, 2 C,
/// 3 D).  Nothing else is declared, so every other bit is zero.
pub fn panel_status_word(keylock: u8, ipl_type: u8) -> u32 {
    0x0200_0000 | (u32::from(keylock & 0x0F) << 16) | ((0x8 | u32::from(ipl_type & 0x3)) << 8)
}

/// Per-type traffic.  `seen` counts requests at the interface; `performed` and
/// `declined` split them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TypeCount {
    pub seen: u64,
    pub performed: u64,
    pub declined: u64,
}

#[derive(Clone, Debug, Default)]
pub struct SpCounters {
    pub by_type: BTreeMap<u32, TypeCount>,
    pub sends: u64,
    pub sends_resident: u64,
    pub acks_taken: u64,
    pub acks_declined: u64,
    /// An owed ack replaced by a later send before anyone took it.  On the
    /// asynchronous senders this is normal; a rising count on the synchronous
    /// ones would not be.
    pub acks_dropped: u64,
    /// Calls of the asynchronous receive, whether or not an ack was owed.
    pub asynch_polls: u64,
    pub dma_calls: u64,
    pub dma_words: u64,
    /// DST's log-entry append called with a null log object.
    pub log_entries_skipped: u64,
    /// Requests that reached the pure-virtual target instead of the device —
    /// see [`ServiceProcessor::note_pure_virtual`].  Must stay 0.
    pub pure_virtual_hits: u64,
    /// Records written into the non-volatile store.
    pub nv_writes: u64,
}

// ---------------------------------------------------------------------------
// The names — every CE type the operating system has been seen to send
// ---------------------------------------------------------------------------

/// The CE message type names.
pub fn type_name(typ: u32) -> Option<&'static str> {
    Some(match typ {
        0x40 => "time-of-day read",
        0x41 => "time-of-day write",
        0x42 => "timed power-on read",
        0x43 => "timed power-on write",
        0x44 => "timed power-on disable",
        0x45 => "remote power-on disable",
        0x46 => "auto power restart disable",
        0x47 => "time-of-day year parameters",
        0x48 => "panel status",
        0x49 => "panel power control",
        0x4a => "SRC display",
        0x4b => "panel clear SRC",
        0x4d => "power off",
        0x14d => "power off, auto power restart as set",
        0x4e => "programmed IPL (0x4e)",
        0x14e => "directed programmed IPL",
        0x24d => "programmed IPL, cold",
        0x34e => "programmed IPL",
        0x44e => "programmed IPL (0x44e)",
        0x148 => "keylock write",
        0x4f => "panel deactivate function",
        0x451 => "VPD write: system unit",
        0x851 => "VPD write: system record",
        0x951 => "VPD write: system record, panel copy",
        0x551 => "VPD write: the system VPD's first word, in the message",
        0x651 => "VPD write: system VPD fields, in the message",
        0x54 => "SPCN",
        0x55 => "CPM enable",
        0x56 => "EST",
        0x57 => "service-processor unit IPL",
        0x657 => "dump target available",
        0x145 => "remote power-on enable",
        0x146 => "auto power restart enable",
        0x14f => "panel activate function",
        0x155 => "CPM disable",
        0xff4c => "IPL speed write",
        0x84c => "IPL type write (A)",
        0x94c => "IPL type write (B)",
        0xa4c => "IPL type write (C)",
        0xb4c => "IPL type write (D)",
        _ => return None,
    })
}

/// Time-of-day read: the battery clock's reading is the answer.
pub const CE_TOD_READ: u32 = 0x40;
/// Time-of-day write: the payload sets the battery clock.
pub const CE_TOD_WRITE: u32 = 0x41;
/// The SRC-display message type.
pub const CE_SRC_DISPLAY: u32 = 0x4a;
/// The panel status: the keylock and the panel's state in the acknowledgement's word.
pub const CE_PANEL_STATUS: u32 = 0x48;
/// A control-panel function turned on, and off.
pub const CE_PANEL_FUNCTION_ON: u32 = 0x14f;
pub const CE_PANEL_FUNCTION_OFF: u32 = 0x4f;
/// The power-off message type: the operating system's power-off sends `0x4d`
/// and the message reaches the interface.
pub const CE_POWER_OFF: u32 = 0x4d;
/// The power-off that leaves the auto-power-restart setting as it stands.
pub const CE_POWER_OFF_APR: u32 = 0x14d;
/// The clear of the panel's SRC: the first message of an IPL request.
pub const CE_CLEAR_SRC: u32 = 0x4b;
/// The IPL requests: the system asks the SP to IPL it again.  `0x14e` is the directed IPL a
/// licensed-internal-code install ends with; the others are a restart's, by its kind.
pub const CE_IPL_REQUESTS: [u32; 5] = [0x4e, 0x14e, 0x24d, 0x34e, 0x44e];
/// The IPL type writes, A to D: the type the next IPL takes.
pub const CE_IPL_TYPE_WRITES: [u32; 4] = [0x84c, 0x94c, 0xa4c, 0xb4c];
/// The VPD writes (function 0x51).  A record travels first, by DMA into the SP's
/// storage (to SP address 0 from one system, to another address from another: the
/// SP takes it wherever it landed); the message names which of the SP's records it
/// replaces.  A write with no record moved before it carries its fields in the
/// message's own words and is performed all the same: the store keeps nothing new.
pub const CE_VPD_WRITE_UNIT: u32 = 0x451;
pub const CE_VPD_WRITE_WORD: u32 = 0x551;
pub const CE_VPD_WRITE_FIELDS: u32 = 0x651;
pub const CE_VPD_WRITE_SYSTEM: u32 = 0x851;
pub const CE_VPD_WRITE_PANEL: u32 = 0x951;
/// Every VPD write the table performs.
pub const CE_VPD_WRITES: [u32; 5] = [CE_VPD_WRITE_UNIT, CE_VPD_WRITE_WORD, CE_VPD_WRITE_FIELDS, CE_VPD_WRITE_SYSTEM, CE_VPD_WRITE_PANEL];

// ---------------------------------------------------------------------------
// The device
// ---------------------------------------------------------------------------

/// What the service processor is to do with the processor's power, and who asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerRequest {
    /// The processor's power is cycled and an IPL starts; otherwise power is removed.
    pub ipl: bool,
    /// The system's message that asked, or `None` for the operator at the control panel.
    pub message: Option<u32>,
}

/// What the state file leaves out of the service processor: the control panel's selections (the
/// keylock's position, the IPL type the next IPL takes, the system's IPL type writes of this IPL)
/// and a power request.  A debugger checkpoint keeps them beside the state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelSelections {
    pub keylock: Option<u8>,
    pub ipl_type: Option<u8>,
    pub ipl_type_writes: u64,
    pub power: Option<PowerRequest>,
}

/// The service processor.
#[derive(Clone, Debug)]
pub struct ServiceProcessor {
    decl: SpDeclaration,
    /// The ack owed to the next synchronous ack receive, if any.
    pending_ack: Option<AckReply>,
    /// Bytes moved by DMA to SP and not yet consumed by an SRC display or a
    /// VPD write.
    pending_dma: Option<Vec<u8>>,
    panel: Panel,
    /// The year/century parameters the guest last wrote (`0x47`).  Kept because
    /// the SP keeps them; read back by nothing.
    year_parms: Option<(u32, u32)>,
    /// The non-volatile store: each record by the VPD-write type that carried it.
    nv: BTreeMap<u32, Vec<u8>>,
    /// Rises by one on every record written, so the host persists on change.
    nv_generation: u64,
    counters: SpCounters,
    /// The control panel's keylock position, one-hot as the IPL parameter block encodes it
    /// (`0x1` secure, `0x2` manual, `0x4` normal, `0x8` auto), `None` until the panel is
    /// declared.  The operator turns it; the service processor keeps it while it is powered.
    keylock: Option<u8>,
    /// The IPL type the panel holds, which the next IPL takes (0 A, 1 B, 2 C, 3 D): the type
    /// of this IPL, until the operator selects another or the system writes one.  `None` until
    /// the panel is declared.
    ipl_type: Option<u8>,
    /// IPL type writes the system made in this IPL.
    ipl_type_writes: u64,
    /// What is to be done with the processor's power, once asked: nothing of this IPL runs
    /// after it.
    power: Option<PowerRequest>,
    /// Explicit chassis declaration; ordinary boots retain the previous unsupported response.
    panel_services: bool,
}

impl ServiceProcessor {
    pub fn new(decl: SpDeclaration) -> Self {
        ServiceProcessor {
            decl,
            pending_ack: None,
            pending_dma: None,
            panel: Panel::default(),
            year_parms: None,
            nv: BTreeMap::new(),
            nv_generation: 0,
            counters: SpCounters::default(),
            keylock: None,
            ipl_type: None,
            ipl_type_writes: 0,
            power: None,
            panel_services: false,
        }
    }

    /// Reset for an IPL, as the processor's power comes on, `clock` the battery clock as it
    /// stands: what the last IPL left owed or pending, the panel's display, the store and the
    /// counters are as a service processor just built has them.  The keylock's position and the
    /// IPL type selected stay as they are.
    pub fn reset_for_ipl(&mut self, clock: Option<ClockFields>) {
        let (keylock, ipl_type) = (self.keylock, self.ipl_type);
        let panel_services = self.panel_services;
        *self = ServiceProcessor::new(SpDeclaration { clock });
        self.keylock = keylock;
        self.ipl_type = ipl_type;
        self.panel_services = panel_services;
    }

    /// The operator asks at the control panel for the processor's power to be cycled or
    /// removed.
    pub fn request_power(&mut self, request: PowerRequest) {
        self.power = Some(request);
    }

    /// What is to be done with the processor's power, when something asked.
    pub fn power_request(&self) -> Option<PowerRequest> {
        self.power
    }

    /// The battery clock as it now stands, handed over before each time-of-day
    /// message (the clock does not advance by itself).  Only the clock changes:
    /// the store, the panel, pending state and the counters are the device's own.
    pub fn set_clock(&mut self, clock: Option<ClockFields>) {
        self.decl.clock = clock;
    }

    /// The control panel as it stands at power-on: the keylock's position (one-hot) and the
    /// IPL type selected.  With either undeclared the panel-status read declines.
    pub fn declare_panel(&mut self, keylock: Option<u8>, ipl_type: Option<u8>) {
        self.keylock = keylock.map(|k| k & 0x0F);
        self.ipl_type = ipl_type.map(|t| t & 0x3);
        self.ipl_type_writes = 0;
    }

    /// The operator turned the keylock (one-hot).  The system sees it at its next
    /// panel-status read.
    pub fn set_keylock(&mut self, keylock: u8) {
        self.keylock = Some(keylock & 0x0F);
    }

    /// The operator selected an IPL type (0 A, 1 B, 2 C, 3 D) for the next IPL.
    pub fn select_ipl_type(&mut self, ipl_type: u8) {
        self.ipl_type = Some(ipl_type & 0x3);
    }

    /// Build an operator function notification; the guest decides whether to handle it.
    pub fn function_notification(&self, function: u8) -> Result<CeMessage, &'static str> {
        if !self.panel_services {
            return Err("experimental panel_services is not declared");
        }
        if self.keylock != Some(KEYLOCK_MANUAL) {
            return Err("service function delivery requires manual keylock");
        }
        Ok(CeMessage { typ: 0x5d, w4: u32::from(function) << 16, w8: 0 })
    }

    /// Opt in to physical service-function handling; redeclared by the chassis after resume.
    pub fn declare_panel_services(&mut self, enabled: bool) {
        self.panel_services = enabled;
    }

    /// What the state leaves out: the panel's selections and a power request.
    pub fn selections(&self) -> PanelSelections {
        PanelSelections { keylock: self.keylock, ipl_type: self.ipl_type, ipl_type_writes: self.ipl_type_writes, power: self.power }
    }

    /// The panel's selections and a power request as [`ServiceProcessor::selections`] took them.
    pub fn put_selections(&mut self, s: PanelSelections) {
        self.keylock = s.keylock;
        self.ipl_type = s.ipl_type;
        self.ipl_type_writes = s.ipl_type_writes;
        self.power = s.power;
    }

    /// The keylock's position, one-hot.
    pub fn keylock(&self) -> Option<u8> {
        self.keylock
    }

    /// IPL type writes the system made in this IPL.
    pub fn ipl_type_writes(&self) -> u64 {
        self.ipl_type_writes
    }

    // -- the vtable ---------------------------------------------------------

    /// Vtable slot `+0x08` — CE-bus message send `(msg, flag)`.
    ///
    /// `flag` is 0 when the caller performed the send itself and 1 when the SP
    /// task's queue did it on its behalf.  Both arms converge here, so the device
    /// sees every message exactly once and never has to model the queue.
    pub fn send(&mut self, msg: CeMessage, flag: u32, step: u64) -> Answer {
        self.counters.sends += 1;
        self.dispatch(msg, flag, step)
    }

    /// Vtable slot `+0x10` — CE-bus message send, resident `(msg, buf)`.  Same
    /// table; counted apart because the operating system is not known to use it.
    pub fn send_resident(&mut self, msg: CeMessage, step: u64) -> Answer {
        self.counters.sends_resident += 1;
        self.dispatch(msg, 0, step)
    }

    fn dispatch(&mut self, msg: CeMessage, _flag: u32, step: u64) -> Answer {
        let answer = self.answer(msg, step);
        let e = self.counters.by_type.entry(msg.typ).or_default();
        e.seen += 1;
        match answer {
            Answer::Decline(_) => e.declined += 1,
            _ => e.performed += 1,
        }
        if let Answer::Performed { reply } = answer {
            if self.pending_ack.is_some() {
                self.counters.acks_dropped += 1;
            }
            self.pending_ack = Some(match reply {
                None => AckReply::AsConstructed,
                Some((w4, w8)) if msg.typ == 0x40 => AckReply::Fields { w4, w8 },
                // the panel-status read: one word, its +0x08 zero
                Some((w4, _)) => AckReply::Word { w4 },
            });
        }
        answer
    }

    /// The message table.  Every row is a modelled behaviour; everything else
    /// declines **by name**.
    fn answer(&mut self, msg: CeMessage, step: u64) -> Answer {
        match msg.typ {
            // --- the battery clock ---
            0x40 => match self.decl.clock {
                Some(c) => {
                    let (w4, w8) = c.tod_ack_words();
                    Answer::Performed {
                        reply: Some((w4, w8)),
                    }
                }
                None => Answer::Decline(Reason::NoClockDeclared),
            },
            // The year/century parameters: a WRITE into the SP's own clock.  The
            // guest vetoes the SP-clock arm on its return code, so the read alone
            // is not enough.
            0x47 => {
                self.year_parms = Some((msg.w4, msg.w8));
                Answer::Performed { reply: None }
            }

            // --- machine attributes that live only inside the SP ---
            0x41 => Answer::Performed { reply: None }, // TODWrite
            0x44 => Answer::Performed { reply: None }, // TPODisable
            0x45 => Answer::Performed { reply: None }, // RPODisable
            0x46 => Answer::Performed { reply: None }, // APRDisable
            0xff4c => Answer::Performed { reply: None }, // IPLWriteSpeed

            // --- the service processor's unit, brought up by the system (type low byte 0x57) ---
            //
            // The last step of the system's IPL of the service processor's unit on its bus.  Sent
            // to the second unit under the hardware environment, it is the bus's: taken there
            // with its completion and no acknowledgement (`solstice-bus`).  Here: taken.
            0x57 => Answer::Performed { reply: None },
            // That a main-store dump has a target: this service processor takes no dump.
            0x657 => Answer::Decline(Reason::NotModelled(
                "dump target available: the service processor takes no main-store dump",
            )),

            // --- the front panel ---
            //
            // The panel shows the words and the display is performed: the ack it owes is
            // the one the guest's display routine asks for through the asynchronous
            // receive (vtable +0x20, [`ServiceProcessor::ack_asynch_receive`]); on the bus
            // the same ack rides in the acknowledgement message, return code 0.
            CE_SRC_DISPLAY => {
                self.show_src(msg, step);
                Answer::Performed { reply: None }
            }

            // --- the panel's status: its word at the ack's +0x04, from the keylock where it
            // stands and the IPL type the panel holds ---
            CE_PANEL_STATUS => match (self.keylock, self.ipl_type) {
                (Some(keylock), Some(ipl_type)) => Answer::Performed { reply: Some((panel_status_word(keylock, ipl_type), 0)) },
                _ => Answer::Decline(Reason::NotModelled("no panel status declared")),
            },

            // --- the power-off: the SP removes power and nothing runs after ---
            CE_POWER_OFF | CE_POWER_OFF_APR => {
                self.power = Some(PowerRequest { ipl: false, message: Some(msg.typ) });
                Answer::PowerOff
            }

            // --- the IPL the system asks for: its panel's SRC cleared, the type of the next
            // IPL written, then the request, after which nothing of this IPL runs ---
            CE_CLEAR_SRC => {
                self.panel.count = 0;
                self.panel.words = [0; 9];
                Answer::Performed { reply: None }
            }
            t if CE_IPL_TYPE_WRITES.contains(&t) => {
                self.ipl_type = Some(((t >> 8) - 8) as u8);
                self.ipl_type_writes += 1;
                Answer::Performed { reply: None }
            }
            t if CE_IPL_REQUESTS.contains(&t) => {
                self.power = Some(PowerRequest { ipl: true, message: Some(t) });
                Answer::Ipl
            }

            // --- seen, named, deliberately not modelled ---
            0x49 => Answer::Decline(Reason::NotModelled("panel power control")),
            0x54 => Answer::Decline(Reason::NotModelled("SPCN power network")),

            // --- the non-volatile store: the record moved by DMA first, wherever it landed,
            // is kept; a write that carries its fields in the message keeps nothing new ---
            t if CE_VPD_WRITES.contains(&t) => {
                if let Some(record) = self.pending_dma.take() {
                    self.nv.insert(t, record);
                    self.nv_generation += 1;
                    self.counters.nv_writes += 1;
                }
                Answer::Performed { reply: None }
            }
            // --- a control-panel function turned on (0x14f) or off (0x4f): taken.  The panel
            // keeps no per-function state; an operator's function reaches the system only through
            // [`ServiceProcessor::function_notification`] ---
            CE_PANEL_FUNCTION_ON | CE_PANEL_FUNCTION_OFF => Answer::Performed { reply: None },
            0x24a => Answer::Decline(Reason::NotModelled("unnamed: the type has no known name")),

            _ => Answer::Decline(Reason::UnknownType),
        }
    }

    fn show_src(&mut self, msg: CeMessage, step: u64) {
        // An SRC display message carries the count at +4 and, when the count is
        // 1, the SRC itself at +8.  More than one word arrived by an earlier DMA
        // to SP.
        let count = (msg.w4 as usize).clamp(1, 9);
        let words: Vec<u32> = if msg.w4 == 1 {
            vec![msg.w8]
        } else {
            match self.pending_dma.take() {
                Some(b) => b.chunks(4).take(count).map(be_word).collect(),
                None => vec![msg.w8],
            }
        };
        self.panel.count = words.len();
        self.panel.words = [0; 9];
        for (i, w) in words.iter().enumerate() {
            self.panel.words[i] = *w;
        }
        self.panel.displays += 1;
        if let Some(first) = words.first() {
            self.panel.last_src = Some((*first, step));
        }
    }

    /// Vtable slot `+0x18` — ack receive, synchronous `(ack)`.  Takes the ack
    /// owed by the last performed send.
    pub fn ack_synch_receive(&mut self, _step: u64) -> AckReply {
        match self.pending_ack.take() {
            Some(a) => {
                self.counters.acks_taken += 1;
                a
            }
            None => {
                self.counters.acks_declined += 1;
                AckReply::None
            }
        }
    }

    /// A CE message as a unit of the bus takes it: the send and the synchronous receive in
    /// one, since the one acknowledgement message on the wire carries the send's return code
    /// and the acknowledgement's fields together.  `clock` is the battery clock's part in a
    /// time-of-day message ([`CE_TOD_READ`], [`CE_TOD_WRITE`]): the reading a read answers,
    /// or the write's payload taken, set on the device first.
    pub fn send_on_the_bus(&mut self, msg: CeMessage, clock: Option<ClockFields>, step: u64) -> Sent {
        if let Some(c) = clock {
            self.set_clock(Some(c));
        }
        match self.send(msg, 0, step) {
            Answer::Performed { .. } => Sent::Acknowledged(self.ack_synch_receive(step)),
            Answer::PowerOff => Sent::PowerOff,
            Answer::Ipl => Sent::Ipl,
            Answer::Decline(why) => Sent::Declined(why),
        }
    }

    /// Vtable slot `+0x20` — ack receive, asynchronous `()`.  Takes the ack owed by
    /// the last performed send, as the synchronous receive does: the SRC display's
    /// success arm asks for its ack here, and reads nothing of it but that it came.
    /// With none owed the receive fails, rc 1.
    pub fn ack_asynch_receive(&mut self, _step: u64) -> Answer {
        self.counters.asynch_polls += 1;
        match self.pending_ack.take() {
            Some(_) => {
                self.counters.acks_taken += 1;
                Answer::Performed { reply: None }
            }
            None => {
                self.counters.acks_declined += 1;
                Answer::Decline(Reason::NoAckPending)
            }
        }
    }

    /// Vtable slot `+0x28` — DMA to SP `(len, buf, spAddr, flag)`.  The host has
    /// already read the `len` bytes out of the guest; this takes them.  Returns
    /// the rc the wrapper hands back (0 = moved).
    pub fn dma_to_sp(&mut self, bytes: &[u8], _sp_addr: u64, _step: u64) -> u32 {
        self.counters.dma_calls += 1;
        self.counters.dma_words += ((bytes.len() + 3) / 4) as u64;
        self.pending_dma = Some(bytes.to_vec());
        0
    }

    /// A DMA out of the SP's storage `(len, buf, spAddr, flag 0)`: under the hardware
    /// environment the system reads 0x80 bytes at SP address 0 (the SP communication area) for
    /// its performance recorder, which checks the area's first word for its eyecatcher (EBCDIC
    /// `SPCA`) and stamps its entries from another source when it is absent.  This SP keeps no
    /// such area: the read is refused with the reason, and the bus supplies zeros (the
    /// simulator environment's interface never moves these bytes at all).
    pub fn dma_from_sp(&mut self, _sp_addr: u64, _len: usize, _step: u64) -> Result<Vec<u8>, &'static str> {
        Err("the SP communication area (eyecatcher SPCA) is not modelled")
    }

    // -- the non-volatile store ----------------------------------------------

    /// Every record the operating system has written, keyed by the VPD-write
    /// type that carried it, byte for byte.
    pub fn nv(&self) -> &BTreeMap<u32, Vec<u8>> {
        &self.nv
    }

    /// Load the store the chassis kept, before the first message of a run.
    pub fn load_nv(&mut self, records: BTreeMap<u32, Vec<u8>>) {
        self.nv = records;
    }

    /// The IPL type the panel holds, which the next IPL takes (0 A, 1 B, 2 C, 3 D).
    pub fn ipl_type(&self) -> Option<u8> {
        self.ipl_type
    }

    /// Rises by one on every record written.
    pub fn nv_generation(&self) -> u64 {
        self.nv_generation
    }

    // -- the rest of the SP -------------------------------------------------

    /// DST's log-entry append was called with a null log object: DST files its
    /// log entries into a log that does not exist on this machine, and the append
    /// is skipped.  Counted, not modelled.
    pub fn note_log_skip(&mut self) {
        self.counters.log_entries_skipped += 1;
    }

    /// Something dispatched through a vtable slot of the interface without going
    /// through one of the five methods, and landed on the pure-virtual target.
    /// Must never happen, and is counted so that silence is proven: a device
    /// that answers nothing and a device that is never asked look the same from
    /// outside.
    pub fn note_pure_virtual(&mut self) -> u64 {
        self.counters.pure_virtual_hits += 1;
        self.counters.pure_virtual_hits
    }

    pub fn panel(&self) -> &Panel {
        &self.panel
    }
    pub fn counters(&self) -> &SpCounters {
        &self.counters
    }
    pub fn clock(&self) -> Option<ClockFields> {
        self.decl.clock
    }
    pub fn year_parms(&self) -> Option<(u32, u32)> {
        self.year_parms
    }
    /// Every value this device asserts to the guest, with where it comes from —
    /// for the run's `CONFIG|` banner.
    pub fn declarations(&self) -> Vec<(&'static str, String, &'static str)> {
        let mut v = Vec::new();
        v.push((
            "sp.battery_clock",
            match self.decl.clock {
                Some(c) => format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    c.year, c.month, c.day, c.hour, c.minute, c.second
                ),
                None => "(none: the guest's read fails and it falls back to 1988-01-01 12:00:00)".into(),
            },
            "declared -- the machine's time of day, the same declaration SPR 1022 takes",
        ));
        v.push((
            "sp.message_table",
            self.table_summary(),
            "declared -- the CE message types the service processor performs",
        ));
        v
    }

    fn table_summary(&self) -> String {
        let modelled = [
            0x40u32, 0x41, 0x44, 0x45, 0x46, 0x47, 0x48, 0x4b, 0x4d, 0x4e, 0x4f, 0x14d, 0x14e, 0x14f, 0x24d, 0x34e, 0x44e,
            0x451, 0x551, 0x651, 0x84c, 0x851, 0x94c, 0x951, 0xa4c, 0xb4c, 0xff4c,
        ];
        modelled
            .iter()
            .map(|t| format!("{:#x}", t))
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// A big-endian word from up to four bytes (a short tail is zero-filled).
fn be_word(c: &[u8]) -> u32 {
    let mut w = [0u8; 4];
    w[..c.len()].copy_from_slice(c);
    u32::from_be_bytes(w)
}


// -- the state file (`solstice_formats::state`)

use solstice_formats::state::{Reader, State, StateError, Writer};

impl State for AckReply {
    fn put(&self, w: &mut Writer) {
        match *self {
            AckReply::None => w.u8(0),
            AckReply::AsConstructed => w.u8(1),
            AckReply::Fields { w4, w8 } => {
                w.u8(2);
                w.u32(w4);
                w.u32(w8);
            }
            AckReply::Word { w4 } => {
                w.u8(3);
                w.u32(w4);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(match r.u8()? {
            0 => AckReply::None,
            1 => AckReply::AsConstructed,
            2 => AckReply::Fields { w4: r.u32()?, w8: r.u32()? },
            3 => AckReply::Word { w4: r.u32()? },
            _ => return Err(r.error("not an acknowledgement")),
        })
    }
}

solstice_formats::state_struct!(ClockFields { year, month, day, hour, minute, second });
solstice_formats::state_struct!(Panel { words, count, last_src, displays });
// the panel's status is handed over again before every panel-status read
solstice_formats::state_struct!(SpDeclaration { clock });
solstice_formats::state_struct!(TypeCount { seen, performed, declined });
solstice_formats::state_struct!(SpCounters {
    by_type, sends, sends_resident, acks_taken, acks_declined, acks_dropped, asynch_polls, dma_calls,
    dma_words, log_entries_skipped, pure_virtual_hits, nv_writes
});
// The control panel is not in the state: a resume declares it again, as a power-on does.
solstice_formats::state_struct!(ServiceProcessor { decl, pending_ack, pending_dma, panel, year_parms, nv, nv_generation, counters } skip { keylock = None, ipl_type = None, ipl_type_writes = 0, power = None, panel_services = false });

#[cfg(test)]
mod tests;
