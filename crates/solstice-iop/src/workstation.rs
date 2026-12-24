//! The 2746 twinax workstation controller: the station lifecycle, the SNA
//! session table, and the inbound queue — from the wire alone.
//!
//! **It never reads a guest object.**  This controller is handed a decoded
//! [`Command`] (the code, the block, the DATA-OUT) and holds a [`Display`], and
//! that is all it has.  In particular
//!
//! * the BIND RU it echoes is **the request's own DATA-OUT**;
//! * whether a +RSP is owed is **its own session state**;
//! * which LU a PIU belongs to is **the LSID in the request's TH**;
//! * whether the display's read is armed is **the datastream's suffix**.
//!
//! **Addressing is the bus's.**  A controller→host record names the buffer it
//! wrote through a **pool token**, and the connection it belongs to through a
//! **router key**.  This controller composes the record's message header and the
//! whole `0x4d10` buffer, leaves the addressing half of the message ZERO, and the
//! bus fills both: the token from its own IOMMU window, the key from its own
//! connection table.
//!
//! **What this controller does NOT answer.**  `0x0aa3` Activate brings the
//! twinax chain up — failing it deletes the guest's twinax line and station
//! objects and every console object — but it is an **IOP-level** command: it
//! arrives on connection 1, selector `0x0005/0x0005`
//! (`ServiceSelector::IOP_CONTROL`), twice, BEFORE the workstation connection
//! is opened.  [`accepts`](Ioa::accepts) matches `WORKSTATION` alone and a
//! `0x0aa3` reaching here HALTS by name; [`STATUS_ACTIVATE`] keeps its status
//! for whoever does serve it.
//!
//! A PIU whose TH/RH/RU matches no known exchange returns [`Outcome::Halt`] with
//! the bytes.  We never answer what we have not decoded.

use std::collections::{BTreeMap, VecDeque};

use solstice_bus::declared::Declared;
use solstice_bus::ioa::{Command, ConsoleEvent, InboundRecord, Ioa, Note, Notes, Outcome, Reply, WriteKind};
use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::rrcb::DataIn;
use solstice_devices::datastream;
use solstice_devices::display::{
    aid, field_data_at, read_kind_of, system_request_text, Display, Inbound, ReadKind,
};
use solstice_devices::display5250::SAVE_IMAGE_MAX;

// ---------------------------------------------------------------- the wire

/// The CCIOA commands this controller answers.
pub mod code {
    /// Activate — brings the whole twinax stack up.
    ///
    /// **NOT this controller's command.**  `0x0aa3` arrives TWICE on
    /// **connection 1, the IOP's own control connection, selector
    /// `0x0005/0x0005`** (`ServiceSelector::IOP_CONTROL`), both BEFORE the
    /// workstation connection is opened.  It is an IOP-level command, filed
    /// with the twinax chain because that is what failing it destroys.  The
    /// code is named here so a `0x0aa3` that reaches this controller can be
    /// HALTED by name instead of being answered on the wrong connection.
    pub const ACTIVATE: u16 = 0x0aa3;
    /// Station up, and the id assignment.
    pub const STATION_UP: u16 = 0x0c0a;
    /// Station down.
    pub const STATION_DOWN: u16 = 0x0c0b;
    /// The LD write: the doorbell that carries a PIU in its DATA-OUT.
    pub const LD_WRITE: u16 = 0x0d10;
}

/// Offsets inside a twinax request block.
///
/// A `0x0d10` block is one or more 12-byte ENTRIES back to back, each with
/// these offsets relative to its own start: a write too big for one PIU goes
/// as an SNA chain, and the guest packs the chain's elements into ONE request,
/// one entry per element, their DATA-OUT concatenated in entry order.
pub mod block {
    /// u16: the entry's own length (`0x000c`).
    pub const ENTRY_LEN: usize = 0x00;
    /// u16: the DATA-OUT byte count (`lha r20,2(r22)`).
    pub const DATA_OUT_LEN: usize = 0x04;
    /// u32: `word [station+0x29c]`, the station id — quoted back by every
    /// twinax command after `0x0c0a` adopted it.
    pub const STATION_ID: usize = 0x08;
    /// u32: `word [station+0x298]`; its LOW HALFWORD is the port index.
    pub const STATION_WORD: usize = 0x0c;
}

/// What `0x0c0a` sends in [`block::STATION_ID`] before an id has been assigned.
pub const STATION_ID_UNASSIGNED: u32 = 0xffff_ffff;

/// FID3 SNA, as far as the controller decodes it.  There is no SNF on the wire.
pub mod sna {
    /// `TH+0`: the expedited flow.
    pub const TH_EXPEDITED: u8 = 0x3d;
    /// `TH+0`: the normal flow.
    pub const TH_NORMAL: u8 = 0x3c;
    /// `RH0` bit 0: set on a RESPONSE, clear on a request.
    pub const RRI: u8 = 0x80;
    /// `RH1` bit 3: exception response only — a request with it set is never
    /// answered with a +RSP.
    pub const ERI: u8 = 0x10;
    /// RH byte 2 bit `0x20`: CHANGE DIRECTION (the `03 90 20` RH is "RQE1 +
    /// CD").
    pub const RH2_CD: u8 = 0x20;
    /// `RH1` bit 0: definite response 1 requested.
    pub const DR1I: u8 = 0x80;
    /// `RH1` bit 7: the pacing indicator.  On a request, the sender asks for a pacing
    /// response before it sends the next window; on a response, it is one (SNA Formats
    /// GA27-3136).  The system paces its printer sessions.
    pub const PI: u8 = 0x01;
    /// `RH2` bit 0: begin bracket.
    pub const BBI: u8 = 0x80;
    /// `RH2` bit 1: end bracket.
    pub const EBI: u8 = 0x40;
    /// `RH0` bit 5: sense data included -- set on a NEGATIVE response, whose RU
    /// opens with the four sense bytes.
    pub const SDI: u8 = 0x04;
    /// `RH1` bit 3 on a response: response type NEGATIVE.
    pub const RTI: u8 = 0x10;
    /// `RH0` bit 6: begin chain.
    pub const BCI: u8 = 0x02;
    /// `RH0` bit 7: end chain.  `BCI | ECI` is only-in-chain, the RH of every
    /// PIU that is whole by itself.
    pub const ECI: u8 = 0x01;

    /// `RH0` bits 1–2, the RU category.  `0b11` is session control, the only
    /// distinction the exchanges turn on: the four SC requests
    /// (ACTLU/BIND/UNBIND/DACTLU) all carry `0x6b`, and the retract's `0x4b` is
    /// an expedited request whose category bits read `0b10`.  Nothing in the
    /// decode depends on the other categories.
    pub fn is_session_control(rh0: u8) -> bool {
        (rh0 >> 5) & 0b11 == 0b11
    }

    // RU codes, byte 0 of a session-control RU.
    pub const RU_ACTLU: u8 = 0x0d;
    pub const RU_DACTLU: u8 = 0x0e;
    pub const RU_ACTPU: u8 = 0x11;
    pub const RU_BIND: u8 = 0x31;
    pub const RU_UNBIND: u8 = 0x32;
    /// The retract's RU: the host's Signal that takes a read back.
    pub const RU_RETRACT: u8 = 0xc9;
    /// The exact retract request; `c9 00 00 00 01/05 …` is the
    /// message-waiting indicator.
    pub const RETRACT: [u8; 5] = [0xc9, 0x00, 0x01, 0x00, 0x00];

    /// The Attn key's request (SA21-9247-06 2-33, the Signal command): `c9`,
    /// then signal code `00010001`, *"Request to send (Attn key pressed on the
    /// display station)"*, sent on the LU-LU EXPEDITED flow, only in chain,
    /// definite response (1-25, "Operator Uses the Attn Key").
    pub const ATTN_SIGNAL: [u8; 5] = [0xc9, 0x00, 0x01, 0x00, 0x01];
    /// The Signal's RH: DFC category, formatted, only in chain (`0x4b`), DR1
    /// (`0x80`), nothing in byte 2 — byte for byte the RH the HOST's own Signal
    /// (the retract) arrives with.
    pub const SIGNAL_RH: [u8; 3] = [0x4b, 0x80, 0x00];
    /// The system request message's RH (SA21-9247-06 Figure 1-13, FMD on the
    /// SS-LU normal flow: *"Message in EBCDIC characters ... or system request
    /// data"*, unformatted, OIC, RQD, no CD): FMD, FI clear, only in chain
    /// (`0x03`), DR1 (`0x80`), no CD.
    pub const SYSREQ_RH: [u8; 3] = [0x03, 0x80, 0x00];
}

/// Which half of the session pair an LSID names: `0x40` SSCP-LU, `0xc0` LU-LU,
/// `0x00` SSCP-PU.
///
/// The LU NUMBER in the low bits names the DEVICE: every twinax device on the
/// controller rides the one station the system brings up, and the system
/// activates each on its own LU number, `7 × port + switch setting` (measured:
/// the device OS/400 configures at port 1 switch 0 is activated on `0x47`, at
/// port 6 on `0x6a`/`0xea`; the console, port 0 switch 0, on `0x40`/`0xc0`).
/// An LU-LU session is paired with its SSCP-LU sibling by those bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LuKind {
    SscpPu,
    SscpLu,
    LuLu,
    /// `lsid & 0xc0 == 0x80` — never seen.
    Unknown,
}

pub fn lu_kind(lsid: u8) -> LuKind {
    match lsid & 0xc0 {
        0x00 => LuKind::SscpPu,
        0x40 => LuKind::SscpLu,
        0xc0 => LuKind::LuLu,
        _ => LuKind::Unknown,
    }
}

/// The LU number an LSID carries (see [`LuKind`]).
pub fn lu_number(lsid: u8) -> u8 {
    lsid & 0x3f
}

/// One LU's state in the session table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LuState {
    #[default]
    None,
    /// SSCP-LU only: ACTLU answered.
    Activated,
    /// LU-LU only: BIND answered.
    Bound,
}

// -------------------------------------------------------------------- PIU

/// A parsed `TH(2) RH(3) RU(n)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piu<'a> {
    pub th: [u8; 2],
    pub rh: [u8; 3],
    pub ru: &'a [u8],
}

impl<'a> Piu<'a> {
    /// Five bytes of header, then whatever the RU is.
    pub fn parse(bytes: &'a [u8]) -> Option<Piu<'a>> {
        if bytes.len() < 5 {
            return None;
        }
        Some(Piu {
            th: [bytes[0], bytes[1]],
            rh: [bytes[2], bytes[3], bytes[4]],
            ru: &bytes[5..],
        })
    }

    /// `TH+1`, the LSID.
    pub fn lsid(&self) -> u8 {
        self.th[1]
    }
    pub fn expedited(&self) -> bool {
        self.th[0] == sna::TH_EXPEDITED
    }
    pub fn is_response(&self) -> bool {
        self.rh[0] & sna::RRI != 0
    }
    /// RQE: no positive response is owed.
    pub fn exception_response(&self) -> bool {
        self.rh[1] & sna::ERI != 0
    }
    pub fn is_session_control(&self) -> bool {
        sna::is_session_control(self.rh[0])
    }
    /// The request asks for a pacing response.
    pub fn pacing(&self) -> bool {
        self.rh[1] & sna::PI != 0
    }

    /// The isolated pacing response to this request, for one that owes no other response:
    /// the request's TH, RH `83 01 00` (a response, FMD, only in chain, the pacing indicator)
    /// and no RU.
    pub fn isolated_pacing_response(&self) -> Vec<u8> {
        vec![self.th[0], self.th[1], sna::RRI | 0x03, sna::PI, 0x00]
    }

    /// The +RSP to this request: **the request's own TH bytes 0–1, echoed** — a
    /// declared TH per flow would be wrong for any LSID but the declared one (a
    /// telnet-attached display's ACTLU arrives on LSID `0x41`).  The RH is the
    /// request's `RH0 | RRI` then [`RSP_RH_TAIL`] (SNA Formats GA27-3136 p.3), with the
    /// pacing indicator set when the request asked for a pacing response: the response
    /// carries it.
    pub fn positive_response(&self, ru: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(5 + ru.len());
        v.extend_from_slice(&self.th);
        v.push(self.rh[0] | sna::RRI);
        let tail = RSP_RH_TAIL.get();
        v.push(tail[0] | (self.rh[1] & sna::PI));
        v.push(tail[1]);
        v.extend_from_slice(ru);
        v
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(5 + self.ru.len());
        v.extend_from_slice(&self.th);
        v.extend_from_slice(&self.rh);
        v.extend_from_slice(self.ru);
        v
    }
}

// ----------------------------------------------------------- declarations

/// The RU of `+RSP(ACTLU)` for a display that is there to take RUs.  TWO checks
/// in the guest gate it: the response code `0x0d`, and an RU length `>= 6` with
/// `RU[0..5] == 0d 01 01 00 84` — a 3-byte echo is REJECTED and varies the
/// display off.  SA21-9247-06 2-23 gives the whole response: cold activation,
/// the FM and TS profiles, the largest SS RU (128 bytes), and at byte 5 the LU's
/// state -- bits 0-1 `10`, RUs allowed on the SS flow (a display station), bit 2
/// clear, the LU is able to process RUs.
pub const RSP_ACTLU_RU: Declared<[u8; 8]> = Declared::new(
    [0x0d, 0x01, 0x01, 0x00, 0x84, 0x80, 0x00, 0x00],
    "required — +RSP(ACTLU) RU bytes 0d 01 01 00 84, which the guest checks; byte 5 0x80, a display station able to process RUs (SA21-9247-06 2-23)",
);

/// `+RSP(ACTLU)` byte 5 for a printer able to process RUs: bits 0-1 `00`, RUs are not
/// allowed on the SS flow (SA21-9247-06 2-23).
pub const ACTLU_PRINTER: u8 = 0x00;

/// `+RSP(ACTLU)` byte 5 bit 2: the LU is UNABLE to process RUs (SA21-9247-06
/// 2-23) -- the answer for an LU no device is attached at.  The controller would
/// send LUSTAT `0001` when the LU became available; no device is attached while
/// the machine runs, so none is.
pub const ACTLU_LU_UNABLE: u8 = 0x20;

/// `RH1 RH2` of every +RSP we send.
pub const RSP_RH_TAIL: Declared<[u8; 2]> = Declared::new(
    [0x80, 0x00],
    "required — RH1 RH2 of a +RSP: RH1 bit 0x80 set, bits 0x21 clear (SNA Formats GA27-3136)",
);

/// The RH of a controller-originated data request (the AID framing): FMD
/// request, DR1I, CD.
pub const DATA_REQUEST_RH: Declared<[u8; 3]> = Declared::new(
    [0x03, 0x80, 0x20],
    "declared — the RH of a controller-originated data request: FMD, DR1, change direction",
);

/// `0x0aa3` activate's op-end status: the guest's activate response gates
/// `word [r31+0x34] == 0`, `(status>>24)&0xff == 1` and `(status>>16)&0xff == 0`.
///
/// **This controller does not answer `0x0aa3`** — see [`code::ACTIVATE`]: it
/// arrives on `IOP_CONTROL`, not on the workstation connection.  The value lives
/// here because it belongs to the twinax chain and whatever serves
/// `IOP_CONTROL` needs it; it is deliberately NOT in [`declarations`], which
/// lists only what THIS controller asserts.
pub const STATUS_ACTIVATE: Declared<u32> = Declared::new(
    0x0100_0000,
    "required — the guest's activate response gates category 1 / detail 0; answered by the IOP-control controller",
);

/// `0x0c0a` station up's op-end status.
///
/// It lands in the station-up reply as the completion notification's
/// **secondary return code** (`[reply+0x6c]`; the primary is `[reply+0x68]`,
/// the error qualifiers `+0x70`/`+0x74`, the assigned station id `+0x76`), and
/// the station-up handler wants both return codes **`0`**.  The default op-end
/// status `0x01000000` takes its error arm, which rejoins the success arm ~20
/// instructions later -- but not before it reports the code to the error log:
/// one B600FDC0 against the console's controller (secondary BADDD5C6, `LIC
/// program reported informational error`) at every station up, and likewise at
/// every station down.  With 0 the arm is not taken and nothing is logged; the
/// chain is otherwise the same.
pub const STATUS_STATION_UP: Declared<u32> = Declared::new(
    0x0000_0000,
    "required — the station-up reply's secondary return code; 0x01000000 takes an error arm that logs B600FDC0 against the controller before rejoining",
);

/// `0x0c0b` station down's op-end status: the station-down gate is the
/// station-up one, and so is its error log entry.
pub const STATUS_STATION_DOWN: Declared<u32> = Declared::new(
    0x0000_0000,
    "required — the station-down reply's secondary return code; 0x01000000 logs B600FDC0 as station up's does",
);

/// `0x0d10`'s op-end status — the one value that MUST NOT be `0x01000000`.
pub const STATUS_LD_WRITE: Declared<u32> = Declared::new(
    0x0000_0000,
    "required — the 0x0d10 op-end status; 0x01000000 sets the guest's output-in-progress latch and blocks the console",
);

/// The station id this controller assigns at `0x0c0a`.
///
/// The guest sends [`STATION_ID_UNASSIGNED`] and adopts whatever
/// `rec+0x1e..0x22` holds.  What a real 2746 assigns, whether it must be
/// non-zero, and the other 12 bytes of the 16-byte reply blob are not known.
pub const STATION_ID: Declared<u32> = Declared::new(
    1,
    "declared — the station id this controller assigns; the guest sends 0xffffffff (unassigned) and adopts the answer",
);

/// `[BASE+0x00]`: the inbound buffer's own total length.  The guest requires
/// `len <= halfword@BASE` and `len > 0x18`.
pub const BUFFER_TOTAL_LEN: Declared<u16> =
    Declared::new(0x1000, "declared — the inbound buffer's total length halfword");

/// `[BASE+0x18]`: type 1 REQUEST, form 2 (in-line, rounded advance), payload 12.
pub const BUFFER_REQUEST_DESC: Declared<[u8; 4]> = Declared::new(
    [0x30, 0x00, 0x00, 0x0c],
    "declared — type 1 REQUEST, form 2, 12 bytes; form 2 advances round_up(len+4, 8)",
);

/// `[BASE+0x28]` bytes 0–1: type 3 DATA-IN, form 2.
pub const BUFFER_DATA_IN_FLAGS: Declared<[u8; 2]> = Declared::new(
    [0x70, 0x00],
    "declared — type 3 DATA-IN, form 2",
);

/// `[BASE+0x1e]`: the command halfword the guest's receive dispatches on.
pub const INBOUND_COMMAND: Declared<u16> = Declared::new(
    0x4d10,
    "required — the command halfword the guest's receive accepts; 0x4d12 is refused",
);

/// `[BASE+0x26]`: the port index inside the inbound buffer's own record.
pub const BUFFER_PORT_INDEX: Declared<u16> = Declared::new(
    1,
    "declared — the port index inside the inbound buffer; port 1 is the populated one",
);

/// `[BASE+0x22..0x26]`: `[data+0x06..0x09]`, never read.
pub const BUFFER_UNDECODED_WORD: Declared<u32> = Declared::new(
    0,
    "declared zero — [data+0x06..0x09]; not decoded and never read",
);

/// `rec+0x09`: the bus-transport message class.
pub const RECORD_CLASS: Declared<u8> = Declared::new(
    0xc0,
    "required — the bus-transport message class the guest dispatches the record on",
);

/// `rec+0x0f` = `[msgdata+3]`: the server-opstart message type.
pub const RECORD_TYPE: Declared<u8> = Declared::new(
    0x81,
    "required — the server-opstart message type; types 0x20..0x29 complete no receive",
);

/// How long after a request's doorbell its answer is armed.
pub const TRIGGER_DELAY: Declared<u64> = Declared::new(
    4_000,
    "declared — guest steps from a request's doorbell to its answer",
);

/// The extra gap before a device-originated data request (the Save Screen
/// image, the retract's no-input record).
pub const SAVESCR_GAP: Declared<u64> = Declared::new(
    6_000,
    "declared — the extra gap before a device-originated data request",
);

/// How long after the controller notices an operator record it posts it.
pub const INPUT_DELAY: Declared<u64> = Declared::new(
    500,
    "declared — guest steps from noticing an operator record to posting it",
);

/// When the controller first looks at a display after a write arms its read
/// (390 us of guest time at 51.2 M instructions a second): the look that finds a
/// record typed ahead while the keyboard was locked and already waiting in the
/// display.  Every later look is [`INPUT_BACKSTOP`]'s.
///
/// Neither is the mechanism.  A record arriving is an EVENT: the console
/// transport wakes the bus at the next instruction when one arrives, hands it to
/// the display, and ticks the bus -- which ticks EVERY controller on it, due or
/// not -- so this controller takes the record on that same wake.
pub const INPUT_POLL: Declared<u64> = Declared::new(
    20_000,
    "declared — the first look at a display after a write arms its read; a record's arrival wakes the bus itself",
);

/// How often the controller looks again at a display whose read stays armed
/// after the first look ([`INPUT_POLL`]): **the backstop**, 20 ms of guest time
/// at 51.2 M instructions a second.  A record's arrival wakes the bus and is
/// taken on that wake, so the backstop only bounds the cost of a wake that went
/// missing -- latency, never a lost keystroke.  Rare on purpose: OS/400 idles
/// with a read armed at the console, and a look every [`INPUT_POLL`] woke the
/// host's idle machine about 2,560 times a second for nothing; at 20 ms it is
/// about 50.
///
/// Both looks are polls ([`Ioa::next_poll`]), not deadlines: the bus ticks the
/// controller at them, but a look owes the guest nothing, so a read armed for as
/// long as a sign-on screen stands does not keep the bus busy
/// ([`solstice_bus::SpdBus::busy`]) and the machine's idle throttle may nap.
pub const INPUT_BACKSTOP: Declared<u64> = Declared::new(
    1_024_000,
    "declared — the backstop look at a display whose read stays armed (20 ms); a record's arrival wakes the bus itself",
);

/// Every value this controller asserts rather than derives, with its source.
pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("WS_STATION_ID", format!("{}", STATION_ID.value()), STATION_ID.source),
        ("WS_STATUS_STATION_UP", format!("{:#010x}", STATUS_STATION_UP.value()), STATUS_STATION_UP.source),
        (
            "WS_STATUS_STATION_DOWN",
            format!("{:#010x}", STATUS_STATION_DOWN.value()),
            STATUS_STATION_DOWN.source,
        ),
        ("WS_STATUS_LD_WRITE", format!("{:#010x}", STATUS_LD_WRITE.value()), STATUS_LD_WRITE.source),
        ("WS_RSP_ACTLU_RU", hex(RSP_ACTLU_RU.get()), RSP_ACTLU_RU.source),
        ("WS_RSP_RH_TAIL", hex(RSP_RH_TAIL.get()), RSP_RH_TAIL.source),
        ("WS_DATA_REQUEST_RH", hex(DATA_REQUEST_RH.get()), DATA_REQUEST_RH.source),
        ("WS_BUFFER_TOTAL_LEN", format!("{:#06x}", BUFFER_TOTAL_LEN.value()), BUFFER_TOTAL_LEN.source),
        ("WS_BUFFER_REQUEST_DESC", hex(BUFFER_REQUEST_DESC.get()), BUFFER_REQUEST_DESC.source),
        ("WS_BUFFER_DATA_IN_FLAGS", hex(BUFFER_DATA_IN_FLAGS.get()), BUFFER_DATA_IN_FLAGS.source),
        ("WS_BUFFER_PORT_INDEX", format!("{}", BUFFER_PORT_INDEX.value()), BUFFER_PORT_INDEX.source),
        (
            "WS_BUFFER_UNDECODED_WORD",
            format!("{:#010x}", BUFFER_UNDECODED_WORD.value()),
            BUFFER_UNDECODED_WORD.source,
        ),
        ("WS_INBOUND_COMMAND", format!("{:#06x}", INBOUND_COMMAND.value()), INBOUND_COMMAND.source),
        ("WS_RECORD_CLASS", format!("{:#04x}", RECORD_CLASS.value()), RECORD_CLASS.source),
        ("WS_RECORD_TYPE", format!("{:#04x}", RECORD_TYPE.value()), RECORD_TYPE.source),
        ("WS_TRIGGER_DELAY", format!("{}", TRIGGER_DELAY.value()), TRIGGER_DELAY.source),
        ("WS_SAVESCR_GAP", format!("{}", SAVESCR_GAP.value()), SAVESCR_GAP.source),
        ("WS_INPUT_DELAY", format!("{}", INPUT_DELAY.value()), INPUT_DELAY.source),
        ("WS_INPUT_POLL", format!("{}", INPUT_POLL.value()), INPUT_POLL.source),
        ("WS_INPUT_BACKSTOP", format!("{}", INPUT_BACKSTOP.value()), INPUT_BACKSTOP.source),
    ]
}

// --------------------------------------------------- the inbound direction

/// Offsets inside an [`InboundRecord::msgdata`] (`msgdata+0` lands at `rec+0x0c`).
pub mod msgdata {
    /// `msgdata+0` = `rec+0x0c`: the message proper starts here.
    pub const HEAD: usize = 0;
    /// `msgdata+1..2` = `rec+0x0d..0x0e`: the buffer length `MLEN`.
    pub const MLEN: usize = 1;
    /// `msgdata+3` = `rec+0x0f`: the message type (`RECORD_TYPE`).  The bus
    /// writes it from `InboundRecord::mtype`; it is named here because it
    /// overlaps the message body.
    pub const TYPE: usize = 3;
    /// `msgdata+4` = `rec+0x10..0x13`: the POOL TOKEN `(page_idx << 12) | 0`.
    /// **The controller leaves this ZERO**; the bus fills it (see the module note).
    pub const POOL_TOKEN: usize = 4;
    /// `msgdata+8` = `rec+0x14..0x17`: the ROUTER KEY (the connection's LOCAL
    /// token from its IPCF open block, e.g. `0x1c003`).  **The controller leaves
    /// this ZERO**: the token never reaches a [`Command`], and the bus fills it.
    pub const ROUTER_KEY: usize = 8;
    /// The whole message the record carries.
    pub const LEN: usize = 12;
}

/// A composed `0x4d10` buffer the caller must place in guest storage, paired
/// with the [`InboundRecord`] [`Ioa::tick`] returned in the same order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundBuffer {
    /// `BASE+0x00 ..= BASE+MLEN`, ready to write at the pool page.
    pub bytes: Vec<u8>,
    /// The PIU inside it, for a trace and for a test.
    pub piu: Vec<u8>,
    /// Which port's station it came from.
    pub port: u16,
    /// Why this record exists, in words.
    pub why: String,
}

/// `round_up(n, 8)`, the descriptor walk's advance.
fn round_up8(n: usize) -> usize {
    (n + 7) & !7
}

/// `MLEN` for a PIU of `piu_len` bytes: `0x18 + round_up(12+4, 8) +
/// round_up(L+4, 8)` — `0x0050` for a 31-byte PIU.
pub fn buffer_len(piu_len: usize) -> usize {
    0x18 + round_up8(12 + 4) + round_up8(piu_len + 4)
}

/// Compose the whole `0x4d10` buffer: the length halfword, the type-1
/// REQUEST with its 12-byte record, then the type-3 DATA-IN carrying the PIU.
pub fn compose_buffer(piu: &[u8], port: u16) -> Vec<u8> {
    let total = buffer_len(piu.len());
    let mut b = vec![0u8; total];
    let l = piu.len() as u16;
    b[0x00..0x02].copy_from_slice(&BUFFER_TOTAL_LEN.value().to_be_bytes());
    // BASE+0x02..0x17 are skipped, not read.
    b[0x18..0x1c].copy_from_slice(BUFFER_REQUEST_DESC.get());
    b[0x1c..0x1e].copy_from_slice(&0x000cu16.to_be_bytes());
    b[0x1e..0x20].copy_from_slice(&INBOUND_COMMAND.value().to_be_bytes());
    b[0x20..0x22].copy_from_slice(&l.to_be_bytes());
    b[0x22..0x26].copy_from_slice(&BUFFER_UNDECODED_WORD.value().to_be_bytes());
    b[0x26..0x28].copy_from_slice(&port.to_be_bytes());
    b[0x28..0x2a].copy_from_slice(BUFFER_DATA_IN_FLAGS.get());
    b[0x2a..0x2c].copy_from_slice(&l.to_be_bytes());
    b[0x2c..0x2c + piu.len()].copy_from_slice(piu);
    b
}

/// The message of an inbound record: the header the controller owns, and the
/// two zero words it does not (see [`msgdata`]).
fn compose_msgdata(buffer_len: usize) -> Vec<u8> {
    let mut m = vec![0u8; msgdata::LEN];
    m[msgdata::HEAD] = 0x00;
    m[msgdata::MLEN..msgdata::MLEN + 2].copy_from_slice(&(buffer_len as u16).to_be_bytes());
    m[msgdata::TYPE] = RECORD_TYPE.value();
    m
}

// ------------------------------------------------------------- the station

/// One twinax device: the station it rides (the port the system names in its
/// `0x0c0a`, and the id THIS CONTROLLER assigned there -- shared by every
/// device on the station), its LU number, and the display it is.
pub struct Station {
    /// The station's own port, the one the system names in its `0x0c0a` (the
    /// low halfword of [`block::STATION_WORD`]) -- NOT a twinax cable port: every
    /// device rides this one station.
    pub station_port: u16,
    /// The LU number the system activates this device on (see [`LuKind`]): its
    /// SSCP-LU session is `0x40 | lu`, its LU-LU session `0xc0 | lu`.
    pub lu: u8,
    /// A retract's no-input record has returned the send direction and the host
    /// has not written since: its RH-only CD request in that window is redundant,
    /// answered with nothing rather than a second record.
    pub turn_returned: bool,
    /// `None` until a `0x0c0a` assigned one.
    pub id: Option<u32>,
    pub up: bool,
    /// The wire-visible form of the guest display's read-pending bit, and it lives
    /// HERE, not on the device.  The guest's bit is **sticky**: a write-read sets
    /// it and only the read's response or a retract clears it, so a
    /// definite-response status screen repainted mid-read — an install paints
    /// about ten a second — does NOT take the read away.  A [`Display`] is a pure
    /// function of the datastream it was handed and cannot know that, so
    /// [`Display::read_armed`] reports what the LAST WRITE asked for and is never
    /// the gate here.  Set by a write whose datastream ends in a read command;
    /// cleared when this controller delivers the record or answers a retract.  A
    /// record delivered while it is clear is dropped silently by the guest, so we
    /// never send one.
    pub read_armed: bool,
    /// What armed the read: the record knows which write it answers.
    pub armed_by: Option<ReadKind>,
    /// The host's last write handed this device the send direction (CD) and armed no read,
    /// and nothing has handed it back.  Under half-duplex flip-flop (SC30-3112 ch. 5, HDX-FF)
    /// the station holds the direction until it sends a request with CD, read or no read, so a
    /// retract that finds no read outstanding still owes the host the direction.
    pub holds_direction: bool,
    /// THE PENDING AID (SA21-9247-06 2-119).  An aid
    /// key pressed with the keyboard unlocked and NO read queued is not
    /// refused by a 5250: *"the aid code either goes immediately to the host
    /// system if a read command is pending, or is kept pending until the
    /// controller receives a Read command"*.  One at a time — pressing the key
    /// locks the keyboard, so a second cannot be generated until the host
    /// unlocks it.  Cleared by the commands the manual names, never by time:
    /// [`WorkstationIoa::clears_pending_aid`].
    pending_aid: Option<Inbound>,
    /// THE KEYBOARD LOCK (SA21-9247-06).  2-119: an aid
    /// key is *"not operational when the keyboard is locked"*, and when it IS
    /// operational, pressing it **locks** the keyboard.  2-40 note 2: only a
    /// Write To Display with CC2 bit 4 (`0x08`) unlocks it.  2-39: CC1 bits 0-2
    /// lock it for every value but `000`.
    ///
    /// Observed, not enforced unless `kbd_lock_enforce` -- see that field.
    pub kbd_locked: bool,
    /// The step the keyboard was locked at, for the narration.
    pub kbd_locked_at: u64,
    /// THE SYSTEM REQUEST STATE (SA21-9247-06 2-127): the
    /// operator pressed Sys Req and the station holds the error line open for a
    /// message.  The connection and the SS-LU LSID the message will go out on.
    sysreq: Option<(u32, u8)>,
    /// The last [`RECENT_WRITES`] datastream writes the display took, oldest
    /// first: a rejection from the console's terminal names the one it answers
    /// by its step.  A session's writes are forgotten when the session ends.
    writes: VecDeque<LastWrite>,
    display: Option<Box<dyn Display>>,
    /// The device is a printer: its writes are SCS print data, answered as they ask and
    /// handed to the machine whole (`ConsoleEvent::Write`, kind `Print`); it has no display,
    /// no read and no keyboard.
    pub printer: bool,
}

/// How many of a station's writes it keeps for a rejection to name: the link
/// can have sent a client a later write before that client's rejection of an
/// earlier one arrives.
const RECENT_WRITES: usize = 8;

/// A write the station took, kept so the terminal can still reject it: the
/// negative response is built from the request's own TH, RH and RU head.
#[derive(Debug, Clone)]
struct LastWrite {
    conn: u32,
    th: [u8; 2],
    rh: [u8; 3],
    /// The first three bytes of the request RU, which a negative response
    /// carries after the sense data (SNA Formats GA27-3136).
    ru_head: Vec<u8>,
    step: u64,
    /// It asked for a definite response and was answered with a +RSP: a
    /// rejection of it can no longer be told to the host, since a -RSP now
    /// would be a second response to one request.
    answered: bool,
    /// A negative response has gone for it: a second rejection (a second
    /// client attached to the same station) answers nothing.
    rejected: bool,
}

impl LastWrite {
    /// The -RSP to this write (SNA Formats GA27-3136): the request's TH echoed;
    /// RH0 the request's category and format bits with RRI, SDI and
    /// only-in-chain; RH1 the request's DR1/DR2 echoed with RTI (negative); RU
    /// the sense data, then up to three bytes of the request RU.
    fn negative_response(&self, sense: &[u8; 4]) -> Vec<u8> {
        let mut piu = vec![self.th[0], self.th[1]];
        piu.push(sna::RRI | (self.rh[0] & 0x68) | sna::SDI | sna::BCI | sna::ECI);
        piu.push((self.rh[1] & 0xa0) | sna::RTI);
        piu.push(0x00);
        piu.extend_from_slice(sense);
        piu.extend_from_slice(&self.ru_head);
        piu
    }
}

impl Station {
    pub fn new(port: u16) -> Station {
        Station::device(port, 0)
    }
    /// The device with LU number `lu` on the station on `port`.
    pub fn device(port: u16, lu: u8) -> Station {
        Station { station_port: port, lu, turn_returned: false, id: None, up: false, read_armed: false,
                  armed_by: None, holds_direction: false, pending_aid: None, kbd_locked: false, kbd_locked_at: 0,
                  sysreq: None, writes: VecDeque::new(), display: None, printer: false }
    }
    /// Is the station in the system request state (its error line open for a
    /// message)?
    pub fn in_system_request(&self) -> bool {
        self.sysreq.is_some()
    }

    pub fn describe(&self) -> String {
        format!(
            "station port {} LU {} (station id {}, {}, {})",
            self.station_port,
            self.lu,
            self.id.map(|i| i.to_string()).unwrap_or_else(|| "unassigned".into()),
            if self.up { "up" } else { "down" },
            if self.printer {
                "a printer".into()
            } else {
                self.display.as_ref().map(|d| d.describe()).unwrap_or_else(|| "no display".into())
            },
        )
    }
}

// ------------------------------------------------------------ the pending queue

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pending {
    due: u64,
    piu: Vec<u8>,
    port: u16,
    /// The IPCF connection this response belongs to.  The BUS turns it into the
    /// record's router key: the key is the connection's LOCAL token from its open
    /// block, which only the bus's connection table holds.  A re-activation runs
    /// on a NEW connection, so it is per response, not per controller.
    conn: u32,
    why: String,
    /// The PIU carries what an operator typed: narrated by its header and its length, never
    /// its bytes.
    typed: bool,
}

// ------------------------------------------------------------- the controller

/// What the station sends back after the +RSP to a retract — the one exchange
/// whose hardware behaviour is inferred rather than known.  Default
/// [`RetractAnswer::Null`]; see there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RetractAnswer {
    /// The no-input record `01 01 00` as a normal-flow data request with CD
    /// (inferred; DST paints its next screen on it).  Never checked against a
    /// real controller.
    Record,
    /// Nothing after the +RSP: the direction is never handed back.
    None,
    /// An RH-only normal-flow request with CD and no RU — the mirror of the
    /// host's own `3c c0 03 90 20`: the SNA way to yield the
    /// direction with nothing to send (SC30-3112 ch. 5, HDX-FF).
    ///
    /// THE DEFAULT, with `rh_only_arms` on beside it -- the PAIR is what works,
    /// neither alone.  The OS/400 installer's cancel-invite accepts a direction
    /// handed back with no record where a record raises an MI exception;
    /// `rh_only_arms` is what gives the SECOND retract a read to answer for, and
    /// a bare `+RSP` to that one is answered later with a station-down.
    #[default]
    Null,
}

impl RetractAnswer {
    /// Parse the retract-answer policy's value; anything unknown is the default,
    /// and says so (the complaint goes into the controller's `unexplained`, never
    /// into silence).
    pub fn parse(value: &str) -> (RetractAnswer, Option<String>) {
        match value.trim() {
            "" | "null" => (RetractAnswer::Null, None),
            "none" => (RetractAnswer::None, None),
            "record" => (RetractAnswer::Record, None),
            other => (
                RetractAnswer::Null,
                Some(format!("retract answer {other:?} is not record|none|null: taking null")),
            ),
        }
    }
}

/// What the controller did with an operator record
/// ([`WorkstationIoa::push_input`]).  Not a bool: a refusal has a REASON, and
/// the transport says it out loud rather than counting a keystroke as
/// delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputOutcome {
    /// Queued at the station; it answers the read that is armed now.
    Accepted,
    /// The keyboard is locked: an aid is already pending at the station, or the
    /// keyboard lock is enforced and the modelled keyboard is locked with nothing
    /// armed (SA21-9247-06 2-119: *"these keys are not operational when the
    /// keyboard is locked"*).  Refused, not held.
    KeyboardLocked,
    /// No station on that port, or no display attached to it.
    NoStation,
    /// No read is queued, so the aid is KEPT PENDING at the station until one
    /// arrives — SA21-9247-06 2-119.  Not delivered yet, and not refused.
    HeldPendingAid,
    /// The station was in the system request state and this was Enter: the
    /// keyed text went to the host on the SS-LU flow, and the error line is back.
    SystemRequestSent,
    /// The station was in the system request state and this was some other
    /// key: the state is ended and nothing is sent — SA21-9247-06 2-127 names
    /// only Enter/Rec Adv as the key that sends the message.
    SystemRequestCancelled,
}

impl InputOutcome {
    /// The one word the transport logs, and the sentence behind it.
    pub fn why(&self) -> &'static str {
        match self {
            InputOutcome::Accepted => "accepted: queued for the armed read",
            InputOutcome::KeyboardLocked => {
                "keyboard locked: an aid is already pending at the station, or the keyboard lock is \
                 enforced and the modelled keyboard is locked with nothing armed -- SA21-9247-06 \
                 2-119, \"these keys are not operational when the keyboard is locked\".  The \
                 controller's own WS| line in the trace says which, and since when"
            }
            InputOutcome::NoStation => "no station: nothing on that port has a display",
            InputOutcome::HeldPendingAid => {
                "no Read command is queued, so the aid is kept pending at the station \
                 until one arrives (SA21-9247-06 2-119).  A Clear Unit, a Clear Format Table \
                 or a Write To Display that unlocks the keyboard (CC2 0x08) clears it first, \
                 which is the manual's rule and is narrated when it happens"
            }
            InputOutcome::SystemRequestSent => {
                "the system request message went to the host on the SS-LU flow, and the \
                 error line is restored (SA21-9247-06 2-127)"
            }
            InputOutcome::SystemRequestCancelled => {
                "the system request state is ended with nothing sent: only Enter sends the \
                 message (SA21-9247-06 2-127), so this key is not forwarded"
            }
        }
    }
}

/// A key a 5250 acts on WITHOUT an aid record — the transport names it, the
/// controller decides what it means on the wire (a TN5250 client sends each as a
/// GDS header with no data, told apart only by its flags, `0x0400` SysRq and
/// `0x4000` Attn).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKey {
    /// Sys Req: the station enters the system request state (SA21-9247-06 2-127).
    SysReq,
    /// Attn: the controller sends the host a Signal (SA21-9247-06 2-33).
    Attn,
}

/// What the controller did with a [`HostKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyOutcome {
    /// Attn: the Signal is queued on the LU-LU expedited flow.
    SignalQueued,
    /// Sys Req: the error line is open for a message.  The display changed with
    /// no host write, so the client has to be repainted (`ConsoleEvent::Repaint`).
    SystemRequestLine,
    /// The key is not operational now, and why.
    Refused(String),
    /// No station on that port, or no display attached to it.
    NoStation,
}

impl KeyOutcome {
    /// The one word the transport keys on, and the sentence behind it.
    pub fn describe(&self) -> String {
        match self {
            KeyOutcome::SignalQueued => "signal -- the Attn key's Signal (c9 00010001) is queued \
                on the LU-LU expedited flow (SA21-9247-06 2-33)"
                .into(),
            KeyOutcome::SystemRequestLine => "sysreq -- the station is in the system request \
                state: key a message on the error line and press Enter (SA21-9247-06 2-127)"
                .into(),
            KeyOutcome::Refused(why) => format!("refused -- {why}"),
            KeyOutcome::NoStation => "refused -- no station: nothing on that port has a display".into(),
        }
    }
}

/// What the controller did with a rejection from the console's terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NegativeOutcome {
    /// The negative response is queued for the host: the PIU.
    Sent(Vec<u8>),
    /// Nothing went to the host, and why.
    Refused(String),
    /// No station on that port, or no display attached to it.
    NoStation,
}

impl NegativeOutcome {
    /// The one word the transport keys on, and the sentence behind it.
    pub fn describe(&self) -> String {
        match self {
            NegativeOutcome::Sent(piu) => format!("sent -- the negative response {} is queued for the host", hex(piu)),
            NegativeOutcome::Refused(why) => format!("refused -- {why}"),
            NegativeOutcome::NoStation => "refused -- no station: nothing on that port has a display".into(),
        }
    }
}

/// An FMD chain being assembled: the first element's TH and RH, and the RUs so
/// far.
struct Chain {
    /// The port of the station its elements' entries quote; the LSID's LU
    /// number names the device on it.
    port: u16,
    th: [u8; 2],
    first_rh: [u8; 3],
    ru: Vec<u8>,
    elements: usize,
    began: u64,
}

/// One entry of a `0x0d10` block (see [`block`]).
struct LdEntry {
    data_out_len: usize,
    station_id: u32,
}

/// The 2746: a station table by port, a session table by (connection, LSID),
/// and a queue of records it owes the host.
#[derive(Default)]
pub struct WorkstationIoa {
    /// What follows the +RSP to a retract.
    retract_answer: RetractAnswer,
    /// Model the 5250 keyboard lock (SA21-9247-06 2-119/2-39/2-40) and REFUSE a
    /// record that arrives while it says the keyboard is locked.
    ///
    /// **Default off.**  The lock is inferred from the Write To Display control
    /// bytes this controller sees, and a coalesced status repaint carries only the
    /// LAST write's control bytes, so the model can say "locked" when the display
    /// was unlocked.  It is built and COUNTED (`kbd_lock_would_refuse`), and
    /// enforcing it is a choice.
    kbd_lock_enforce: bool,
    /// Records that arrived while the model says the keyboard was locked.  With
    /// `kbd_lock_enforce` off they are still delivered; this is the count that
    /// decides whether enforcing can go on.
    pub kbd_lock_would_refuse: u64,
    /// Writes answered with a negative response, `(the display rejected, a client
    /// rejected)`.  A rejection does not stop a run (a real station rejects and the
    /// host decides what follows), so the run-end report prints this count.
    rejections: (u64, u64),
    /// An RH-only FMD request with CD is treated as the host's invite — it ARMS
    /// the station's read (an operator record may answer it, a retract of it gets
    /// the retract answer) instead of being answered with an immediate no-input
    /// record.  DEFAULT ON: it is half of the pair (with [`RetractAnswer::Null`])
    /// that lets an OS/400 licensed-program install through, and the half that
    /// matters is the SECOND retract, which without this has no read outstanding
    /// and gets a bare `+RSP` whatever `retract_answer` says.
    rh_only_arms: bool,
    /// The connection the command being handled arrived on (see `Pending::conn`).
    current_conn: u32,
    stations: Vec<Station>,
    /// The next id to assign.  Starts at [`STATION_ID`].
    next_id: Option<u32>,
    /// One table per IPCF connection, per LSID.  A new connection gets a fresh
    /// table, which is the re-activation case.
    sessions: BTreeMap<(u32, u8), LuState>,
    /// A normal-flow FMD chain that has begun and not ended, per (connection,
    /// LSID): its elements' RUs are held here and the datastream goes to the
    /// display whole, when the last element arrives.
    chains: BTreeMap<(u32, u8), Chain>,
    queue: Vec<Pending>,
    buffers: Vec<InboundBuffer>,
    /// The next look at the displays whose read is armed ([`INPUT_POLL`], then
    /// [`INPUT_BACKSTOP`]): a poll ([`Ioa::next_poll`]), not work the bus owes.
    poll: Option<u64>,
    /// Requests we answered whose meaning is not fully decoded, and other
    /// things worth saying out loud.  Reported, never silently forgotten.
    unexplained: Vec<String>,
    /// Lines for the trace and console events, drained through [`Ioa::drain_notes`].
    notes: Notes,
    /// The host's +RSPs to our own data requests: consumed, counted.
    consumed_responses: usize,
    /// The last step this controller was told about (a command's `cmd.step`, a
    /// tick's `step`).  Narration only: [`WorkstationIoa::push_input`] is
    /// called from the console transport, which carries no step of its own.
    last_step: u64,
}

impl WorkstationIoa {
    /// A controller at the PRODUCT DEFAULTS: retract answer `Null` with `rh_only_arms` on
    /// beside it.  Used by the crate's own tests; a run goes through
    /// [`WorkstationIoa::with_policy`].
    pub fn new() -> WorkstationIoa {
        WorkstationIoa::with_policy("", true)
    }

    /// A controller with the RUN's policies, handed in as typed
    /// arguments.  Both are narrated into the trace either way, so a log without them
    /// is not evidence.
    pub fn with_policy(retract_answer: &str, rh_only_arms: bool) -> WorkstationIoa {
        let (retract_answer, complaint) = RetractAnswer::parse(retract_answer);
        let mut ws = WorkstationIoa { retract_answer, rh_only_arms, ..WorkstationIoa::default() };
        ws.notes.push(format!(
            "WS| policy: retract answer = {retract_answer:?}, RH-only CD arms the read = {rh_only_arms}"
        ));
        if let Some(c) = complaint {
            ws.unexplained.push(c);
        }
        ws
    }

    /// Choose the retract answer explicitly (tests).
    pub fn with_retract_answer(mut self, answer: RetractAnswer) -> WorkstationIoa {
        self.retract_answer = answer;
        self
    }

    /// Choose whether an RH-only CD request arms the read (tests).
    pub fn with_rh_only_arms(mut self, arms: bool) -> WorkstationIoa {
        self.rh_only_arms = arms;
        self
    }

    /// Choose whether the modelled keyboard lock REFUSES records.
    pub fn with_kbd_lock(mut self, enforce: bool) -> WorkstationIoa {
        self.kbd_lock_enforce = enforce;
        self
    }

    /// What the keyboard-lock model has seen: `(locked now on port 1, records that
    /// arrived locked)`.
    pub fn kbd_lock_state(&self) -> (bool, u64) {
        (self.stations.first().map(|s| s.kbd_locked).unwrap_or(false), self.kbd_lock_would_refuse)
    }

    /// The writes answered with a negative response: `(rejected by the display, rejected
    /// by a client)`.  A rejection a client sent that the controller refused to pass on
    /// (`NegativeOutcome::Refused`) is not counted: nothing went to the host.
    pub fn rejections(&self) -> (u64, u64) {
        self.rejections
    }

    /// The keyboard effects of one outbound datastream, in CHAIN ORDER
    /// (SA21-9247-06 2-39/2-40): a Clear Unit or Clear Unit Alternate LOCKS (2-9: "The
    /// keyboard locks"); a Write To Display whose CC1 bits 0-2 are not `000` LOCKS; one whose
    /// CC2 has bit 4 (`0x08`) UNLOCKS.  The last one in
    /// the chain wins, which is what "byte 1 is always processed first" and the
    /// order of the orders mean.
    ///
    /// The commands are the datastream's as the station reads it
    /// (`solstice_devices::datastream`): a `04` inside an order -- an address in row 4, a
    /// length, a control byte -- is no command.
    fn keyboard_effect(ds: &[u8]) -> Option<bool> {
        let mut state: Option<bool> = None;
        for (code, control, fields) in datastream::commands(ds) {
            match code {
                0x40 | 0x20 => state = Some(true),
                // A Write Text Screen (SC30-3533-04 Table 15-59) locks the keyboard with
                // F2 `20` and unlocks it with F3 bit 4 (`08`).
                0xf3 => {
                    for f in fields {
                        if f.len() >= 8 && f[2] == solstice_devices::text::CLASS && f[3] == solstice_devices::text::sf::WRITE_TEXT {
                            if f[6] & 0x20 != 0 {
                                state = Some(true);
                            }
                            if f[7] & 0x08 != 0 {
                                state = Some(false);
                            }
                        }
                    }
                }
                0x11 if control.len() == 2 => {
                    if control[0] & 0xE0 != 0 {
                        state = Some(true);
                    }
                    if control[1] & 0x08 != 0 {
                        state = Some(false);
                    }
                }
                _ => {}
            }
        }
        state
    }

    /// The policies in force, for a test or a report.
    pub fn policies(&self) -> (RetractAnswer, bool) {
        (self.retract_answer, self.rh_only_arms)
    }

    /// Attach a station on `port`.  Only port 1 has ever existed.
    pub fn with_station(mut self, port: u16) -> WorkstationIoa {
        self.stations.push(Station::new(port));
        self
    }

    /// Attach a display to the station on `port` as its LU 0, the console.
    pub fn with_display(self, port: u16, display: Box<dyn Display>) -> WorkstationIoa {
        self.with_device(port, 0, display)
    }

    /// Attach a display as the device with LU number `lu` on the station on
    /// `port`.  Code against the TRAIT: the controller never learns what the
    /// device is beyond `describe()`.
    pub fn with_device(mut self, port: u16, lu: u8, display: Box<dyn Display>) -> WorkstationIoa {
        if let Some(s) = self.stations.iter_mut().find(|s| s.station_port == port && s.lu == lu) {
            s.display = Some(display);
        } else {
            let mut s = Station::device(port, lu);
            s.display = Some(display);
            self.stations.push(s);
        }
        self
    }

    /// Turn Text Assist on or off for the display with LU number `lu` on the station on
    /// `port` ([`Display::set_text_assist`]).  `false` when there is no such display.
    pub fn set_text_assist(&mut self, port: u16, lu: u8, on: bool) -> bool {
        match self.device_at(port, lu).and_then(|ix| self.stations[ix].display.as_mut()) {
            Some(d) => {
                d.set_text_assist(on);
                true
            }
            None => false,
        }
    }

    /// Attach a printer as the device with LU number `lu` on the station on `port`.
    pub fn with_printer(mut self, port: u16, lu: u8) -> WorkstationIoa {
        let mut s = Station::device(port, lu);
        s.printer = true;
        self.stations.retain(|x| !(x.station_port == port && x.lu == lu));
        self.stations.push(s);
        self
    }

    /// Hand an operator record to the station on `port`.  The controller frames
    /// it, pairs it with the read it answers and posts it at a tick boundary;
    /// the transport that produced it (a TN5250 client, a scenario) knows none
    /// of that.
    ///
    /// THE PENDING AID (SA21-9247-06 2-119).  A record is bound to the READ THAT
    /// ARMED IT.  With no read armed, an aid key pressed with the keyboard
    /// unlocked locks it and *"the aid code either goes immediately to the host
    /// system if a read command is pending, or is kept pending until the
    /// controller receives a Read command; when this happens, the aid code is
    /// sent to the host system in the normal FM LU-LU flow"*.  The Read is the
    /// thing that queues (2-5), not the keystroke.
    ///
    /// So the record is HELD at the station and delivered when a read arms.
    /// What bounds the hold is the manual's own clearing rules — a Clear Unit, a
    /// Clear Format Table, or a Write To Display that unlocks the keyboard —
    /// **never a timeout**; a retracted read still discards
    /// ([`WorkstationIoa::discard_input`]).
    ///
    /// Two records cannot pile up: pressing an aid key locks the keyboard, so
    /// while one is pending the next is refused.
    pub fn push_input(&mut self, port: u16, record: Inbound) -> InputOutcome {
        self.push_input_to(port, 0, record)
    }

    /// [`push_input`](WorkstationIoa::push_input) for the device with LU number
    /// `lu` on the station on `port`.
    pub fn push_input_to(&mut self, port: u16, lu: u8, record: Inbound) -> InputOutcome {
        let step = self.last_step;
        let Some(ix) = self.device_at(port, lu) else {
            return InputOutcome::NoStation;
        };
        if self.stations[ix].display.is_none() {
            return InputOutcome::NoStation;
        }
        //  The system request state owns the keyboard (SA21-9247-06 2-127): the record is
        //  the operator's message, not an answer to any read, so no lock or read gates it.
        if self.stations[ix].sysreq.is_some() {
            return self.system_request_input(ix, record);
        }
        //  SA21-9247-06 2-119: "These keys are not operational when the keyboard is
        //  locked".  Modelled always, enforced only when `kbd_lock_enforce` is on -- the
        //  count says whether enforcing is safe.
        if self.stations[ix].kbd_locked {
            self.kbd_lock_would_refuse += 1;
            let at = self.stations[ix].kbd_locked_at;
            //  A read being ARMED is the host asking for input, whatever the control
            //  bytes last said, and OS/400 arms one WITHOUT the unlock bit: the "Delete
            //  Licensed Programs" panel is `04 40 | 04 11 00 00` -- Clear Unit, then a
            //  Write To Display whose CC2 is ZERO -- and it ends in a read.  So the lock
            //  NEVER overrides an armed read; it can only speak where nothing is armed.
            if self.kbd_lock_enforce && !self.stations[ix].read_armed {
                self.notes.push(format!(
                    "WS| step {step} operator record {} offered to port {port}: REFUSED, the \
                     modelled keyboard has been LOCKED since step {at} and an aid key is not \
                     operational then (SA21-9247-06 2-119; lock enforced)",
                    shown(&record)
                ));
                return InputOutcome::KeyboardLocked;
            }
            self.notes.push(format!(
                "WS| step {step} operator record {} offered to port {port}: the modelled \
                 keyboard has been LOCKED since step {at}, so SA21-9247-06 2-119 says this key \
                 is not operational -- DELIVERED ANYWAY, the lock is not enforced (this is the \
                 count that says whether it can be)",
                shown(&record)
            ));
        }
        if !self.stations[ix].read_armed {
            if self.stations[ix].pending_aid.is_some() {
                self.notes.push(format!(
                    "WS| step {step} operator record {} offered to port {port}: REFUSED, an aid \
                     is already pending and the keyboard is locked until the host unlocks it \
                     (SA21-9247-06 2-119: the keys are not operational when the keyboard is \
                     locked)",
                    shown(&record)
                ));
                return InputOutcome::KeyboardLocked;
            }
            self.notes.push(format!(
                "WS| step {step} operator record {} offered to port {port} with NO read queued: \
                 KEPT PENDING at the station until one arrives (SA21-9247-06 2-119)",
                shown(&record)
            ));
            self.stations[ix].pending_aid = Some(record);
            self.lock_keyboard(ix, step, "the aid was kept pending");
            return InputOutcome::HeldPendingAid;
        }
        self.stations[ix].display.as_mut().expect("checked above").push_input(record);
        self.lock_keyboard(ix, step, "the record was queued for the armed read");
        InputOutcome::Accepted
    }

    /// The console's terminal REJECTED a write it was sent: a TN5250 client's
    /// record with the GDS ERR flag (RFC 1205), `sense` its four-byte negative
    /// response code, `write` the step of the write the transport last relayed
    /// to that client (None: the station's last write).
    ///
    /// A real controller carries a station's rejection to the host as an SNA
    /// negative response (SA21-9247-06 names the sense code with each command),
    /// and the host decides what follows.  Without it a write the terminal
    /// could not apply is one the system thinks was applied -- and one that
    /// handed the station the direction (CD) waits for an answer forever.  The
    /// rejection names no write, so the transport names the one it relayed; the
    /// controller answers only an exception-response write it still holds,
    /// once.  A definite-response write has had its +RSP already.
    pub fn push_negative(&mut self, port: u16, sense: [u8; 4], write: Option<u64>) -> NegativeOutcome {
        self.push_negative_to(port, 0, sense, write)
    }

    /// The same, from the device with LU number `lu` on the station on `port`:
    /// each device's writes are its own, so a rejection names the one it came from.
    pub fn push_negative_to(&mut self, port: u16, lu: u8, sense: [u8; 4], write: Option<u64>) -> NegativeOutcome {
        let step = self.last_step;
        let Some(ix) = self.device_at(port, lu) else {
            return NegativeOutcome::NoStation;
        };
        if self.stations[ix].display.is_none() {
            return NegativeOutcome::NoStation;
        }
        let refuse = |ws: &mut Self, why: String| {
            ws.notes.push(format!(
                "WS| step {step} port {port}: the terminal REJECTED a write with sense {} -- nothing \
                 goes to the host: {why}",
                hex(&sense)
            ));
            NegativeOutcome::Refused(why)
        };
        let writes = &self.stations[ix].writes;
        let found = match write {
            Some(n) => writes.iter().rposition(|w| w.step == n),
            None => writes.len().checked_sub(1),
        };
        let Some(at) = found else {
            let why = match write {
                Some(n) => format!(
                    "the station holds no write of step {n} (it keeps its last {RECENT_WRITES}, and \
                     forgets a session's when the session ends)"
                ),
                None => "the station holds no write for it to reject".into(),
            };
            return refuse(self, why);
        };
        let later = writes.len() - 1 - at;
        let w = writes[at].clone();
        if w.answered {
            return refuse(
                self,
                format!(
                    "the write of step {} asked for a definite response and was answered with a \
                     +RSP; a -RSP now would be a second response to one request",
                    w.step
                ),
            );
        }
        if w.rejected {
            return refuse(
                self,
                format!("the write of step {} has already been answered with a negative response", w.step),
            );
        }
        if self.session(w.conn, w.th[1]) != LuState::Bound {
            return refuse(
                self,
                format!(
                    "the session the write of step {} came on (connection {} LSID {:#04x}) is no \
                     longer bound",
                    w.step, w.conn, w.th[1]
                ),
            );
        }
        let piu = w.negative_response(&sense);
        self.stations[ix].writes[at].rejected = true;
        self.rejections.1 += 1;
        self.notes.push(format!(
            "WS| step {step} port {port}: the terminal REJECTED the write of step {} (RH {}, RU {} ...) \
             with sense {}{} -- the negative response {} goes to the host on connection {} LSID {:#04x}",
            w.step,
            hex(&w.rh),
            hex(&w.ru_head),
            hex(&sense),
            if later > 0 { format!(" ({later} later write(s) have followed it)") } else { String::new() },
            hex(&piu),
            w.conn,
            w.th[1]
        ));
        self.queue_piu_on(
            w.conn,
            step + INPUT_DELAY.value(),
            piu.clone(),
            port,
            format!("-RSP sense {} for the write of step {}, from the terminal", hex(&sense), w.step),
        );
        NegativeOutcome::Sent(piu)
    }

    /// Keep a write the station took, for a rejection to name.
    fn remember_write(&mut self, station: usize, write: LastWrite) {
        let writes = &mut self.stations[station].writes;
        if writes.len() == RECENT_WRITES {
            writes.pop_front();
        }
        writes.push_back(write);
    }

    /// A session ended: the writes it carried can no longer be rejected (a
    /// re-BIND on the same connection is a new session, and must not answer
    /// the old one's writes).
    fn forget_writes(&mut self, conn: u32, lsid: Option<u8>) {
        for st in &mut self.stations {
            st.writes.retain(|w| w.conn != conn || lsid.is_some_and(|l| w.th[1] != l));
        }
    }

    /// A key with no aid record: Sys Req or Attn.
    ///
    /// **Attn** (SA21-9247-06 2-33, 1-25): the controller sends the host a Signal
    /// `c9 00010001` on the LU-LU expedited flow, definite response, and the host
    /// answers `+RSP` (which [`WorkstationIoa::dispatch`] consumes and narrates).
    /// 1-25: *"the keyboard can either be locked or unlocked"* -- so no lock, no
    /// armed read and no pending aid gates it; only a bound LU-LU session, because
    /// the Signal is an LU-LU request.
    ///
    /// **Sys Req** (SA21-9247-06 2-127): the station enters the system request
    /// state -- the display opens its error line for a message -- and the message
    /// goes out when the operator presses Enter
    /// ([`WorkstationIoa::system_request_input`]).  *"The key is operational when the
    /// keyboard is in the locked or unlocked state"*; it needs an ACTIVATED SS-LU
    /// session to send on (*"If the LU had not been activated ... an operator error
    /// of 004X, 005X, or 0099 is posted"*).
    pub fn push_key(&mut self, port: u16, key: HostKey) -> KeyOutcome {
        self.push_key_to(port, 0, key)
    }

    /// [`push_key`](WorkstationIoa::push_key) for the device with LU number `lu`
    /// on the station on `port`.
    pub fn push_key_to(&mut self, port: u16, lu: u8, key: HostKey) -> KeyOutcome {
        let step = self.last_step;
        let Some(ix) = self.device_at(port, lu) else {
            return KeyOutcome::NoStation;
        };
        if self.stations[ix].display.is_none() {
            return KeyOutcome::NoStation;
        }
        if !self.stations[ix].up {
            return self.key_refused(step, port, key, "the station is not up".into());
        }
        match key {
            HostKey::Attn => {
                let Some((conn, lsid)) = self.bound_session(lu) else {
                    return self.key_refused(
                        step,
                        port,
                        key,
                        "no LU-LU session is bound, and the Attn key's Signal is an LU-LU request \
                         (SA21-9247-06 2-33): before a session the key is an operator error (1-21)"
                            .into(),
                    );
                };
                let mut piu = vec![sna::TH_EXPEDITED, lsid];
                piu.extend_from_slice(&sna::SIGNAL_RH);
                piu.extend_from_slice(&sna::ATTN_SIGNAL);
                self.notes.push(format!(
                    "WS| step {step} port {port}: the operator pressed ATTN -- the Signal {} \
                     (request to send, SA21-9247-06 2-33) goes to the host on the LU-LU expedited \
                     flow, LSID {lsid:#04x}",
                    hex(&piu)
                ));
                self.queue_piu_on(
                    conn,
                    step + INPUT_DELAY.value(),
                    piu,
                    port,
                    "the Attn key's Signal (c9 00010001), SA21-9247-06 2-33".into(),
                );
                KeyOutcome::SignalQueued
            }
            HostKey::SysReq => {
                if self.stations[ix].sysreq.is_some() {
                    return self.key_refused(
                        step,
                        port,
                        key,
                        "the station is already in the system request state".into(),
                    );
                }
                let Some((conn, lsid)) = self.sscp_session(lu) else {
                    return self.key_refused(
                        step,
                        port,
                        key,
                        "no SS-LU session is activated, so there is nothing to send a system \
                         request message on (SA21-9247-06 2-127: operator error 004X/005X/0099)"
                            .into(),
                    );
                };
                let opened = self.stations[ix].display.as_mut().map(|d| d.begin_system_request());
                if opened != Some(true) {
                    return self.key_refused(
                        step,
                        port,
                        key,
                        "the display has no system request state to enter".into(),
                    );
                }
                self.stations[ix].sysreq = Some((conn, lsid));
                let line = self.stations[ix].display.as_ref().map(|d| d.error_line()).unwrap_or(24);
                self.notes.push(format!(
                    "WS| step {step} port {port}: the operator pressed SYS REQ -- the station is in \
                     the system request state, the error line (row {line}) is saved and open \
                     for a message; Enter sends it on the SS-LU flow, LSID {lsid:#04x} \
                     (SA21-9247-06 2-127)"
                ));
                self.repaint(step, ix, "the system request line opened");
                KeyOutcome::SystemRequestLine
            }
        }
    }

    fn key_refused(&mut self, step: u64, port: u16, key: HostKey, why: String) -> KeyOutcome {
        self.notes.push(format!("WS| step {step} port {port}: the operator pressed {key:?} -- NOT operational: {why}"));
        KeyOutcome::Refused(why)
    }

    /// An operator record while the station is in the system request state
    /// (SA21-9247-06 2-127).  Enter sends the error line's text on the SS-LU flow
    /// -- *"No cursor address or aid codes are returned, embedded and leading nulls
    /// are converted to blanks, and trailing nulls are stripped"* -- and *"If the LU
    /// was in an LU-LU session, the previous contents of the error line are
    /// restored"*.  Any other key ends the state and sends nothing.
    fn system_request_input(&mut self, ix: usize, record: Inbound) -> InputOutcome {
        let step = self.last_step;
        let port = self.stations[ix].station_port;
        let (conn, lsid) = self.stations[ix].sysreq.take().expect("the caller checked");
        let mut line = 24;
        if let Some(d) = self.stations[ix].display.as_mut() {
            line = d.error_line();
            d.end_system_request();
        }
        let outcome = if record.aid == aid::ENTER {
            let keyed = field_data_at(&record.fields, line, 2).unwrap_or_default();
            let text = system_request_text(&keyed);
            let mut piu = vec![sna::TH_NORMAL, lsid];
            piu.extend_from_slice(&sna::SYSREQ_RH);
            piu.extend_from_slice(&text);
            self.notes.push(format!(
                "WS| step {step} port {port}: the system request message ({} byte(s){}) goes to \
                 the host on the SS-LU flow, LSID {lsid:#04x}: PIU {} (SA21-9247-06 2-127, \
                 Figure 1-13)",
                text.len(),
                if text.is_empty() { ", nothing keyed" } else { "" },
                hex(&piu)
            ));
            self.queue_piu_on(
                conn,
                step + INPUT_DELAY.value(),
                piu,
                port,
                format!("the system request message, {} byte(s), on the SS-LU flow", text.len()),
            );
            InputOutcome::SystemRequestSent
        } else {
            self.notes.push(format!(
                "WS| step {step} port {port}: aid {:#04x} in the system request state -- the state \
                 is ENDED and nothing is sent: SA21-9247-06 2-127 names only Enter/Rec Adv as the \
                 key that sends the message",
                record.aid
            ));
            InputOutcome::SystemRequestCancelled
        };
        self.repaint(step, ix, "the system request state ended; the error line is restored");
        outcome
    }

    /// The display changed with no host write behind it (the system request
    /// line, an SS-LU message): the console transport repaints the client from
    /// [`Display::screen_datastream`], the screen the station now has.
    fn repaint(&mut self, step: u64, ix: usize, why: &str) {
        let (port, lu) = (self.stations[ix].station_port, self.stations[ix].lu);
        self.notes.push(ConsoleEvent::Repaint { step, port, lu, why: why.to_string() });
    }

    /// End a station's system request state because the host acted on the
    /// display, and say which rule that is.
    fn end_system_request_for_host(&mut self, ix: usize, step: u64, what: &str, rule: Option<&str>) {
        if self.stations[ix].sysreq.take().is_none() {
            return;
        }
        let port = self.stations[ix].station_port;
        if let Some(d) = self.stations[ix].display.as_mut() {
            d.end_system_request();
        }
        self.notes.push(format!(
            "WS| step {step} port {port}: {what} arrived in the system request state -- {}",
            match rule {
                Some(rule) => format!("which {rule}; the operator's line is gone"),
                None => "SA21-9247-06 REJECTS it there (2-13, a contention state error); that \
                         negative response is NOT modelled: the state is ENDED, the error line \
                         restored, and the write applied.  The operator's system request line is gone"
                    .to_string(),
            }
        ));
    }

    /// SA21-9247-06 2-119: an operational aid key LOCKS the keyboard.  Narrated,
    /// like every other transition -- a state that changes in silence is a state
    /// nobody can check.
    fn lock_keyboard(&mut self, ix: usize, step: u64, why: &str) {
        let port = self.stations[ix].station_port;
        if !self.stations[ix].kbd_locked {
            self.stations[ix].kbd_locked = true;
            self.stations[ix].kbd_locked_at = step;
            self.notes.push(format!(
                "WS| step {step} port {port}: the keyboard is now LOCKED -- an aid key was \
                 pressed and {why} (SA21-9247-06 2-119)"
            ));
        }
    }

    /// Does this outbound datastream CLEAR an unserviced aid request?
    /// SA21-9247-06, and only these:
    ///
    /// * `04 40` **Clear Unit** — 2-36, *"Any Aid request, not already
    ///   serviced, is cleared"*;
    /// * `04 50` **Clear Format Table** — same list of results;
    /// * `04 11 cc1 cc2` **Write To Display** with CC2 bit 4 (`0x08`) — 2-40
    ///   Note 2e, the unlock *"Clears all unserviced aid requests"*.
    ///
    /// Deliberately NOT in the list, because the manual says so in as many
    /// words: **Read Screen** (2-22, *"does not clear either pending read
    /// commands or aid requests"*) and **Save** (2-23, *"Read commands and
    /// pending aid requests are not cleared"*).
    fn clears_pending_aid(ds: &[u8]) -> Option<&'static str> {
        datastream::commands(ds).find_map(|(code, control, _)| match code {
            0x40 => Some("a Clear Unit (SA21-9247-06 2-36)"),
            //  2-10: Clear Unit Alternate "performs all the normal Clear Unit functions"
            0x20 => Some("a Clear Unit Alternate (SA21-9247-06 2-10)"),
            0x50 => Some("a Clear Format Table (SA21-9247-06 2-36)"),
            0x11 if control.len() == 2 && control[1] & 0x08 != 0 => {
                Some("a Write To Display that unlocks the keyboard, CC2 0x08 (SA21-9247-06 2-40 note 2e)")
            }
            _ => None,
        })
    }

    /// Empty a station's keyboard buffer because the thing the records answered
    /// is gone: the read was retracted, the station went down, or the session
    /// was unbound.  Narrated, always — the record bytes in the controller's
    /// own voice, and one typed `ConsoleEvent::Discard` the machine's console
    /// side reads to clear what it is still holding.
    fn discard_input(&mut self, ix: usize, at: Option<u64>, reason: &str) -> usize {
        let port = self.stations[ix].station_port;
        let Some(d) = self.stations[ix].display.as_mut() else { return 0 };
        let lost = d.discard_input();
        let when = at.map(|s| format!("step {s} ")).unwrap_or_default();
        if !lost.is_empty() {
            self.notes.push(format!(
                "WS| {when}port {port}: {reason} -- {} queued operator record(s) DISCARDED, {}",
                lost.len(),
                lost.iter().map(shown).collect::<Vec<_>>().join(", ")
            ));
        }
        // Emitted whether or not anything was queued: it is also how the
        // console side learns its own read is gone (it may hold records too).
        self.notes.push(ConsoleEvent::Discard {
            step: at.unwrap_or(self.last_step),
            port,
            lu: self.stations[ix].lu,
            reason: reason.to_string(),
            records: lost.len(),
        });
        lost.len()
    }

    /// Is the host able to write the device at `ix` -- its "system available" state?  Its
    /// station is up and ITS LU-LU session (`0xc0 | lu`) is BOUND, on any connection.
    fn system_available(&self, ix: usize) -> bool {
        let lulu = 0xc0 | self.stations[ix].lu;
        self.stations[ix].up
            && self.sessions.iter().any(|(&(_, lsid), &st)| lsid == lulu && st == LuState::Bound)
    }

    /// After a transition that can change it (`what`): the station's "system available" state,
    /// set on the display (whose state it is) and reported -- narrated, and one typed
    /// `ConsoleEvent::Availability` the console side reads to know WHEN the display's state
    /// may have changed.
    fn availability(&mut self, ix: usize, step: u64, what: &str) {
        let available = self.system_available(ix);
        let port = self.stations[ix].station_port;
        if let Some(d) = self.stations[ix].display.as_mut() {
            d.set_system_available(available);
        }
        // the session's end clears the station (the display's own rule) and leaves its keyboard
        // locked until the next session's panel unlocks it
        if !available && !self.stations[ix].kbd_locked {
            self.stations[ix].kbd_locked = true;
            self.stations[ix].kbd_locked_at = step;
        }
        self.notes.push(format!(
            "WS| step {step} port {port}: {what} -- {}",
            if available {
                "an LU-LU session is bound: system available"
            } else {
                "no LU-LU session is bound: system NOT available"
            }
        ));
        self.notes.push(ConsoleEvent::Availability {
            step,
            port,
            lu: self.stations[ix].lu,
            system_available: available,
            what: what.to_string(),
        });
    }

    /// The same for every device: a station's transitions and a connection's close are
    /// every device's.
    fn availability_all(&mut self, step: u64, what: &str) {
        for ix in 0..self.stations.len() {
            self.availability(ix, step, what);
        }
    }

    /// The same for the device an LSID names: a session transition is its LU's alone.  An
    /// LU with no device attached has no display to tell, and says so.
    fn availability_lu(&mut self, lsid: u8, step: u64, what: &str) {
        let lu = lu_number(lsid);
        let ixs: Vec<usize> = (0..self.stations.len()).filter(|&ix| self.stations[ix].lu == lu).collect();
        if ixs.is_empty() {
            self.notes.push(format!("WS| step {step} LU {lu}: {what} -- no device is attached at this LU"));
        }
        for ix in ixs {
            self.availability(ix, step, what);
        }
    }

    pub fn stations(&self) -> &[Station] {
        &self.stations
    }

    /// What the display on `port` has on its screen, with everything a
    /// narrator needs beside it (the panel narration reads THIS, not a second
    /// decode of the frame).
    pub fn display_render(&self, port: u16, lu: u8) -> Option<solstice_devices::Rendered> {
        self.stations
            .iter()
            .find(|s| s.station_port == port && s.lu == lu)
            .and_then(|s| s.display.as_ref())
            .map(|d| d.render())
    }

    /// The datastream that repaints the screen of the display on `port`, for a
    /// console transport handing a mid-run client the picture instead of the
    /// last write (`Display::screen_datastream`).  Empty means the display
    /// cannot describe its screen; the transport must fall back, not send
    /// nothing.
    ///
    /// While the modelled keyboard is LOCKED the repaint leaves it locked: its Write To
    /// Display does not unlock (CC2 bit `08` off) and it carries no read, so a client handed it
    /// mid-run, or at a BIND, does not open a keyboard the system has not opened.  The image's
    /// control bytes are the last panel's, which may have unlocked.
    pub fn display_datastream(&self, port: u16, lu: u8) -> Option<Vec<u8>> {
        let s = self.stations.iter().find(|s| s.station_port == port && s.lu == lu)?;
        let mut ds = s.display.as_ref()?.screen_datastream();
        if s.kbd_locked && s.sysreq.is_none() {
            ds = Self::kept_locked(ds);
        }
        Some(ds)
    }

    /// A repaint datastream that leaves the keyboard locked: the first Write To Display's
    /// unlock bit cleared, the read at its end dropped.
    fn kept_locked(mut ds: Vec<u8>) -> Vec<u8> {
        for read in [&[0x04u8, 0x52, 0x00, 0x00][..], &[0x04, 0x42, 0x00, 0x00][..], &[0x04, 0x72][..]] {
            if ds.ends_with(read) {
                ds.truncate(ds.len() - read.len());
                break;
            }
        }
        let wtd = datastream::tokens(&ds).find_map(|(at, t)| match t {
            datastream::Token::Command { code: 0x11, control, .. } if control.len() == 2 => Some(at),
            _ => None,
        });
        // the command's `04 11`, then its two control bytes
        if let Some(cc2) = wtd.map(|at| at + 3).filter(|&i| i < ds.len()) {
            ds[cc2] &= !0x08;
        }
        ds
    }

    /// The session table, for a test or a report.
    pub fn session(&self, conn: u32, lsid: u8) -> LuState {
        self.sessions.get(&(conn, lsid)).copied().unwrap_or_default()
    }

    pub fn unexplained(&self) -> &[String] {
        &self.unexplained
    }

    pub fn consumed_responses(&self) -> usize {
        self.consumed_responses
    }

    /// The `0x4d10` buffers for the records [`Ioa::tick`] has returned, oldest
    /// first, in the same order as the records.  Taking them clears the list.
    /// The bus places each record's own buffer; these copies are for a test or
    /// a trace.
    pub fn take_buffers(&mut self) -> Vec<InboundBuffer> {
        std::mem::take(&mut self.buffers)
    }

    // ------------------------------------------------------------- stations

    fn station_by_id(&self, id: u32) -> Option<usize> {
        self.stations.iter().position(|s| s.id == Some(id))
    }
    /// Every device on the station on `port`; a station nothing was attached to
    /// gets a bare LU 0, so its up/down still has a row to live on.
    fn stations_on(&mut self, port: u16) -> Vec<usize> {
        let ixs: Vec<usize> = (0..self.stations.len()).filter(|&i| self.stations[i].station_port == port).collect();
        if !ixs.is_empty() {
            return ixs;
        }
        self.stations.push(Station::new(port));
        vec![self.stations.len() - 1]
    }

    /// Every attached device an LSID's LU number names.
    fn devices_of(&self, lsid: u8) -> Vec<usize> {
        let lu = lu_number(lsid);
        (0..self.stations.len()).filter(|&ix| self.stations[ix].lu == lu).collect()
    }

    /// The device with LU number `lu` on the station on `port`, if one is attached.
    fn device_at(&self, port: u16, lu: u8) -> Option<usize> {
        self.stations.iter().position(|s| s.station_port == port && s.lu == lu)
    }

    /// Queue a PIU for `port`, to be posted no earlier than `due`.
    fn queue_piu(&mut self, due: u64, piu: Vec<u8>, port: u16, why: String) {
        let conn = self.current_conn;
        self.queue_piu_on(conn, due, piu, port, why);
    }

    /// The same, on a named connection: a key the operator pressed arrives with
    /// no command, so the session it belongs to names the connection.
    fn queue_piu_on(&mut self, conn: u32, due: u64, piu: Vec<u8>, port: u16, why: String) {
        self.queue.push(Pending { due, piu, port, conn, why, typed: false });
        self.queue.sort_by_key(|p| p.due);
    }

    /// The same for a PIU that carries what an operator typed: the flag goes in with the PIU,
    /// so the narration of THIS PIU, and no other, leaves its bytes out.
    fn queue_typed(&mut self, conn: u32, due: u64, piu: Vec<u8>, port: u16, why: String) {
        self.queue.push(Pending { due, piu, port, conn, why, typed: true });
        self.queue.sort_by_key(|p| p.due);
    }

    // -------------------------------------------------------- the commands

    fn station_up(&mut self, cmd: &Command<'_>) -> Outcome {
        let Some(word) = cmd.u32_at(block::STATION_WORD) else {
            return halt(cmd, "the 0x0c0a block is shorter than its [station+0x298] word");
        };
        let port = (word & 0xffff) as u16;
        let asked = cmd.u32_at(block::STATION_ID).unwrap_or(STATION_ID_UNASSIGNED);
        if asked != STATION_ID_UNASSIGNED && self.station_by_id(asked).is_none() {
            return halt(
                cmd,
                &format!(
                    "0x0c0a quotes station id {asked:#x}, which this controller never assigned: \
                     only 0xffffffff (unassigned) and an id we handed back are decoded"
                ),
            );
        }
        // Every device on the station rides this one station up: they share its id.
        let ixs = self.stations_on(port);
        let id = match ixs.iter().find_map(|&ix| self.stations[ix].id) {
            Some(id) => id,
            None => {
                let id = self.next_id.unwrap_or_else(|| STATION_ID.value());
                self.next_id = Some(id + 1);
                id
            }
        };
        for ix in ixs {
            self.stations[ix].id = Some(id);
            self.stations[ix].up = true;
            self.availability(ix, cmd.step, "station up (0x0c0a)");
        }
        Outcome::CompleteWith { status: STATUS_STATION_UP.value(), reply: Reply::StationId(id) }
    }

    fn station_down(&mut self, cmd: &Command<'_>) -> Outcome {
        // A console takeover's station down is a 12-BYTE block `00 0c 0c 0b
        // 00000000 <station id>` -- the id at `+0x08`, NO [station+0x298] word.
        // Resolve the station by the port word when there is one, else by the
        // id, else the sole station.
        let port = match cmd.u32_at(block::STATION_WORD) {
            Some(word) => (word & 0xffff) as u16,
            None => match cmd.u32_at(block::STATION_ID).and_then(|id| self.station_by_id(id)) {
                Some(ix) => self.stations[ix].station_port,
                None if self.stations.iter().all(|s| Some(s.station_port) == self.stations.first().map(|f| f.station_port)) => {
                    match self.stations.first() {
                        Some(s) => s.station_port,
                        None => {
                            return halt(cmd, "a 0x0c0b with no port word, and no station to take down")
                        }
                    }
                }
                None => {
                    return halt(
                        cmd,
                        "the 0x0c0b block names no port and no station id this controller assigned",
                    )
                }
            },
        };
        // Every device on the station goes down with it, and so does every chain
        // its entries were assembling.
        let open: Vec<(u32, u8)> =
            self.chains.iter().filter(|(_, c)| c.port == port).map(|(k, _)| *k).collect();
        for (conn, lsid) in open {
            self.drop_chain(conn, lsid, cmd.step, "the station went down");
        }
        for ix in self.stations_on(port) {
            self.stations[ix].up = false;
            self.stations[ix].read_armed = false;
            self.stations[ix].armed_by = None;
            self.stations[ix].holds_direction = false;
            self.stations[ix].writes.clear();
            self.end_system_request_for_host(ix, cmd.step, "a station-down", Some("takes the state with the station"));
            // A station that goes down discards what is pending AT the station: a
            // station-down would otherwise carry a keystroke straight through it.
            self.discard_input(ix, Some(cmd.step), "the station went down");
            self.availability(ix, cmd.step, "station down (0x0c0b)");
        }
        Outcome::Complete { status: STATUS_STATION_DOWN.value() }
    }

    /// The `0x0d10` LD write: one PIU per entry in, a session transition, an
    /// answer queued.
    fn ld_write(&mut self, cmd: &Command<'_>) -> Outcome {
        let entries = match Self::ld_entries(cmd) {
            Ok(e) => e,
            Err(why) => return halt(cmd, &why),
        };
        // Each entry's `+0x04` is the DATA-OUT byte count of its element.  It
        // is the only in-line evidence of the out-of-line bytes, so a total
        // that disagrees means the gather is wrong and the PIUs we would cut
        // from it are not the ones the guest sent.
        let declared: usize = entries.iter().map(|e| e.data_out_len).sum();
        if declared != cmd.data_out.len() {
            let each = if entries.len() > 1 {
                format!(
                    " ({} entries: {})",
                    entries.len(),
                    entries.iter().map(|e| format!("{:#x}", e.data_out_len)).collect::<Vec<_>>().join(" + ")
                )
            } else {
                String::new()
            };
            return halt(
                cmd,
                &format!(
                    "the 0x0d10 block declares {declared:#x} DATA-OUT byte(s){each} and {:#x} were \
                     gathered",
                    cmd.data_out.len()
                ),
            );
        }
        let mut at = 0;
        for (i, entry) in entries.iter().enumerate() {
            let bytes = &cmd.data_out[at..at + entry.data_out_len];
            at += entry.data_out_len;
            let Some(piu) = Piu::parse(bytes) else {
                return halt(
                    cmd,
                    &format!("entry {i}'s DATA-OUT ({:#x} byte(s)) is shorter than a TH and an RH", bytes.len()),
                );
            };
            let Some(line) = self.station_by_id(entry.station_id) else {
                return halt(
                    cmd,
                    &format!(
                        "0x0d10 entry {i} quotes station id {:#x}, which this controller never \
                         assigned (entry+0x08 is the station id)",
                        entry.station_id
                    ),
                );
            };
            // The station carries every device; the PIU's LU number names the one it is for.
            let port = self.stations[line].station_port;
            if let Some(h) = self.chain_or_dispatch(cmd, &piu, port) {
                return h;
            }
        }
        Outcome::Complete { status: STATUS_LD_WRITE.value() }
    }

    /// The entries of a `0x0d10` block, walked by each entry's own length.  The
    /// guest puts several in one request -- one PIU each, their DATA-OUT
    /// concatenated in entry order -- when it activates several LUs at once (two
    /// ACTLUs, each only-in-chain), and when a write too big for one PIU goes as an
    /// SNA chain (one element per entry).
    fn ld_entries(cmd: &Command<'_>) -> Result<Vec<LdEntry>, String> {
        let mut entries = Vec::new();
        let mut off = 0;
        while off < cmd.block.len() {
            let i = entries.len();
            let len = cmd.u16_at(off + block::ENTRY_LEN).unwrap_or_default() as usize;
            if len < block::STATION_ID + 4 || off + len > cmd.block.len() {
                return Err(format!(
                    "0x0d10 entry {i} at block+{off:#x} gives its length as {len:#x}: an entry is at \
                     least 0xc bytes and the block is {:#x}",
                    cmd.block.len()
                ));
            }
            let entry_code = cmd.u16_at(off + 2).unwrap_or_default();
            if entry_code != code::LD_WRITE {
                return Err(format!(
                    "0x0d10 entry {i} at block+{off:#x} carries command {entry_code:#06x}: only LD \
                     writes are known to share a block"
                ));
            }
            entries.push(LdEntry {
                data_out_len: cmd.u16_at(off + block::DATA_OUT_LEN).unwrap_or_default() as usize,
                station_id: cmd.u32_at(off + block::STATION_ID).unwrap_or_default(),
            });
            off += len;
        }
        if entries.is_empty() {
            return Err("the 0x0d10 block is shorter than its station id".into());
        }
        Ok(entries)
    }

    /// A normal-flow FMD request that is an element of a longer chain is held
    /// until the chain ends; the whole chain then goes through
    /// [`dispatch`](Self::dispatch) as ONE PIU carrying the concatenated RUs.
    ///
    /// SNA chaining (SNA Formats GA27-3136, RH0 BCI/ECI): the datastream runs
    /// on across the elements (OfficeVision/400's Calendar panel breaks
    /// mid-order at 0x1200 bytes), so no element is a datastream by itself.
    /// The response owed is the LAST element's: its RH1/RH2 carry DR1/ERI and
    /// CD for the chain.  An element that is not the last is answered with
    /// nothing -- a positive response to a mid-chain element would be a second
    /// response for one chain.
    fn chain_or_dispatch(&mut self, cmd: &Command<'_>, piu: &Piu<'_>, port: u16) -> Option<Outcome> {
        const ONLY: u8 = sna::BCI | sna::ECI;
        let bits = piu.rh[0] & ONLY;
        let key = (cmd.conn, piu.lsid());
        let station = self.device_at(port, lu_number(piu.lsid()));
        // A printer takes its chains element by element: each is answered as it asks, the
        // pacing response with it (the system sends no more of its window until then), and
        // the machine frames the job by each element's own chain and bracket bits.
        let printer = station.is_some_and(|ix| self.stations[ix].printer);
        let chainable = !printer && !piu.is_response() && !piu.is_session_control() && !piu.expedited();
        let open = self.chains.contains_key(&key);
        if !chainable || (bits == ONLY && !open) {
            return self.dispatch(cmd, piu, station);
        }
        match (bits, open) {
            (sna::BCI, false) => {
                self.chains.insert(
                    key,
                    Chain { port, th: piu.th, first_rh: piu.rh, ru: piu.ru.to_vec(), elements: 1, began: cmd.step },
                );
                self.notes.push(format!(
                    "WS| step {} chain begins on connection {} LSID {:#04x}: RH {}, {:#x} RU byte(s) held",
                    cmd.step,
                    key.0,
                    key.1,
                    hex(&piu.rh),
                    piu.ru.len()
                ));
                None
            }
            (0, true) => {
                let chain = self.chains.get_mut(&key).expect("open");
                chain.ru.extend_from_slice(piu.ru);
                chain.elements += 1;
                None
            }
            (sna::ECI, true) => {
                let mut chain = self.chains.remove(&key).expect("open");
                chain.ru.extend_from_slice(piu.ru);
                chain.elements += 1;
                // The chain as one PIU: only in chain, the first element's
                // category and format bits, the last element's response and
                // direction bits.
                let rh = [(chain.first_rh[0] & !ONLY) | ONLY, piu.rh[1], piu.rh[2]];
                self.notes.push(format!(
                    "WS| step {} chain ends on connection {} LSID {:#04x}: {} element(s) since step {}, \
                     first RH {}, last RH {}; {:#x} RU byte(s) go on as one PIU with RH {}",
                    cmd.step,
                    key.0,
                    key.1,
                    chain.elements,
                    chain.began,
                    hex(&chain.first_rh),
                    hex(&piu.rh),
                    chain.ru.len(),
                    hex(&rh)
                ));
                let whole = Piu { th: chain.th, rh, ru: &chain.ru };
                self.dispatch(cmd, &whole, station)
            }
            _ => {
                let what = match bits {
                    sna::BCI => "first-in-chain",
                    sna::ECI => "last-in-chain",
                    0 => "middle-of-chain",
                    _ => "only-in-chain",
                };
                let state = match self.chains.get(&key) {
                    Some(c) => format!("a chain of {} element(s) from step {} is open", c.elements, c.began),
                    None => "no chain is open".to_string(),
                };
                Some(halt(
                    cmd,
                    &format!(
                        "RH {} on connection {} LSID {:#04x} is {what} while {state}: the chain is out \
                         of order",
                        hex(&piu.rh),
                        key.0,
                        key.1
                    ),
                ))
            }
        }
    }

    /// A chain whose session ends before its last element is discarded, and
    /// said so: its datastream never reached the display.
    fn drop_chain(&mut self, conn: u32, lsid: u8, step: u64, why: &str) {
        if let Some(c) = self.chains.remove(&(conn, lsid)) {
            self.unexplained.push(format!(
                "step {step}: a chain of {} element(s) ({:#x} RU byte(s)) begun at step {} on \
                 connection {conn} LSID {lsid:#04x} was DISCARDED unfinished: {why}",
                c.elements,
                c.ru.len(),
                c.began
            ));
        }
    }

    /// The session state × event table.  `Some(outcome)` is a halt.
    fn dispatch(&mut self, cmd: &Command<'_>, piu: &Piu<'_>, station: Option<usize>) -> Option<Outcome> {
        // The host's own +RSP to a data request we sent: consumed, nothing
        // owed.
        if piu.is_response() {
            self.consumed_responses += 1;
            // Narrated, because a NEGATIVE response carries its sense code in
            // the RU (SNA Formats: RH0 bit 5 SDI, RH1 bit 3 RTI) and a run that
            // swallowed one silently could not be read afterwards.
            let negative = piu.rh[1] & 0x10 != 0 || piu.rh[0] & 0x04 != 0;
            self.notes.push(format!(
                "WS| step {} host response consumed on LSID {:#04x}: RH {:02x} {:02x} {:02x}{}{}",
                cmd.step,
                piu.lsid(),
                piu.rh[0],
                piu.rh[1],
                piu.rh[2],
                if piu.ru.is_empty() { String::new() } else { format!(" RU {}", hex(piu.ru)) },
                if negative { " -- NEGATIVE (sense in the RU)" } else { "" }
            ));
            return None;
        }
        match lu_kind(piu.lsid()) {
            LuKind::SscpPu => {
                return Some(halt(cmd, "an SSCP-PU PIU: no known exchange covers one"))
            }
            LuKind::Unknown => {
                return Some(halt(
                    cmd,
                    &format!("LSID {:#04x} is neither SSCP-LU (0x40) nor LU-LU (0xc0)", piu.lsid()),
                ))
            }
            _ => {}
        }
        if piu.is_session_control() {
            self.session_control(cmd, piu)
        } else if piu.expedited() {
            self.expedited_fmd(cmd, piu, station)
        } else {
            self.normal_fmd(cmd, piu, station)
        }
    }

    fn session_control(&mut self, cmd: &Command<'_>, piu: &Piu<'_>) -> Option<Outcome> {
        let Some(&ru0) = piu.ru.first() else {
            return Some(halt(cmd, "a session-control PIU with an empty RU"));
        };
        let lsid = piu.lsid();
        let kind = lu_kind(lsid);
        let state = self.session(cmd.conn, lsid);
        let due = cmd.step + TRIGGER_DELAY.value();
        match (ru0, kind) {
            // ACTLU (a re-activation's too).
            (sna::RU_ACTLU, LuKind::SscpLu) => {
                if state == LuState::Activated {
                    self.unexplained.push(format!(
                        "a second ACTLU on connection {} LSID {lsid:#04x} at step {}: no known \
                         exchange re-ACTLUs on the SAME connection (a re-activation opens a NEW \
                         one); answered as the first",
                        cmd.conn, cmd.step
                    ));
                }
                let mut ru = RSP_ACTLU_RU.get().to_vec();
                let devices = self.devices_of(lsid);
                let attached = !devices.is_empty();
                if devices.iter().any(|&ix| self.stations[ix].printer) {
                    // A printer takes no RUs on the SS flow: byte 5 bits 0-1 `00`.
                    ru[5] = ACTLU_PRINTER;
                }
                if !attached {
                    // No device answers at this LU: the response says so, and the system
                    // sees the display as one that is not available (a powered-off display).
                    ru[5] |= ACTLU_LU_UNABLE;
                    self.notes.push(format!(
                        "WS| step {} LU {}: ACTLU on LSID {lsid:#04x} for a device that is not \
                         attached -- answered with the LU UNABLE to process RUs (SA21-9247-06 2-23)",
                        cmd.step,
                        lu_number(lsid)
                    ));
                }
                let rsp = piu.positive_response(&ru);
                self.sessions.insert((cmd.conn, lsid), LuState::Activated);
                self.queue_piu(
                    due,
                    rsp,
                    0,
                    format!("+RSP(ACTLU) on LSID {lsid:#04x}{}", if attached { "" } else { ", LU unable" }),
                );
                self.availability_lu(lsid, cmd.step, &format!("ACTLU on LSID {lsid:#04x}"));
                None
            }
            // DACTLU.
            (sna::RU_DACTLU, LuKind::SscpLu) => {
                if state != LuState::Activated {
                    return Some(halt(cmd, "a DACTLU on an SSCP-LU session that is not ACTLU'd"));
                }
                let rsp = piu.positive_response(&[sna::RU_DACTLU]);
                self.sessions.insert((cmd.conn, lsid), LuState::None);
                self.queue_piu(due, rsp, 0, format!("+RSP(DACTLU) on LSID {lsid:#04x}"));
                self.drop_chain(cmd.conn, lsid, cmd.step, "the LU was deactivated (DACTLU)");
                // *"The Dactlu command terminates the SS-LU and LU-LU session when received by
                // the controller"* (SA21-9247-06 2-31): the LU-LU sibling goes too, with its
                // read and what was typed at it, as an UNBIND's would.
                let sibling = 0x80 | lsid;
                self.drop_chain(cmd.conn, sibling, cmd.step, "the LU was deactivated (DACTLU)");
                self.forget_writes(cmd.conn, Some(lsid));
                self.forget_writes(cmd.conn, Some(sibling));
                if self.session(cmd.conn, sibling) == LuState::Bound {
                    self.sessions.insert((cmd.conn, sibling), LuState::None);
                    self.notes.push(format!(
                        "WS| step {} DACTLU on LSID {lsid:#04x} ends the LU-LU session on LSID \
                         {sibling:#04x} (SA21-9247-06 2-31)",
                        cmd.step
                    ));
                    for ix in self.devices_of(lsid) {
                        self.stations[ix].read_armed = false;
                        self.stations[ix].armed_by = None;
                        self.stations[ix].holds_direction = false;
                        self.discard_input(ix, Some(cmd.step), "the LU was deactivated (DACTLU)");
                    }
                }
                self.availability_lu(lsid, cmd.step, &format!("DACTLU on LSID {lsid:#04x}"));
                None
            }
            // BIND (a re-activation's too).  The negotiable image is ECHOED.
            (sna::RU_BIND, LuKind::LuLu) => {
                // A BIND needs its SSCP-LU sibling ACTLU'd: the SSCP-LU LSID
                // with the same LU number (see LuKind).
                let sibling = 0x40 | lu_number(lsid);
                if self.session(cmd.conn, sibling) != LuState::Activated {
                    return Some(halt(
                        cmd,
                        &format!(
                            "a BIND on LSID {lsid:#04x} before its SSCP-LU sibling {sibling:#04x} \
                             is ACTLU'd: the LU-LU session cannot exist before the SSCP-LU one"
                        ),
                    ));
                }
                if state == LuState::Bound {
                    return Some(halt(cmd, "a BIND on an LU-LU session that is already BOUND"));
                }
                let rsp = piu.positive_response(piu.ru);
                self.sessions.insert((cmd.conn, lsid), LuState::Bound);
                self.queue_piu(
                    due,
                    rsp,
                    0,
                    format!("+RSP(BIND) on LSID {lsid:#04x}, the negotiable image echoed"),
                );
                self.availability_lu(lsid, cmd.step, &format!("BIND on LSID {lsid:#04x}"));
                None
            }
            // UNBIND.
            (sna::RU_UNBIND, LuKind::LuLu) => {
                if state != LuState::Bound {
                    return Some(halt(cmd, "an UNBIND on an LU-LU session that is not BOUND"));
                }
                let rsp = piu.positive_response(&[sna::RU_UNBIND]);
                self.sessions.insert((cmd.conn, lsid), LuState::None);
                self.drop_chain(cmd.conn, lsid, cmd.step, "the session was UNBOUND");
                self.forget_writes(cmd.conn, Some(lsid));
                self.queue_piu(due, rsp, 0, format!("+RSP(UNBIND) on LSID {lsid:#04x}"));
                // The LU that would frame an operator record is gone, and a
                // re-BIND is a NEW session, not a continuation: nothing typed
                // at the old one survives it.
                for ix in self.devices_of(lsid) {
                    self.stations[ix].read_armed = false;
                    self.stations[ix].armed_by = None;
                    self.stations[ix].holds_direction = false;
                    self.discard_input(ix, Some(cmd.step), "the session was UNBOUND");
                }
                self.availability_lu(lsid, cmd.step, &format!("UNBIND on LSID {lsid:#04x}"));
                None
            }
            (sna::RU_ACTPU, _) => Some(halt(
                cmd,
                "ACTPU (0x11): not modelled; what a 2746 answers is not known",
            )),
            _ => Some(halt(
                cmd,
                &format!(
                    "session-control RU {ru0:#04x} on a {kind:?} session: no known exchange \
                     covers it (SDT/CLEAR/STSN/RQR are architecturally impossible on TS profile 7)"
                ),
            )),
        }
    }

    /// The retract: the host's expedited Signal that takes a read back.
    fn expedited_fmd(&mut self, cmd: &Command<'_>, piu: &Piu<'_>, station: Option<usize>) -> Option<Outcome> {
        if self.session(cmd.conn, piu.lsid()) != LuState::Bound {
            return Some(halt(cmd, "an expedited FMD request on an LU-LU session that is not BOUND"));
        }
        let Some(station) = station else {
            // An expedited request for an LU no device is attached at -- a retract, an
            // indicator, anything: there is no read to take back and no light to set, so it is
            // answered as that LU's normal-flow writes are, with the response it asks for.
            if !piu.exception_response() {
                let rsp = piu.positive_response(&[]);
                self.queue_piu(
                    cmd.step + TRIGGER_DELAY.value(),
                    rsp,
                    0,
                    format!("+RSP(expedited {}) on LSID {:#04x}", hex(piu.ru), piu.lsid()),
                );
            }
            self.no_device(cmd.step, piu.lsid(), "an expedited request");
            return None;
        };
        // The MESSAGE-WAITING INDICATOR `c9 00 00 00 05` -- an expedited FMD
        // request with DR1, not a screen and not a read.  Answered with the bare
        // +RSP (`3d c0 cb 80 00`); nothing else is owed and nothing is armed.  The
        // light itself has no representation in the display model (the trait has
        // no indicator call); it is narrated and dropped.
        if piu.ru.len() >= 4 && piu.ru[0] == sna::RU_RETRACT && piu.ru[1] == 0 && piu.ru[2] == 0 {
            let rsp = piu.positive_response(&[]);
            self.notes.push(format!(
                "WS| step {} message-waiting indicator {} on port {} -- +RSP only, the light is not modelled",
                cmd.step,
                hex(piu.ru),
                self.stations[station].station_port
            ));
            self.queue_piu(
                cmd.step + TRIGGER_DELAY.value(),
                rsp,
                self.stations[station].station_port,
                format!("+RSP(message-waiting indicator {})", hex(piu.ru)),
            );
            return None;
        }
        if piu.ru != sna::RETRACT {
            let what = if piu.ru.first() == Some(&sna::RU_RETRACT) {
                "an expedited c9 RU that is neither the retract (c9 00 01 00 00) nor the \
                 message-waiting indicator (c9 00 00 00 xx)"
            } else {
                "no known exchange covers an expedited FMD with this RU"
            };
            return Some(halt(cmd, what));
        }
        // Without the +RSP the guest marks the station and refuses the next
        // retract: DST waits for it forever.
        let rsp = piu.positive_response(&[]);
        self.queue_piu(cmd.step + TRIGGER_DELAY.value(), rsp, self.stations[station].station_port, "+RSP(retract)".into());
        // The retracted read completes, and DST paints the next screen itself --
        // ONLY when a read is outstanding.  With no read outstanding there is no
        // read to answer, and a no-input record would be an input record nothing
        // asked for, which the system takes as a workstation error.  But a
        // station the host's last write handed the direction to still holds it
        // (HDX-FF, SC30-3112 ch. 5): the retract is the host asking for it back
        // (SIGNAL, GA27-3136), and it goes back RH-only, with CD and no RU.  A
        // retract that finds the direction already returned gets its +RSP alone.
        let port = self.stations[station].station_port;
        let lsid = piu.lsid();
        let null_cd = vec![sna::TH_NORMAL, lsid, 0x03, 0x90, sna::RH2_CD];
        if self.stations[station].read_armed {
            match self.retract_answer {
                RetractAnswer::Record => {
                    let record = self.data_request(lsid, &Inbound::no_input().to_ru());
                    self.queue_piu(
                        cmd.step + TRIGGER_DELAY.value() + SAVESCR_GAP.value(),
                        record,
                        port,
                        "the retract's no-input record (01 01 00), inferred".into(),
                    );
                    self.stations[station].turn_returned = true;
                }
                RetractAnswer::Null => {
                    // TH + the host's own RH-only CD form, no RU.
                    self.queue_piu(
                        cmd.step + TRIGGER_DELAY.value() + SAVESCR_GAP.value(),
                        null_cd,
                        port,
                        "the retract's null-RU CD request (03 90 20, no RU), retract answer null"
                            .into(),
                    );
                    self.stations[station].turn_returned = true;
                }
                RetractAnswer::None => {
                    self.notes.push(format!(
                        "WS| step {} retract on port {port} with a read outstanding: +RSP only by policy \
                         (retract answer none), the direction is not handed back",
                        cmd.step
                    ));
                }
            }
        } else if self.stations[station].holds_direction && self.retract_answer != RetractAnswer::None {
            self.notes.push(format!(
                "WS| step {} retract on port {port} with NO read outstanding and the direction held \
                 (the host's last write carried CD): +RSP, then the direction back RH-only",
                cmd.step
            ));
            self.queue_piu(
                cmd.step + TRIGGER_DELAY.value() + SAVESCR_GAP.value(),
                null_cd,
                port,
                "the retract's null-RU CD request (03 90 20, no RU): no read was outstanding, the \
                 direction was held"
                    .into(),
            );
            self.stations[station].turn_returned = true;
        } else {
            self.notes.push(format!(
                "WS| step {} retract on port {port} with NO read outstanding{}: +RSP only, no no-input record",
                cmd.step,
                if self.stations[station].holds_direction {
                    " (retract answer none)"
                } else {
                    " and the direction not held"
                }
            ));
        }
        self.stations[station].holds_direction = false;
        self.stations[station].read_armed = false;
        self.stations[station].armed_by = None;
        // THE RECORD DIES WITH THE READ.  A queued record answers the read that
        // armed it; the host has just taken that read back, so there is nothing
        // left for it to answer.  Held, it would be delivered to whatever read
        // comes next -- possibly across an UNBIND/BIND, as the answer to SIGN ON.
        self.discard_input(station, Some(cmd.step), "the read was retracted");
        None
    }

    /// A normal-flow FMD write.
    fn normal_fmd(&mut self, cmd: &Command<'_>, piu: &Piu<'_>, station: Option<usize>) -> Option<Outcome> {
        let lsid = piu.lsid();
        if lu_kind(lsid) == LuKind::SscpLu && self.session(cmd.conn, lsid) == LuState::Activated {
            return self.sscp_fmd(cmd, piu, station);
        }
        if self.session(cmd.conn, lsid) != LuState::Bound {
            return Some(halt(cmd, "a normal-flow FMD request on an LU-LU session that is not BOUND"));
        }
        let Some(station) = station else {
            // The system writes a device it configured and no display is
            // attached at: answered as the write asks, shown nowhere.
            self.answer(cmd, piu, 0, "FMD write");
            self.no_device(
                cmd.step,
                lsid,
                &format!(
                    "a write (RH {:02x} {:02x} {:02x}, {} RU byte(s){}{})",
                    piu.rh[0],
                    piu.rh[1],
                    piu.rh[2],
                    piu.ru.len(),
                    if piu.ru.is_empty() { "" } else { ": " },
                    hex(&piu.ru[..piu.ru.len().min(48)])
                ),
            );
            return None;
        };
        if self.stations[station].printer {
            return self.print_write(cmd, piu, station);
        }
        let datastream = piu.ru.to_vec();
        let port = self.stations[station].station_port;
        let due = cmd.step + TRIGGER_DELAY.value();
        if datastream.is_empty() {
            // `3c c0 | 03 90 20` with NO RU -- an FMD that carries only its RH,
            // RQE1 + CD: the host hands the send direction to the station.
            // Nothing for the display.  A definite-response one is answered with
            // +RSP; with CD and nothing queued for this port and no read armed,
            // the direction goes back with the no-input record, the same record
            // a retract ends with.
            let cd = piu.rh[2] & sna::RH2_CD != 0;
            if !piu.exception_response() {
                let rsp = piu.positive_response(&[]);
                self.queue_piu(due, rsp, port, format!("+RSP(RH-only FMD) on LSID {lsid:#04x}"));
            }
            // Only this device's own PIUs: another device's record on the station says nothing
            // about this one's turn.
            let lu = self.stations[station].lu;
            let queued = self
                .queue
                .iter()
                .any(|p| p.port == port && p.piu.get(1).map(|l| lu_number(*l)) == Some(lu))
                || self.stations[station].turn_returned;
            self.stations[station].turn_returned = false;
            // An RH-only CD request is answered (its record, or one already queued) or arms
            // the read; either way it leaves nothing for `holds_direction` to say.
            self.stations[station].holds_direction = false;
            let armed = self.stations[station].read_armed;
            if cd && self.rh_only_arms {
                // `rh_only_arms`: the host handing over the direction
                // with nothing to write is its INVITE — the station now holds the
                // direction until the operator's record or a retract takes it back.
                self.stations[station].read_armed = true;
                self.stations[station].armed_by = None;
                self.poll = Some(cmd.step + INPUT_POLL.value());
                self.notes.push(format!(
                    "WS| step {} RH-only FMD on LSID {lsid:#04x}: RH {:02x} {:02x} {:02x}, no RU -- CD ARMS the \
                     read (RH-only CD arms the read); nothing sent back{}",
                    cmd.step,
                    piu.rh[0],
                    piu.rh[1],
                    piu.rh[2],
                    if queued { " (a record was already queued)" } else { "" }
                ));
                return None;
            }
            if cd && !queued && !armed {
                let record = self.data_request(lsid, &Inbound::no_input().to_ru());
                self.queue_piu(
                    due,
                    record,
                    port,
                    "an RH-only FMD (CD, no RU) with nothing queued: the no-input record returns the \
                     direction (inferred)"
                        .into(),
                );
            }
            self.notes.push(format!(
                "WS| step {} RH-only FMD on LSID {lsid:#04x}: RH {:02x} {:02x} {:02x}, no RU -- no display \
                 effect{}{}",
                cmd.step,
                piu.rh[0],
                piu.rh[1],
                piu.rh[2],
                if cd { "; CD" } else { "" },
                if cd && !queued && !armed { ", answered with the no-input record" } else if queued { ", a record is already queued" } else { "" }
            ));
            return None;
        }
        self.stations[station].turn_returned = false;

        let kind = read_kind_of(&datastream);
        // A write with CD whose datastream neither arms a read nor asks the controller for a
        // reply (Query, Save Screen, Read Screen -- each goes back with CD) leaves the station
        // holding the direction with nothing to send.
        self.stations[station].holds_direction = piu.rh[2] & sna::RH2_CD != 0
            && matches!(kind, None | Some(ReadKind::StructuredField));
        let was_sysreq = self.stations[station].sysreq.is_some();
        if was_sysreq {
            let clear = matches!(datastream.get(..2), Some([0x04, 0x40]) | Some([0x04, 0x20]));
            self.end_system_request_for_host(
                station,
                cmd.step,
                "a host write",
                clear.then_some(
                    "opens with a Clear Unit (or Clear Unit Alternate), which clears the state \
                     (SA21-9247-06 2-9, 2-10)",
                ),
            );
        }
        let Some(display) = self.stations[station].display.as_mut() else {
            return Some(halt(
                cmd,
                "a 5250 datastream for a station with no display attached: the controller has \
                 nothing to hand it to",
            ));
        };
        // The display takes the write BEFORE it is answered: what it rejects is
        // answered with the negative response, in place of the +RSP a
        // definite-response write would otherwise get, so one request never has
        // two responses.
        let taken = display.write(&datastream);
        let mut write = LastWrite {
            conn: cmd.conn,
            th: piu.th,
            rh: piu.rh,
            ru_head: datastream.iter().take(3).copied().collect(),
            step: cmd.step,
            answered: !piu.exception_response(),
            rejected: false,
        };
        if let Err(r) = taken {
            // A station REJECTS a command it does not support (SA21-9247-06 names the sense
            // code with each command), and the controller carries that back to the host as
            // a negative response, which decides what follows.  The commands before the
            // rejected one stand; the client was not sent the write, and is repainted from
            // the display.
            let station_is = self.stations[station].display.as_ref().map(|d| d.describe()).unwrap_or_default();
            let sense = r.sense.to_be_bytes();
            let rsp = write.negative_response(&sense);
            self.notes.push(format!(
                "WS| step {} port {port}: the display REJECTED this write: {r}.  The station is \
                 {station_is}.  The negative response {} goes to the host on connection {} LSID \
                 {lsid:#04x}{}",
                cmd.step,
                hex(&rsp),
                cmd.conn,
                if piu.exception_response() { "" } else { ", in place of the +RSP" }
            ));
            self.queue_piu(due, rsp, port, format!("-RSP sense {:08X} (the display's) on LSID {lsid:#04x}", r.sense));
            write.answered = false;
            write.rejected = true;
            self.rejections.0 += 1;
            self.remember_write(station, write);
            let lu = self.stations[station].lu;
            self.notes.push(ConsoleEvent::Rejected {
                step: cmd.step,
                port,
                lu,
                sense: r.sense,
                why: r.reason.clone(),
            });
            return None;
        }

        // A definite-response write is answered with a +RSP and no RU; an
        // exception-response request gets NOTHING back.
        if !piu.exception_response() {
            let rsp = piu.positive_response(&[]);
            self.queue_piu(due, rsp, port, format!("+RSP(FMD write) on LSID {lsid:#04x}"));
        }

        // The write, narrated and handed to the machine as ONE structured line:
        // this is where a console client gets the panel.  The frame is TH+RH+RU
        // exactly as the display received it.
        let mut frame = Vec::with_capacity(5 + datastream.len());
        frame.extend_from_slice(&piu.th);
        frame.extend_from_slice(&piu.rh);
        frame.extend_from_slice(&datastream);
        self.notes.push(ConsoleEvent::Write {
            step: cmd.step,
            conn: cmd.conn,
            port,
            lu: self.stations[station].lu,
            lsid,
            kind: kind.map_or(WriteKind::Display, WriteKind::Read),
            definite: !piu.exception_response(),
            frame,
        });
        self.remember_write(station, write);
        if was_sysreq {
            // The client still shows the line and its field: a partial write would leave them.
            self.repaint(cmd.step, station, "a host write ended the system request state");
        }

        //  SA21-9247-06: the commands that clear an unserviced aid request, processed in the
        //  order the chain carries them -- so a repaint (Clear Unit + an unlocking Write To
        //  Display) clears a pending aid BEFORE any read later in the same chain could service
        //  it, which is the manual's own sequence.
        //  The KEYBOARD LOCK, modelled from the same chain (SA21-9247-06 2-39/2-40).
        if let Some(locked) = Self::keyboard_effect(&datastream) {
            let st = &mut self.stations[station];
            if st.kbd_locked != locked {
                st.kbd_locked = locked;
                st.kbd_locked_at = cmd.step;
                self.notes.push(format!(
                    "WS| step {} port {port}: the keyboard is now {} (SA21-9247-06 2-39/2-40, \
                     from this write's control bytes)",
                    cmd.step,
                    if locked { "LOCKED" } else { "UNLOCKED" }
                ));
            }
        }
        if let Some(why) = Self::clears_pending_aid(&datastream) {
            if let Some(lost) = self.stations[station].pending_aid.take() {
                self.notes.push(format!(
                    "WS| step {} port {port}: the pending aid {} was CLEARED by {why}",
                    cmd.step,
                    shown(&lost)
                ));
            }
        }

        match kind {
            // The device answers the WSF Query itself.
            Some(ReadKind::Query) => {
                let reply = self.stations[station].display.as_ref().map(|d| d.query_reply()).unwrap_or_default();
                if reply.is_empty() {
                    return Some(halt(cmd, "the display answered a WSF Query with no Query Reply"));
                }
                let piu = self.data_request(lsid, &reply);
                self.queue_piu(due + SAVESCR_GAP.value(), piu, port, "the WSF Query Reply".into());
            }
            // Save Screen — the station's own Restore image comes back.
            Some(ReadKind::SaveScreen) => {
                let image =
                    self.stations[station].display.as_mut().map(|d| d.save_image()).unwrap_or_default();
                if image.is_empty() {
                    return Some(halt(cmd, "the display answered a Save Screen with no image"));
                }
                // The image has to FIT the guest's Save buffer (0x1800, less
                // the two bytes the guest stamps into it): a larger image
                // silences the console for the rest of the run.  Never truncate:
                // a short datastream is a valid datastream that paints the wrong
                // screen.
                if image.len() > SAVE_IMAGE_MAX {
                    return Some(halt(
                        cmd,
                        &format!(
                            "the display's Save Screen image is {} bytes and the guest's \
                             Save buffer holds {}: sending it would overrun the buffer the \
                             guest restores from, and truncating it would restore the \
                             wrong screen.  The image encoder has to get this panel under \
                             the limit (display5250::build_save_image)",
                            image.len(),
                            SAVE_IMAGE_MAX
                        ),
                    ));
                }
                let n = image.len();
                let piu = self.data_request(lsid, &image);
                self.queue_piu(
                    due + SAVESCR_GAP.value(),
                    piu,
                    port,
                    format!(
                        "the Save Screen image, {n} bytes of datastream that rebuild the screen, \
                         replayed verbatim on a Restore (the guest sends back the reply bytes from \
                         its Save buffer + 2)"
                    ),
                );
            }
            // These are the writes that arm the display's read.  Read Text Screen is one
            // of them: it reaches here only on a station with Text Assist on, whose client
            // answers it (a station without rejects it above).
            Some(k @ (ReadKind::MdtFields | ReadKind::InputFields | ReadKind::Immediate | ReadKind::StructuredField)) => {
                self.stations[station].read_armed = true;
                self.stations[station].armed_by = Some(k);
                self.poll = Some(cmd.step + INPUT_POLL.value());
                //  SA21-9247-06 2-119: the read this chain queues SERVICES an aid that was
                //  kept pending, and the aid goes to the host "in the normal FM LU-LU flow".
                if let Some(rec) = self.stations[station].pending_aid.take() {
                    self.notes.push(format!(
                        "WS| step {} port {port}: the pending aid {} is SERVICED by this read \
                         ({k:?}) and goes to the host (SA21-9247-06 2-119)",
                        cmd.step,
                        shown(&rec)
                    ));
                    if let Some(d) = self.stations[station].display.as_mut() {
                        d.push_input(rec);
                    }
                }
            }
            // Read Screen — the CONTROLLER answers it out of the display, exactly
            // as it answers a Save Screen; forwarded as a plain write it would arm
            // nothing and the guest would wait for the screen image forever (F1
            // help would hang the console).
            Some(ReadKind::ReadScreen) => {
                let image =
                    self.stations[station].display.as_ref().map(|d| d.screen_image()).unwrap_or_default();
                if image.is_empty() {
                    return Some(halt(cmd, "the display answered a Read Screen with no image"));
                }
                let n = image.len();
                let piu = self.data_request(lsid, &image);
                self.queue_piu(
                    due + SAVESCR_GAP.value(),
                    piu,
                    port,
                    format!(
                        "the Read Screen image, {n} bytes of the display's regeneration buffer"
                    ),
                );
            }
            None => {}
        }
        None
    }

    /// Answer a request as it asks: its +RSP when a definite response is owed (with the
    /// pacing response on it when one is asked for), else an isolated pacing response when
    /// only that is asked for, else nothing.
    fn answer(&mut self, cmd: &Command<'_>, piu: &Piu<'_>, port: u16, what: &str) {
        let due = cmd.step + TRIGGER_DELAY.value();
        let lsid = piu.lsid();
        if !piu.exception_response() {
            let rsp = piu.positive_response(&[]);
            let why = format!(
                "+RSP({what}) on LSID {lsid:#04x}{}",
                if piu.pacing() { ", the pacing response on it" } else { "" }
            );
            self.queue_piu(due, rsp, port, why);
        } else if piu.pacing() {
            let ipr = piu.isolated_pacing_response();
            self.queue_piu(due, ipr, port, format!("the isolated pacing response on LSID {lsid:#04x}"));
        }
    }

    /// A write to a printer: SCS print data, answered as it asks (the system paces its
    /// printer sessions, so the answer carries the pacing response), and handed to the
    /// machine whole -- the RH carries the chain and bracket bits the print job is framed by.
    fn print_write(&mut self, cmd: &Command<'_>, piu: &Piu<'_>, station: usize) -> Option<Outcome> {
        let (port, lu) = (self.stations[station].station_port, self.stations[station].lu);
        self.answer(cmd, piu, port, "print data");
        let mut frame = Vec::with_capacity(5 + piu.ru.len());
        frame.extend_from_slice(&piu.th);
        frame.extend_from_slice(&piu.rh);
        frame.extend_from_slice(piu.ru);
        self.notes.push(format!(
            "WS| step {} port {port} LU {lu}: print data on LSID {:#04x}, RH {:02x} {:02x} {:02x}{}{}, \
             {} RU byte(s)",
            cmd.step,
            piu.lsid(),
            piu.rh[0],
            piu.rh[1],
            piu.rh[2],
            if piu.rh[2] & sna::BBI != 0 { " (begin bracket)" } else { "" },
            if piu.rh[2] & sna::EBI != 0 { " (end bracket)" } else { "" },
            piu.ru.len()
        ));
        self.notes.push(ConsoleEvent::Write {
            step: cmd.step,
            conn: cmd.conn,
            port,
            lu,
            lsid: piu.lsid(),
            kind: WriteKind::Print,
            definite: !piu.exception_response(),
            frame,
        });
        None
    }

    /// A host FMD on the SS-LU flow (SA21-9247-06 Figure 1-13: *"Message in EBCDIC
    /// characters from or to a display station"*, RQD, no CD).  2-127: *"Any
    /// replies sent on the SS-LU (FMD) session are posted on the error line"*.
    /// Narrated as a first sighting.
    fn sscp_fmd(&mut self, cmd: &Command<'_>, piu: &Piu<'_>, station: Option<usize>) -> Option<Outcome> {
        let port = station.map(|ix| self.stations[ix].station_port).unwrap_or(0);
        let due = cmd.step + TRIGGER_DELAY.value();
        if !piu.exception_response() {
            let rsp = piu.positive_response(&[]);
            self.queue_piu(due, rsp, port, format!("+RSP(SS-LU message) on LSID {:#04x}", piu.lsid()));
        }
        self.notes.push(format!(
            "WS| step {} a host message on the SS-LU flow, LSID {:#04x}, RH {:02x} {:02x} {:02x}, \
             RU {} -- posted on the error line (SA21-9247-06 2-127)",
            cmd.step,
            piu.lsid(),
            piu.rh[0],
            piu.rh[1],
            piu.rh[2],
            hex(piu.ru)
        ));
        let Some(station) = station else {
            self.no_device(cmd.step, piu.lsid(), "an SS-LU message");
            return None;
        };
        if let Some(d) = self.stations[station].display.as_mut() {
            d.post_error_line(piu.ru);
        }
        self.repaint(cmd.step, station, "a host message was posted on the error line");
        None
    }

    /// The system addressed an LU no device is attached at -- a device it
    /// configured earlier and remembers, or one a chassis stopped declaring.
    /// Narrated; nothing is shown anywhere.
    fn no_device(&mut self, step: u64, lsid: u8, what: &str) {
        self.notes.push(format!(
            "WS| step {step} LU {}: {what} on LSID {lsid:#04x} for a device that is not attached -- \
             answered, and shown on no display",
            lu_number(lsid)
        ));
    }

    /// Frame a record as a controller-originated data request: normal flow, the
    /// session's own LSID echoed, [`DATA_REQUEST_RH`].
    fn data_request(&self, lsid: u8, ru: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(5 + ru.len());
        v.push(sna::TH_NORMAL);
        v.push(lsid);
        v.extend_from_slice(DATA_REQUEST_RH.get());
        v.extend_from_slice(ru);
        v
    }

    /// The device `lu`'s one BOUND LU-LU session, as (connection, LSID), if there
    /// is exactly one.
    fn bound_session(&self, lu: u8) -> Option<(u32, u8)> {
        let lulu = 0xc0 | lu;
        let mut bound =
            self.sessions.iter().filter(|((_, l), s)| *l == lulu && **s == LuState::Bound).map(|(k, _)| *k);
        let first = bound.next()?;
        if bound.next().is_some() {
            return None;
        }
        Some(first)
    }

    /// The device `lu`'s ACTIVATED SS-LU session a system request message goes
    /// out on, as (connection, LSID): on the bound LU-LU session's connection
    /// when there is one, else the only one.
    fn sscp_session(&self, lu: u8) -> Option<(u32, u8)> {
        if let Some((conn, lulu)) = self.bound_session(lu) {
            let sib = 0x40 | lu_number(lulu);
            if self.sessions.get(&(conn, sib)) == Some(&LuState::Activated) {
                return Some((conn, sib));
            }
        }
        let mut act = self
            .sessions
            .iter()
            .filter(|((_, l), s)| *l == 0x40 | lu && **s == LuState::Activated)
            .map(|(k, _)| *k);
        let first = act.next()?;
        if act.next().is_some() {
            return None;
        }
        Some(first)
    }
}

impl Ioa for WorkstationIoa {
    /// The SNA sessions, the chains being assembled, the PIUs owed, the buffers inbound and
    /// every station with its display.
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        w.put(&self.retract_answer);
        w.bool(self.kbd_lock_enforce);
        w.u64(self.kbd_lock_would_refuse);
        w.put(&self.rejections);
        w.bool(self.rh_only_arms);
        w.u32(self.current_conn);
        w.count(self.stations.len());
        for s in &self.stations {
            s.save_state(w)?;
        }
        w.put(&self.next_id);
        w.put(&self.sessions);
        w.put(&self.chains);
        w.put(&self.queue);
        w.put(&self.buffers);
        w.put(&self.poll);
        w.put(&self.unexplained);
        w.put(&self.notes);
        w.put(&self.consumed_responses);
        w.u64(self.last_step);
        // Appended last, so a state written before it loads with the direction not held.
        w.put(&self.stations.iter().map(|s| s.holds_direction).collect::<Vec<bool>>());
        Ok(())
    }

    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.retract_answer = r.get()?;
        self.kbd_lock_enforce = r.bool()?;
        self.kbd_lock_would_refuse = r.u64()?;
        self.rejections = r.get()?;
        self.rh_only_arms = r.bool()?;
        self.current_conn = r.u32()?;
        let n = r.count()?;
        if n != self.stations.len() {
            return Err(r.error(&format!("{n} station(s) in the state, {} here", self.stations.len())));
        }
        for s in &mut self.stations {
            s.load_state(r)?;
        }
        self.next_id = r.get()?;
        self.sessions = r.get()?;
        self.chains = r.get()?;
        self.queue = r.get()?;
        self.buffers = r.get()?;
        self.poll = r.get()?;
        self.unexplained = r.get()?;
        self.notes = r.get()?;
        self.consumed_responses = r.get()?;
        self.last_step = r.u64()?;
        if r.remaining() > 0 {
            let held: Vec<bool> = r.get()?;
            if held.len() != self.stations.len() {
                return Err(r.error(&format!(
                    "{} station direction flag(s) in the state, {} station(s) here",
                    held.len(),
                    self.stations.len()
                )));
            }
            for (s, h) in self.stations.iter_mut().zip(held) {
                s.holds_direction = h;
            }
        }
        Ok(())
    }

    fn name(&self) -> String {
        format!(
            "2746 workstation IOA ({})",
            if self.stations.is_empty() {
                "no stations".to_string()
            } else {
                self.stations.iter().map(|s| s.describe()).collect::<Vec<_>>().join("; ")
            }
        )
    }

    /// The workstation connection opens with
    /// `0x0005/0x0003`, right after the `0x0aa3` activate.
    fn accepts(&self, selector: ServiceSelector) -> bool {
        selector == ServiceSelector::WORKSTATION
    }

    /// And the connection the service tools open to the console's activation: the IOP's
    /// `0x0005/0x0005` pair naming activation 0 ([`solstice_bus::ipcf::CONSOLE_ACTIVATION`])
    /// rather than the IOP itself.  The commands on it are this controller's (station up,
    /// the LD writes).
    fn accepts_open(&self, selector: ServiceSelector, activation: u32) -> bool {
        self.accepts(selector)
            || (selector == ServiceSelector::IOP_CONTROL
                && activation == solstice_bus::ipcf::CONSOLE_ACTIVATION)
    }

    fn command(&mut self, cmd: &Command<'_>, _data_in: &mut DataIn<'_>) -> Outcome {
        // Every response queued while handling this command belongs to the
        // connection it arrived on; the bus turns that into the router key.
        self.current_conn = cmd.conn;
        self.last_step = cmd.step;
        // A twinax command never carries a DATA-IN descriptor: every
        // controller→host PIU is a separate device-originated record.
        match cmd.code {
            // `0x0aa3` is an IOP-LEVEL
            // command on connection 1 / `IOP_CONTROL`, twice, before the
            // workstation connection is opened.  Nothing crosses from it to
            // the station or session tables, so answering it here would be
            // answering on a connection it was never sent on.
            code::ACTIVATE => halt(
                cmd,
                "0x0aa3 activate is NOT this controller's command: it arrives on connection 1, \
                 selector 0x0005/0x0005 (IOP_CONTROL), before the workstation connection opens, \
                 and is answered by whatever serves IOP_CONTROL, with status STATUS_ACTIVATE",
            ),
            code::STATION_UP => self.station_up(cmd),
            code::STATION_DOWN => self.station_down(cmd),
            code::LD_WRITE => self.ld_write(cmd),
            _ => halt(cmd, "not a decoded 2746 command"),
        }
    }

    /// An IPCF connection closed: its SNA sessions are gone with it.  Purge
    /// this connection's rows from the session table so a LATER connection that
    /// re-activates and re-binds the same LSID is the ONLY bound session
    /// [`bound_session`](WorkstationIoa::bound_session) can see (a new connection is a
    /// fresh table).
    ///
    /// A phase-3 IPL CYCLES the workstation connection after Sign On (one
    /// connection closes with no UNBIND of `0xc0`, the next opens and re-binds
    /// `0xc0`); without the purge two `Bound` rows would coexist, `bound_session`
    /// would return `None`, and every operator record on the new connection
    /// would be dropped.
    fn connection_closed(&mut self, conn: u32) {
        let before = self.sessions.len();
        self.sessions.retain(|(c, _), _| *c != conn);
        let purged = before - self.sessions.len();
        let open: Vec<u8> = self.chains.keys().filter(|(c, _)| *c == conn).map(|(_, l)| *l).collect();
        for lsid in open {
            self.drop_chain(conn, lsid, self.last_step, "its connection closed");
        }
        self.forget_writes(conn, None);
        // A read armed by one of those sessions can no longer be answered: the
        // LU that would frame the operator's record is gone.  (station_down
        // disarms the same way.)  A re-bound connection re-arms via its writes.
        for st in &mut self.stations {
            st.read_armed = false;
            st.armed_by = None;
            st.holds_direction = false;
        }
        self.notes.push(format!(
            "WS| connection {conn} closed: {purged} session(s) purged, station reads disarmed"
        ));
        // ... and with the read, the record that answered it: the same rule as
        // the UNBIND arm, for the close that carries no UNBIND (the phase-3 IPL
        // cycles the workstation connection on a live LU-LU).
        for ix in 0..self.stations.len() {
            self.discard_input(ix, None, &format!("connection {conn} closed"));
        }
        if purged > 0 {
            let step = self.last_step;
            self.availability_all(step, &format!("connection {conn} closed"));
        }
    }

    fn tick(&mut self, step: u64) -> Vec<InboundRecord> {
        self.last_step = step;
        // The operator direction: only while the display's read is armed.  A
        // record delivered otherwise is dropped silently by the guest.
        for ix in 0..self.stations.len() {
            if !self.stations[ix].read_armed {
                continue;
            }
            let Some(record) = self.stations[ix].display.as_mut().and_then(|d| d.take_input()) else {
                continue;
            };
            let lu = self.stations[ix].lu;
            let Some((conn, lsid)) = self.bound_session(lu) else {
                self.unexplained.push(format!(
                    "step {step}: an operator record on port {} LU {lu} with no single BOUND \
                     LU-LU session (LSID {:#04x}) to frame it on",
                    self.stations[ix].station_port,
                    0xc0 | lu
                ));
                continue;
            };
            let piu = self.data_request(lsid, &record.to_ru());
            let port = self.stations[ix].station_port;
            let by = self.stations[ix].armed_by;
            self.stations[ix].read_armed = false;
            self.stations[ix].armed_by = None;
            self.queue_typed(
                conn,
                step + INPUT_DELAY.value(),
                piu,
                port,
                format!("the operator's record (AID {:#04x}) answering the {by:?} read", record.aid),
            );
        }
        // Keep asking while any station still has a read outstanding.  A look already set
        // for later -- the first look an arming write set (INPUT_POLL), or the backstop --
        // stands; once it has come, the next is the backstop's.
        let first_look = self.poll.filter(|&at| at > step);
        self.poll = self
            .stations
            .iter()
            .any(|s| s.read_armed)
            .then(|| first_look.unwrap_or(step + INPUT_BACKSTOP.value()));

        // What has come due.
        let mut out = Vec::new();
        while let Some(p) = self.queue.first() {
            if p.due > step {
                break;
            }
            let p = self.queue.remove(0);
            let buffer = compose_buffer(&p.piu, p.port.max(BUFFER_PORT_INDEX.value()));
            let msgdata = compose_msgdata(buffer.len());
            // The two ADDRESSING words of `msgdata` stay zero here on purpose:
            // the page token and the router key are BUS-level facts, and the bus
            // fills them from its own IOMMU window and its own connection table.
            // The controller composes the PIU; the bus addresses it.
            out.push(InboundRecord {
                class: RECORD_CLASS.value(),
                mtype: RECORD_TYPE.value(),
                msgdata,
                buffer: buffer.clone(),
                spill: Vec::new(),
                conn: p.conn,
                why: p.why.clone(),
                from_unit: None,
                answer: None,
            });
            // What an operator typed is never written down: a password field is part of it.
            let bytes = if p.typed {
                let head = p.piu.len().min(TYPED_HEAD);
                format!(
                    "{} +{} typed byte(s)",
                    p.piu[..head].iter().map(|b| format!("{b:02x}")).collect::<String>(),
                    p.piu.len() - head
                )
            } else {
                p.piu.iter().map(|b| format!("{b:02x}")).collect::<String>()
            };
            self.notes.push(format!(
                "WS| step {step} inbound record composed: {}  PIU {} bytes {bytes}",
                p.why,
                p.piu.len(),
            ));
            self.buffers.push(InboundBuffer {
                bytes: buffer,
                piu: p.piu,
                port: p.port,
                why: p.why,
            });
        }
        out
    }

    /// The records composed and owed to the guest: work.  The looks at an armed display
    /// are [`Ioa::next_poll`]'s.
    fn next_deadline(&self) -> Option<u64> {
        self.queue.first().map(|p| p.due)
    }

    /// The next look at a display whose read is armed, on the chance the operator's record
    /// is there: a poll, not work, so a read that stays armed leaves the bus idle.
    fn next_poll(&self) -> Option<u64> {
        self.poll
    }

    fn drain_notes(&mut self) -> Vec<Note> {
        self.notes.take()
    }
}

/// The same `Shared` wrapper `testing.rs` gives [`crate::StorageIoa`], so a
/// test can hand the bus a controller and keep watching it.  It lives here
/// rather than in `testing` because the orphan rule puts it in this crate.
impl Ioa for crate::testing::Shared<WorkstationIoa> {
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        self.0.borrow().save_state(w)
    }
    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.0.borrow_mut().load_state(r)
    }
    fn name(&self) -> String {
        self.0.borrow().name()
    }
    fn accepts(&self, selector: ServiceSelector) -> bool {
        self.0.borrow().accepts(selector)
    }
    fn accepts_open(&self, selector: ServiceSelector, activation: u32) -> bool {
        self.0.borrow().accepts_open(selector, activation)
    }
    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.0.borrow_mut().command(cmd, data_in)
    }
    fn tick(&mut self, step: u64) -> Vec<InboundRecord> {
        self.0.borrow_mut().tick(step)
    }
    fn next_deadline(&self) -> Option<u64> {
        self.0.borrow().next_deadline()
    }
    fn next_poll(&self) -> Option<u64> {
        self.0.borrow().next_poll()
    }
    fn connection_opened(&mut self, conn: u32, selector: ServiceSelector, unit: Option<u16>) -> Option<String> {
        self.0.borrow_mut().connection_opened(conn, selector, unit)
    }
    fn connection_closed(&mut self, conn: u32) {
        // Forward EVERY trait method: a wrapper that forwards all but one
        // silently runs the default for that one (a close that reaches the
        // wrapper and never the controller leaves a stale binding).
        self.0.borrow_mut().connection_closed(conn)
    }
    fn drain_notes(&mut self) -> Vec<Note> {
        self.0.borrow_mut().drain_notes()
    }
}

// ----------------------------------------------------------------- helpers

fn halt(cmd: &Command<'_>, why: &str) -> Outcome {
    Outcome::Halt(format!(
        "2746 workstation IOA: {why} — command {:#06x} on service {:#06x}/{:#06x} (connection {}), \
         block {}{}",
        cmd.code,
        cmd.selector.service,
        cmd.selector.qualifier,
        cmd.conn,
        hex(cmd.block),
        if cmd.data_out.is_empty() {
            String::new()
        } else {
            format!(", DATA-OUT {}", hex(cmd.data_out))
        }
    ))
}

/// How much of a PIU that carries an operator's record is narrated: the TH and RH (5 bytes),
/// then the record's cursor and aid (3).
const TYPED_HEAD: usize = 8;

/// An operator record as the controller narrates it: the cursor and the aid, then how many
/// field bytes followed -- never what was typed (a password field is one of them).
fn shown(record: &Inbound) -> String {
    let ru = record.to_ru();
    format!("{} +{} field byte(s)", hex(&ru[..ru.len().min(3)]), ru.len().saturating_sub(3))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}


// -- the state file (`solstice_formats::state`)
use solstice_formats::state::{Reader, StateError, Writer};

solstice_formats::state_enum!(LuState { None, Activated, Bound });
solstice_formats::state_enum!(RetractAnswer { Record, None, Null });
solstice_formats::state_struct!(InboundBuffer { bytes, piu, port, why });
solstice_formats::state_struct!(LastWrite { conn, th, rh, ru_head, step, answered, rejected });
solstice_formats::state_struct!(Pending { due, piu, port, conn, why, typed });
solstice_formats::state_struct!(Chain { port, th, first_rh, ru, elements, began });

impl Station {
    /// A station's state; its display's (when it has one) after, which must be there or not as
    /// it is here.
    fn save_state(&self, w: &mut Writer) -> Result<(), StateError> {
        w.u16(self.station_port);
        w.u8(self.lu);
        w.bool(self.turn_returned);
        w.put(&self.id);
        w.bool(self.up);
        w.bool(self.read_armed);
        w.put(&self.armed_by);
        w.put(&self.pending_aid);
        w.bool(self.kbd_locked);
        w.u64(self.kbd_locked_at);
        w.put(&self.sysreq);
        w.put(&self.writes);
        w.bool(self.printer);
        w.bool(self.display.is_some());
        if let Some(d) = &self.display {
            d.save_state(w)?;
        }
        Ok(())
    }

    fn load_state(&mut self, r: &mut Reader) -> Result<(), StateError> {
        let (port, lu) = (r.u16()?, r.u8()?);
        if (port, lu) != (self.station_port, self.lu) {
            return Err(r.error(&format!(
                "station {port}.{lu} in the state is {}.{} here",
                self.station_port, self.lu
            )));
        }
        self.turn_returned = r.bool()?;
        self.id = r.get()?;
        self.up = r.bool()?;
        self.read_armed = r.bool()?;
        self.armed_by = r.get()?;
        self.pending_aid = r.get()?;
        self.kbd_locked = r.bool()?;
        self.kbd_locked_at = r.u64()?;
        self.sysreq = r.get()?;
        self.writes = r.get()?;
        self.printer = r.bool()?;
        let has = r.bool()?;
        match (&mut self.display, has) {
            (Some(d), true) => d.load_state(r)?,
            (None, false) => {}
            (d, _) => {
                return Err(r.error(&format!(
                    "station {port}.{lu} has {} display here and {} in the state",
                    if d.is_some() { "a" } else { "no" },
                    if has { "one" } else { "none" }
                )))
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_response_echoes_the_requests_th_and_never_declares_an_lsid() {
        // The request's own TH is echoed: a telnet-attached display's LSID 0x41 answers 3d 41.
        let wire = [0x3d, 0x41, 0x6b, 0x80, 0x00, 0x0d, 0x01, 0x01];
        let piu = Piu::parse(&wire).unwrap();
        assert_eq!(piu.lsid(), 0x41);
        assert_eq!(
            piu.positive_response(RSP_ACTLU_RU.get()),
            vec![0x3d, 0x41, 0xeb, 0x80, 0x00, 0x0d, 0x01, 0x01, 0x00, 0x84, 0x80, 0x00, 0x00]
        );
    }

    #[test]
    fn the_buffer_walk_ends_where_activate_expects_it() {
        // 0x0050 for a 31-byte PIU.
        assert_eq!(buffer_len(31), 0x50);
        let b = compose_buffer(&[0u8; 31], 1);
        assert_eq!(b.len(), 0x50);
        assert_eq!(&b[0x00..0x02], &[0x10, 0x00]);
        assert_eq!(&b[0x18..0x1c], &[0x30, 0x00, 0x00, 0x0c]);
        assert_eq!(&b[0x1e..0x20], &[0x4d, 0x10]);
        assert_eq!(&b[0x20..0x22], &[0x00, 0x1f]);
        assert_eq!(&b[0x26..0x28], &[0x00, 0x01]);
        assert_eq!(&b[0x28..0x2c], &[0x70, 0x00, 0x00, 0x1f]);
    }

    #[test]
    fn session_control_is_the_category_bits_and_the_retract_is_not() {
        assert!(sna::is_session_control(0x6b));
        assert!(!sna::is_session_control(0x03));
        assert!(!sna::is_session_control(0x4b));
    }

    #[test]
    fn an_lsid_names_its_half_of_the_session_pair() {
        assert_eq!(lu_kind(0x40), LuKind::SscpLu);
        assert_eq!(lu_kind(0x41), LuKind::SscpLu);
        assert_eq!(lu_kind(0xc0), LuKind::LuLu);
        assert_eq!(lu_kind(0x00), LuKind::SscpPu);
        assert_eq!(lu_number(0x41), 1);
        assert_eq!(lu_number(0xc0), 0);
    }

    #[test]
    fn every_declaration_carries_a_source() {
        let d = declarations();
        assert!(d.len() >= 19);
        for (name, _value, source) in d {
            assert!(!source.is_empty(), "{name} has no source");
        }
    }

    /// A Write To Display's orders are not commands.  An address in row 4 spells `04 11`,
    /// `04 40`, `04 20` and `04 50` with its column, and the bytes after it would be the
    /// control bytes.
    #[test]
    fn an_address_in_row_4_neither_moves_the_keyboard_lock_nor_clears_an_aid() {
        // CC1 00, CC2 00: this write says nothing of the keyboard.  Then SBA (4, 17), an
        // attribute (as CC1 it would lock) and text.
        let quiet = [0x04, 0x11, 0x00, 0x00, 0x11, 0x04, 0x11, 0x20, 0xc1, 0xc2];
        assert_eq!(WorkstationIoa::keyboard_effect(&quiet), None);
        // The same after an unlocking write: it stays unlocked.
        let unlocks = [0x04, 0x11, 0x00, 0x08, 0x11, 0x04, 0x11, 0x20, 0xc1, 0xc2];
        assert_eq!(WorkstationIoa::keyboard_effect(&unlocks), Some(false));
        // And after a locking one, text whose second byte has `08` on does not unlock.
        let locks = [0x04, 0x11, 0x20, 0x00, 0x13, 0x04, 0x11, 0x02, 0x04, 0x11, 0xc8, 0x11, 0x04, 0x11, 0x20, 0xc8];
        assert_eq!(WorkstationIoa::keyboard_effect(&locks), Some(true));
        for col in [0x40, 0x20, 0x50] {
            for order in [0x11, 0x13] {
                let ds = [0x04, 0x11, 0x00, 0x00, order, 0x04, col, 0xc1];
                assert_eq!(WorkstationIoa::clears_pending_aid(&ds), None, "order {order:#04x} to (4, {col})");
            }
            let repeat = [0x04, 0x11, 0x00, 0x00, 0x02, 0x04, col, 0x40];
            assert_eq!(WorkstationIoa::clears_pending_aid(&repeat), None, "a repeat to (4, {col})");
        }
        // SBA (4, 17), an attribute and `c8`: as control bytes they would be an unlock.
        assert_eq!(WorkstationIoa::clears_pending_aid(&[0x04, 0x11, 0x00, 0x00, 0x11, 0x04, 0x11, 0x20, 0xc8]), None);
        // A header and transparent data are taken by their lengths.
        assert_eq!(WorkstationIoa::clears_pending_aid(&[0x04, 0x11, 0x00, 0x00, 0x01, 0x02, 0x04, 0x40, 0x10, 0x00, 0x02, 0x04, 0x50]), None);
    }

    #[test]
    fn a_repaint_while_the_keyboard_is_locked_leaves_it_locked() {
        // the last panel unlocked (CC2 18) and armed a read; a status screen since locked it
        let image = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc1, 0x04, 0x52, 0x00, 0x00];
        assert_eq!(WorkstationIoa::kept_locked(image), [0x04, 0x40, 0x04, 0x11, 0x00, 0x10, 0x11, 0x01, 0x01, 0xc1]);
        // the alternate space's Clear Unit carries a byte; an image with no read keeps its end
        let wide = vec![0x04, 0x20, 0x00, 0x04, 0x11, 0x00, 0x08, 0x11, 0x04, 0x11, 0xc1];
        assert_eq!(WorkstationIoa::kept_locked(wide), [0x04, 0x20, 0x00, 0x04, 0x11, 0x00, 0x00, 0x11, 0x04, 0x11, 0xc1]);
    }

    #[test]
    fn the_commands_of_a_chain_still_move_the_lock_and_clear_an_aid() {
        assert_eq!(WorkstationIoa::keyboard_effect(&[0x04, 0x11, 0x20, 0x00]), Some(true));
        assert_eq!(WorkstationIoa::keyboard_effect(&[0x04, 0x11, 0x20, 0x08]), Some(false), "byte 1 is processed first");
        // The last Write To Display of the chain wins, across the first one's orders.
        assert_eq!(WorkstationIoa::keyboard_effect(&[0x04, 0x11, 0x00, 0x08, 0x11, 0x01, 0x01, 0xc1, 0x04, 0x11, 0x20, 0x00]), Some(true));
        assert_eq!(WorkstationIoa::keyboard_effect(&[0x04, 0x52, 0x00, 0x00]), None);
        // a Clear Unit locks (2-9); the Write To Display after it decides
        assert_eq!(WorkstationIoa::keyboard_effect(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x10]), Some(true), "a status screen");
        assert_eq!(WorkstationIoa::keyboard_effect(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18]), Some(false), "a panel");
        assert_eq!(WorkstationIoa::keyboard_effect(&[0x04, 0x20, 0x00]), Some(true), "Clear Unit Alternate");
        assert!(WorkstationIoa::clears_pending_aid(&[0x04, 0x40]).unwrap().contains("Clear Unit"));
        assert!(WorkstationIoa::clears_pending_aid(&[0x04, 0x20, 0x00]).unwrap().contains("Alternate"));
        assert!(WorkstationIoa::clears_pending_aid(&[0x04, 0x11, 0x00, 0x00, 0xc1, 0x04, 0x50]).unwrap().contains("Format Table"));
        assert!(WorkstationIoa::clears_pending_aid(&[0x04, 0x11, 0x00, 0x08]).unwrap().contains("unlocks"));
        assert_eq!(WorkstationIoa::clears_pending_aid(&[0x04, 0x11, 0x00, 0x00, 0x04, 0x62, 0x00, 0x00, 0x04, 0x02]), None, "Read Screen and Save clear nothing");
    }
}
