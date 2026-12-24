//! The LAN port's link stations: the system's commands for them on the LLC layer's data
//! connection, and the records they send up.  The LLC type 2 procedure itself is
//! [`super::llc2`]; this is where it meets the system and the wire.
//!
//! The command the port takes, the response block it ends each with, the records it
//! composes.  A response block `{+0 status, +4 ...}` reaches the host as the op-end's status
//! and, from `+4` on, its reply blob ([`super::response_blob`]).
//!
//! Decoded here:
//!
//! - `0x0c0a` open a link station (type 4, new, on an LLC type 2 SAP): completes at once,
//!   blob `{+6 0xcc0a, +8 the station's handle 0xd3e2nnnn, +0x0c the system's correlator}`.
//! - `0x0c0b` close a link station (by the system's correlator, type 1, or by handle, 2):
//!   completes at once, blob `{+6 0xcc0b, +0x0a the type, +0x0c the correlator or handle}`.
//! - `0x0c20` send an XID command carrying the system's XID (station form, `+6` 0, `+7` 0):
//!   completes when the XID response arrives, blob `{+6 0xcc20, +8 the command's +0x0c
//!   correlator, +0x0c u16 the response's length}`, the response's information field as
//!   DATA-IN; `0x45002420` when the retries run out.
//! - `0x0d00` connect (SABME): completes when UA arrives, blob `{+6 0xcd00, +8 the
//!   station's correlator}`; `0x45002a5b` when the retries run out, `0x27002a5a` on DM.
//! - `0x0d01` disconnect (DISC): completes when UA arrives, blob `{+6 0xcd01, +8 the
//!   correlator}`; `0x27002a5a` on DM, `0x45002a5b` when the retries run out.  While a
//!   `0x0d00` is out the port ends it (and the sends) `0x33002a5c` and sends DISC.
//! - `0x0d10` send I-frames: entries `{+0 0x000c, +2 0x0d10, +4 u16 the I-field's length,
//!   +8 the station's handle}`, the I-fields in DATA-OUT in order; completes when the remote
//!   station has acknowledged every one of them, blob `{+6 0xcd10, +8 the correlator, +0x0c
//!   u16 the entries acknowledged}` (ended otherwise: `+8` 0 and the entries acknowledged so
//!   far).  The system's recovery of the station follows `0x4d01`/`0x4d1a`, not the send's
//!   status: the PIU of a send that fails is lost.
//! - `0x4d10` up: an I-field received, `{+0 0x0010, +2 0x4d10, +4 u16 its length, +8 the
//!   station's correlator}` and the I-field as the record's data.
//! - `0x4d01` up: a station went down, `{+0 0x0010, +2 0x4d01, +8 the correlator, +0x0c u32
//!   the reason}` ([`super::llc2::Why::reason`]).
//! - `0x4d1a` up: a frame rejected (type 1), `{+0 0x001c, +2 0x4d1a, +6 u16 1, +8 the
//!   correlator, +0x0c u32 the status the station's sends ended with}`: `0x47002a6a` the port
//!   sent FRMR (`0x47002a7d` for an I-field too long), `0x47002a6c` the remote did.  A
//!   FRMR received: DISC, and its UA takes the station down
//!   (`0x4d01` reason 5; no answer, 3).  A FRMR sent: the station waits for the remote to
//!   reset or disconnect, and gives up after N2 resends (DISC, reason 3).
//!
//! - `0x0c0c` modify a station: the fields its change mask names, checked as a new
//!   station's; completes at once, blob `{+6 0xcc0c, +8 the correlator}`.
//! - `0x4c20` up: an XID command from the remote (kind 1 a station the system opened, by
//!   its correlator; kind 2 one the port made for a remote that called in, by its handle),
//!   a request the system answers: its answer ([`LanIoa::xid_answer`]) sends the XID
//!   response.
//! - `0x4d00` up: a SABME for a station not connecting, a request the system answers:
//!   action 0 takes the connection (UA), another refuses it (DM).
//! - `0x0d12` send PIUs the port cuts into FID2 segments (what the system uses on its
//!   segmenting stations): completes as `0x0d10` does, its blob `{+6 0xcd12, +8 0, +0x0c u16
//!   the first entry not wholly acknowledged, +0x0e u16 its segments acknowledged}`.
//!
//! - `0x0d50` local busy: `{+0 0x000d, +2 0x0d50, +8 the station's handle, +0x0c u8 1 set / 0
//!   clear}`; RNR while busy, RR when cleared; completes at once, blob
//!   `{+6 0xcd50, +8 the correlator}`.
//! - `0x4d50` up: the REMOTE station's busy state changed (RNR received: `+0x0c` 1; RR, REJ or
//!   an I-frame answering a poll: 0), `{+0 0x0010, +2 0x4d50, +8 the correlator, +0x0c u8}`.
//! - `0x0740` unnumbered information by SAP and station (what HPR sends on SAP C8): entries
//!   of [`UI_SEND_ENTRY_LEN`] bytes `{+0 0x0014, +2 0x0740, +4 u16 the length, +8 the SAP's
//!   handle, +0x0c the station's handle, +0x10 u8 the DSAP}`, the data in DATA-OUT in order;
//!   a UI frame from the SAP to the DSAP at the station's remote address, held while the
//!   station is remote-busy or polling; completes `{+6 0xc740, +8 the SAP's correlator,
//!   +0x0c u16 the entries sent}`.
//!
//! Refusals: what the port refuses in `0x0c0a`, `0x0c0b`, `0x0c0c`, `0x0c20`, `0x0d00`,
//! `0x0d01`, `0x0d10`, `0x0d12`, `0x0d50` and `0x0740` ends with its status and its response
//! block's blob, by the path an answer takes ([`LanIoa::refuse`]); each status is a declared
//! value with its source.  The system logs such a refusal and recovers the station (a 0x33
//! status) or the line (0x43 and up).  A block of another length ([`STATUS_BAD_BLOCK`])
//! halts: the system never builds one, so it says the port misread the command.
//!
//! Not decoded, and halting when met (the system sends neither): the adapter's own XID
//! (`0x0c20` `+7` 1) and SAP-level XID/TEST (`+6` 1).

use crate::control::AUTOSEND_HEADER_LEN;
use crate::workstation::msgdata;
use solstice_bus::declared::Declared;
use solstice_bus::ioa::{Command, Completion, InboundRecord, Outcome, Reply, Taken};
use solstice_bus::ring::REPLY_BLOB_LEN;
use solstice_bus::rrcb::DataIn;

use super::llc2::{self, Event as LsEvent, LinkStation, LsParams, PortDefaults, Refusal, Reject, Why};
use super::{short_data_in, up_record, up_request, LanIoa, FAILED, STATUS_PORT_CLEAN};

/// An open SAP as the link stations see it: its number, its LLC types (`kind` 3 takes link
/// stations), the entry's flags, the system's correlator for it and the connection that opened it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StationSap {
    pub sap: u8,
    pub kind: u8,
    pub flags: u16,
    pub correlator: u32,
    pub conn: u32,
}

/// What the link stations need of the LAN port they run in: its open SAPs, its station address,
/// its wire and its trace.  The RISC 2723's [`LanIoa`] is one; any port whose system speaks the
/// same link-station records (the CISC 2617's) is another.  The station layer's records up are
/// the RISC transport's ([`up_record`], [`up_request`]); a port with another envelope takes them
/// apart ([`crate::control::autosend_parts`]).
pub trait StationPort {
    /// The open SAP a SAP handle (`0xe2c1d7nn`) names.
    fn sap(&self, handle: u32) -> Option<StationSap>;
    /// Every open SAP.
    fn saps(&self) -> Vec<StationSap>;
    /// A UI frame of `bytes` bytes went from SAP `sap`: its statistics count it.
    fn sap_sent(&mut self, sap: u8, bytes: usize);
    /// The port's station address.
    fn address(&self) -> [u8; 6];
    /// A frame to the wire (`what` for the trace): whether it went.
    fn transmit(&mut self, frame: &[u8], step: u64, what: &str) -> bool;
    /// A frame the stations took, for the communications trace.
    fn trace_received(&mut self, frame: &[u8], step: u64);
    /// A frame the stations dropped, counted.
    fn dropped(&mut self);
    /// A line of the port's trace.
    fn note(&mut self, line: String);
}

/// A station command refused: its trace line ([`FAILED`]) and its op-end.
fn refuse(p: &mut dyn StationPort, cmd: &Command<'_>, status: u32, reply: Reply, why: impl std::fmt::Display) -> Outcome {
    p.note(format!("{FAILED}step {} {:#06x} refused {status:#010x}: {why}", cmd.step, cmd.code));
    Outcome::CompleteWith { status, reply }
}

/// [`refuse`] for the expected end of a race the protocol allows (a send meeting a link the partner has just taken down, an open meeting a remote that called in first): its trace line not a [`FAILED`] one.
fn refuse_expected(p: &mut dyn StationPort, cmd: &Command<'_>, status: u32, reply: Reply, why: impl std::fmt::Display) -> Outcome {
    p.note(format!("LAN| step {} {:#06x} refused {status:#010x}: {why}", cmd.step, cmd.code));
    Outcome::CompleteWith { status, reply }
}

impl StationPort for LanIoa {
    fn sap(&self, handle: u32) -> Option<StationSap> {
        self.sap_of(handle).map(|s| StationSap { sap: s.sap, kind: s.kind, flags: s.flags, correlator: s.correlator, conn: s.conn })
    }
    fn saps(&self) -> Vec<StationSap> {
        self.saps.iter().map(|s| StationSap { sap: s.sap, kind: s.kind, flags: s.flags, correlator: s.correlator, conn: s.conn }).collect()
    }
    fn sap_sent(&mut self, sap: u8, bytes: usize) {
        if let Some(s) = self.saps.iter_mut().find(|s| s.sap == sap) {
            s.stats.frames_sent = s.stats.frames_sent.wrapping_add(1);
            s.stats.bytes_sent = s.stats.bytes_sent.wrapping_add(bytes as u32);
        }
    }
    fn address(&self) -> [u8; 6] {
        LanIoa::address(self)
    }
    fn transmit(&mut self, frame: &[u8], step: u64, what: &str) -> bool {
        LanIoa::transmit(self, frame, step, what)
    }
    fn trace_received(&mut self, frame: &[u8], step: u64) {
        self.trace.received(frame, step);
    }
    fn dropped(&mut self) {
        self.frames_dropped += 1;
    }
    fn note(&mut self, line: String) {
        self.notes.push(line);
    }
}

/// The 2723's own entries to its link stations: each lends the port's [`Stations`] out for the
/// call, the port itself the [`StationPort`] they run in.
impl LanIoa {
    fn with_stations<T>(&mut self, f: impl FnOnce(&mut Stations, &mut dyn StationPort) -> T) -> T {
        let mut st = std::mem::take(&mut self.stations);
        let r = f(&mut st, self);
        self.stations = st;
        r
    }

    pub(super) fn station_command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.with_stations(|st, p| st.station_command(p, cmd, data_in))
    }

    pub(super) fn station_frame(&mut self, frame: &[u8], step: u64) -> Option<Vec<InboundRecord>> {
        self.with_stations(|st, p| st.station_frame(p, frame, step))
    }

    pub(super) fn station_record_taken(&mut self, t: &Taken<'_>) {
        self.with_stations(|st, p| st.station_record_taken(p, t))
    }

    /// The system's answer to a `0x4c20` ([`Stations::xid_answer`]).
    pub fn xid_answer(&mut self, ext: &[u8], data: &[u8], step: u64) {
        self.with_stations(|st, p| st.xid_answer(p, ext, data, step))
    }

    pub(super) fn stations_tick(&mut self, step: u64) -> Vec<InboundRecord> {
        self.with_stations(|st, p| st.stations_tick(p, step))
    }

    pub(super) fn stations_closed(&mut self, conn: u32) {
        self.stations.stations_closed(conn)
    }
}

/// `0x0c0a`: open (type 4) or modify (type 2) a link station.  Block `0x10` bytes: `+4
/// u16` the parameter block's length (DATA-OUT, [`llc2::param_off`]), `+6 u16` the type,
/// `+8 u32` the SAP's handle (type 4) or the station's (type 2), `+0x0c u32` the system's
/// correlator for the station.
pub const OPEN_STATION: u16 = 0x0c0a;
/// `0x0c0b`: close a link station.  Block `0x10`: `+6 u16` 1 (by the system's correlator
/// at `+8`) or 2 (by the station's handle at `+8`), `+0x0c` the SAP's handle.
pub const CLOSE_STATION: u16 = 0x0c0b;
/// `0x0c0c`: modify a link station (`LanIoa::modify_station`).
pub const MODIFY_STATION: u16 = 0x0c0c;
/// `0x0c20`: XID or TEST.  Block `0x10`: `+4 u16` the information field's length
/// (DATA-OUT), `+6 u8` 0 = on a station / 1 = from a SAP, `+7 u8` (station form) 0 = an XID
/// carrying the system's field / 1 = the adapter's own LLC XID, `+8` the station's handle,
/// `+0x0c u32` the system's correlator for this command.
pub const XID_TEST: u16 = 0x0c20;
/// `0x0d00`: connect (SABME).  Block `0x0c`: `+8` the station's handle.
pub const CONNECT: u16 = 0x0d00;
/// `0x0d01`: disconnect (DISC).  Block `0x0c`: `+8` the station's handle.
pub const DISCONNECT: u16 = 0x0d01;
/// `0x0d10`: send I-frames (entries of [`SEND_ENTRY_LEN`] bytes, see the module notes).
pub const SEND: u16 = 0x0d10;
/// `0x0d12`: send PIUs the port segments ([`SEND_SEGMENTED_ENTRY_LEN`], [`segment_piu`]).
pub const SEND_SEGMENTED: u16 = 0x0d12;
/// `0x0d50`: enter or leave local busy.  Block `0x0d` bytes (another length is refused,
/// [`STATUS_BAD_BLOCK`]): `+8` the station's handle, `+0x0c u8` 1 enter / 0 leave
/// (another value [`STATUS_BAD_BUSY_FLAG`]).
pub const LOCAL_BUSY: u16 = 0x0d50;
pub const LOCAL_BUSY_BLOCK_LEN: usize = 0x0d;
/// `0x0740`: unnumbered information from a SAP by a link station (see the module notes).
pub const UI_SEND: u16 = 0x0740;
pub const UI_SEND_ENTRY_LEN: usize = 0x14;
pub const SEND_ENTRY_LEN: usize = 0x0c;
/// `0x0d12` entries: `{+0 0x0018, +2 0x0d12, +4 u32 the RU's length, +8 the station's handle,
/// +0x0c the PIU's TH (6 bytes), +0x12 its RH (3)}`, the RUs in DATA-OUT in order (e.g.
/// `00180d12 00000003 d3e20000 2d0001000000 830100 000000` with RU `600000`).
pub const SEND_SEGMENTED_ENTRY_LEN: usize = 0x18;

/// A PIU as I-fields on a segmenting station (`0x0d12`, segment = the largest I-field
/// less 9): the first carries the TH and RH and as much RU as a segment holds, the rest the
/// TH and the next RU bytes; TH byte 0's mapping field says which (only 0x0c, first 0x08,
/// middle 0x00, last 0x04).  Reference: SNA Formats, GA27-3136, the FID2 transmission
/// header and its mapping field (docs/references.md).
pub fn segment_piu(th: [u8; 6], rh: [u8; 3], ru: &[u8], segment: usize) -> Vec<Vec<u8>> {
    let mut chunks: Vec<&[u8]> = ru.chunks(segment).collect();
    if chunks.is_empty() {
        chunks.push(&[]);
    }
    let n = chunks.len();
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let mpf = match (i == 0, i + 1 == n) {
                (true, true) => 0x0c,
                (true, false) => 0x08,
                (false, true) => 0x04,
                (false, false) => 0x00,
            };
            let mut f = th.to_vec();
            f[0] = f[0] & !0x0c | mpf;
            if i == 0 {
                f.extend_from_slice(&rh);
            }
            f.extend_from_slice(c);
            f
        })
        .collect()
}

/// A `0x4d12` record for the host on `conn`: the RU in line when the whole buffer fits the
/// record's page (an RU of at most 0xfc4 bytes), else out of line -- the port names
/// a long PIU's RU with one out-of-line data descriptor per page of the storage the system
/// gave, which the bus writes ([`InboundRecord::spill`]); `+4` the RU's length either way.
/// A buffer of the whole page (an RU of 0xfbd..0xfc4 bytes) the bus sends out of line too:
/// the system takes no message that fills its page ([`solstice_bus::bus::IN_LINE_MAX`]).
pub fn piu_record(block: &[u8], ru: Vec<u8>, conn: u32, why: String) -> InboundRecord {
    let in_line = |n: usize| (n + 4 + 7) & !7;
    if AUTOSEND_HEADER_LEN + in_line(block.len()) + in_line(ru.len()) <= solstice_bus::iommu::PAGE_LEN {
        return up_record(block, &ru, conn, why);
    }
    let mut r = up_record(block, &[], conn, why);
    // The header and the request alone: the empty in-line data record goes.
    r.buffer.truncate(AUTOSEND_HEADER_LEN + in_line(block.len()));
    r.msgdata[msgdata::MLEN..msgdata::MLEN + 2].copy_from_slice(&(r.buffer.len() as u16).to_be_bytes());
    r.spill = ru;
    r
}

/// The null SAP and the global SAP: frames to them are the port's to answer (TEST, XID).
pub const NULL_SAP: u8 = 0x00;
pub const GLOBAL_SAP: u8 = 0xff;
/// The largest XID information field the port carries either way (the `0x0c20` check;
/// the system offers a 0x100-byte DATA-IN for the response).
pub const XID_MAX_LEN: usize = 0x100;

/// Every command this module takes.
pub fn is_station_command(code: u16) -> bool {
    matches!(
        code,
        OPEN_STATION | CLOSE_STATION | MODIFY_STATION | XID_TEST | CONNECT | DISCONNECT | SEND | SEND_SEGMENTED | LOCAL_BUSY | UI_SEND
    )
}

/// A link station's handle: EBCDIC "LS" and the station's slot.
pub const STATION_HANDLE_PREFIX: Declared<u32> = Declared::new(
    0xd3e2_0000,
    "required — the port names a station 0xd3e2 (EBCDIC \"LS\") and its slot, the first free from 0; it refuses a handle without the prefix",
);
/// The most stations the port keeps.
pub const STATION_MAX: Declared<usize> = Declared::new(
    0x100,
    "declared — the port keeps at most 0x100 link stations (the LLC layer's configuration can lower the count; not fetched); the system opens one station per controller on the line, far below the bound",
);
/// `0x4d10`: an I-field received.
pub const I_RECEIVED: Declared<u16> = Declared::new(0x4d10, "required — the record for an I-field received on a station");
pub const I_RECEIVED_LEN: Declared<u16> =
    Declared::new(0x10, "required — the 0x4d10 block is 0x10 bytes: +4 length, +8 the station's correlator");
/// `0x4d12`: a FID2 PIU received on a segmenting station, put back together.
pub const PIU_RECEIVED: Declared<u16> = Declared::new(
    0x4d12,
    "required — the record for a PIU a segmenting station put back together: +4 u32 RU length, +8 correlator, +0x10 TH, +0x16 RH; the RU as data",
);
pub const PIU_RECEIVED_LEN: Declared<u16> = Declared::new(0x1c, "required — the 0x4d12 block is 0x1c bytes");
/// `0x4c20`: an XID command received, for the system to answer.
pub const XID_RECEIVED: Declared<u16> =
    Declared::new(0x4c20, "required — the request asking the system to answer an XID command a remote sent");
pub const XID_RECEIVED_LEN: Declared<u16> = Declared::new(
    0x18,
    "required — the 0x4c20 block is 0x18 bytes: +4 length, +6 tag, +7 kind, +8 correlator, +0x0c the SAP's, +0x10 remote MAC, +0x16/+0x17 SAPs",
);
/// The reply area a `0x4c20` names for the system's answer: 0x124 bytes, which holds the
/// largest XID the port carries.
pub const XID_REPLY_AREA: Declared<u16> = Declared::new(
    0x124,
    "required — the port sends 0x4c20 with a 0x124-byte reply area for the system's XID",
);
/// `0x4d00`: the remote asked to connect (SABME) a station the system has not connected: a
/// request the system answers.  Block 0x18, laid out as `0x4c20`'s with no data.
pub const CONNECT_ASKED: Declared<u16> =
    Declared::new(0x4d00, "required — the request asking the system about a remote's SABME");
/// The code the system's answer to `0x4d00` names at extended status `+6`.
pub const CONNECT_ANSWER: Declared<u16> = Declared::new(
    0x8d00,
    "required — the system's answer to 0x4d00 names 0x8d00 at extended status +6",
);
pub const CONNECT_ASKED_LEN: Declared<u16> = Declared::new(0x18, "required — the 0x4d00 block is 0x18 bytes, as 0x4c20's");
/// `0x4d01`: a station went down.
pub const STATION_DOWN: Declared<u16> = Declared::new(0x4d01, "required — the record for a station that went down");
pub const STATION_DOWN_LEN: Declared<u16> =
    Declared::new(0x10, "required — the 0x4d01 block is 0x10 bytes: +8 the station's correlator, +0x0c the reason");
/// The statuses the port completes a station command with when the remote station
/// does not answer, answers DM, or the station closes under it.
pub const STATUS_NO_ANSWER: Declared<u32> = Declared::new(
    0x4500_2a5b,
    "required — the port completes 0x0d00/0x0d01 with 0x45002a5b when the SABME's/DISC's retries run out",
);
pub const STATUS_XID_NO_ANSWER: Declared<u32> =
    Declared::new(0x4500_2420, "required — the port completes 0x0c20 with 0x45002420 when the XID's retries run out");
pub const STATUS_XID_CANCELLED: Declared<u32> = Declared::new(
    0x3300_2a58,
    "required — the port ends an outstanding 0x0c20 with 0x33002a58 when a connection starts (a SABME from the remote, or 0x0d00), and refuses one with it while the remote's connect is asked (0x4d00 out)",
);
pub const STATUS_XID_OUT: Declared<u32> =
    Declared::new(0x3300_2a71, "required — the port refuses 0x0c20 with 0x33002a71 while the station's last XID is still out");
pub const STATUS_REMOTE_DM: Declared<u32> =
    Declared::new(0x2700_2a5a, "required — the port completes 0x0d00/0x0d01 with 0x27002a5a when DM answers");
pub const STATUS_NOT_CONNECTED: Declared<u32> = Declared::new(
    0x3300_2a83,
    "required — the port ends 0x0d01 on a station not connected with 0x33002a83, having sent DM",
);
/// `0x0c0a` refused: a station to the same remote address and SAPs is open already (type
/// 4), or the station a type 2 names is one the system opened (the blob names that station).
pub const STATUS_STATION_EXISTS: Declared<u32> = Declared::new(
    0x3300_2005,
    "required — the port refuses 0x0c0a with 0x33002005 when the station exists, its blob naming it",
);
pub const STATUS_STATION_CLOSED: Declared<u32> =
    Declared::new(0x3300_2020, "required — the port completes what waits on a station it closes with 0x33002020");
pub const STATUS_SENDS_DROPPED: Declared<u32> = Declared::new(
    0x3300_2a5c,
    "required — the port completes the sends a disconnect drops with 0x33002a5c",
);
/// `0x4d50`: the remote station's busy state changed.
pub const REMOTE_BUSY: Declared<u16> = Declared::new(
    0x4d50,
    "required — the record for a remote station entering (RNR) or leaving busy: +8 the correlator, +0x0c u8 1/0",
);
pub const REMOTE_BUSY_LEN: Declared<u16> = Declared::new(0x10, "required — the 0x4d50 block is 0x10 bytes");
/// The status a held `0x0740` ends with when its station is no longer connected (the port
/// refuses it then by the station's state).
pub const STATUS_NOT_CONNECTED_UI: Declared<u32> = Declared::new(
    0x3300_2a5e,
    "required — the port refuses 0x0d10, 0x0d12, 0x0d50 and 0x0740 on a station that is not connected with 0x33002a5e",
);
/// `0x4d1a`: a station error; type 1, a frame rejected.
pub const STATION_ERROR: Declared<u16> = Declared::new(
    0x4d1a,
    "required — the record for a frame rejected (type 1, either way): +6 u16 type, +8 the station's correlator, +0x0c the status",
);
pub const STATION_ERROR_LEN: Declared<u16> = Declared::new(0x1c, "required — the 0x4d1a block is 0x1c bytes");
pub const STATION_ERROR_FRMR: Declared<u16> =
    Declared::new(1, "required — the 0x4d1a type for a FRMR sent or received");
/// The statuses the sends on a station end with when a frame is rejected, also the
/// `0x4d1a`'s; and the status a send gets while the station's FRMR is out.
pub const STATUS_FRMR_SENT: Declared<u32> = Declared::new(
    0x4700_2a6a,
    "required — the port ends a station's sends 0x47002a6a when it sends FRMR, and refuses a send while its FRMR is out with it",
);
pub const STATUS_FRMR_TOO_LONG: Declared<u32> = Declared::new(
    0x4700_2a7d,
    "required — the port ends a station's sends 0x47002a7d when its FRMR is for an I-field too long (reason Y)",
);
pub const STATUS_FRMR_RECEIVED: Declared<u32> = Declared::new(
    0x4700_2a6c,
    "required — the port ends a station's sends 0x47002a6c on a FRMR received, with the 0x0c0a +0x23 flag 1",
);
/// `0x0d12` on a station not opened segmenting.
pub const STATUS_NOT_SEGMENTING: Declared<u32> = Declared::new(
    0x3300_2adb,
    "required — the port refuses 0x0d12 on a station not opened with segmenting with 0x33002adb",
);
/// `0x0d01` on a station the remote is connecting (the system asked, `0x4d00`).
pub const STATUS_DISCONNECT_WHILE_ASKED: Declared<u32> = Declared::new(
    0x3300_2aaf,
    "declared — the port refuses 0x0d01 on a station whose remote asked to connect, while the system's answer to 0x4d00 is out, with 0x33002aaf; the system does not send 0x0d01 while its answer to 0x4d00 is out",
);
/// A link-station command block of the wrong length, or an entry not as laid out.  The port
/// halts on it rather than answer it (the system never builds one).
pub const STATUS_BAD_BLOCK: Declared<u32> = Declared::new(
    0x3300_2aa4,
    "declared — the port refuses a link-station command whose block is not its length, or whose entry is not as laid out, with 0x33002aa4; the system never builds one, and the port halts on one rather than answer it",
);
/// A link-station command naming no open station.
pub const STATUS_NO_STATION: Declared<u32> = Declared::new(
    0x3300_2a4d,
    "declared — the port refuses a link-station command whose handle names no open station with 0x33002a4d; the system names stations by the handles the port gave it and has not been seen to name a closed one",
);
/// A link-station command naming no open SAP.
pub const STATUS_NO_SAP: Declared<u32> = Declared::new(
    0x3300_2aa9,
    "declared — the port refuses 0x0c0a, 0x0c0b and 0x0740 whose SAP handle names no open SAP with 0x33002aa9; the system names the handles of its open SAPs, so the status is never answered",
);
/// An I-field, XID or UI longer than the station or the port takes.
pub const STATUS_TOO_LONG: Declared<u32> = Declared::new(
    0x3300_2a5d,
    "declared — the port refuses an I-field (0x0d10, 0x0d12), an XID (0x0c20) or a UI (0x0740) longer than the station's or the port's largest with 0x33002a5d; the system sends no more than the station's largest I-field, so the status is never answered",
);
/// `0x0d50` whose `+0x0c` is neither 0 nor 1.
pub const STATUS_BAD_BUSY_FLAG: Declared<u32> =
    Declared::new(0x3300_2aae, "declared — the port refuses 0x0d50 whose +0x0c is not 0 or 1 with 0x33002aae; the system sends 0 or 1 there, so the status is never answered");
/// `0x0c0a` of a type other than 2 or 4.
pub const STATUS_OPEN_TYPE: Declared<u32> =
    Declared::new(0x3300_2a48, "declared — the port refuses 0x0c0a of a type (+6) other than 2 or 4 with 0x33002a48; the system sends types 2 and 4, so the status is never answered");
/// `0x0c0a` on a SAP open for LLC type 1 only.
pub const STATUS_SAP_NO_STATIONS: Declared<u32> = Declared::new(
    0x3300_2a59,
    "declared — the port refuses 0x0c0a on a SAP opened for LLC type 1 only with 0x33002a59; the system opens its stations on SAP 04, type 2, so the status is never answered",
);
/// `0x0c0a` with every station slot in use.
pub const STATUS_NO_SLOT: Declared<u32> =
    Declared::new(0x3300_2a84, "declared — the port refuses 0x0c0a with every station slot in use with 0x33002a84; the system opens one station per controller on the line, far below the slots");
/// `0x0c0c` on a station the port made for a remote that called in, not yet named by the
/// system.
pub const STATUS_NOT_NAMED: Declared<u32> = Declared::new(
    0x3300_2ab2,
    "declared — the port refuses 0x0c0c on a station it made for a remote that called in, before the system names it (0x0c0a type 2), with 0x33002ab2; the system names a called-in station before any 0x0c0c on it, so the status is never answered",
);
/// `0x0c0b` of a type other than 1 or 2.
pub const STATUS_CLOSE_TYPE: Declared<u32> =
    Declared::new(0x3300_2a86, "declared — the port refuses 0x0c0b of a type (+6) other than 1 or 2 with 0x33002a86; the system sends types 1 and 2, so the status is never answered");
/// `0x0c0b` type 1 whose correlator names no station.
pub const STATUS_NO_CORRELATOR: Declared<u32> = Declared::new(
    0x3300_2a57,
    "declared — the port refuses 0x0c0b type 1 whose correlator names no station on the SAP with 0x33002a57; the system closes by correlator only stations it opened by it, so the status is never answered",
);
/// `0x0c20` carrying the system's XID on a SAP whose entry does not give it XIDs.
pub const STATUS_SAP_NO_XID: Declared<u32> = Declared::new(
    0x3300_2a49,
    "declared — the port refuses 0x0c20 carrying the system's XID on a SAP whose entry does not give the system XIDs with 0x33002a49; the system's SAP 04 entry gives it XIDs, so the status is never answered",
);
/// `0x0d00` on a connected station.
pub const STATUS_ALREADY_CONNECTED: Declared<u32> =
    Declared::new(0x4300_2a7c, "declared — the port refuses 0x0d00 on a connected station with 0x43002a7c; the system connects a station once, after its XID exchange, so the status is never answered");
/// `0x0d00` on a station connecting.
pub const STATUS_CONNECTING: Declared<u32> =
    Declared::new(0x3300_2a61, "declared — the port refuses 0x0d00 on a station already connecting with 0x33002a61; the system waits for a connect's completion before anything else on the station, so the status is never answered");
/// `0x0d00` or `0x0d01` on a station disconnecting, or `0x0d00` while its FRMR is out.
pub const STATUS_WRONG_STATE: Declared<u32> = Declared::new(
    0x3300_2a62,
    "declared — the port refuses 0x0d00 or 0x0d01 on a station disconnecting, and 0x0d00 on one whose FRMR is out, with 0x33002a62; the system sends one disconnect and waits for its completion, so the status is never answered",
);

/// The tickets of the commands the stations hold ([`Outcome::Pending`]): `0x0d00 << 48 | n`,
/// apart from the port's other held commands (the ARP cache's are `0x0710 << 48 | n`).
pub const TICKET_SPACE: u64 = 0x0d00 << 48;

/// What a held command waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Waits {
    Connect,
    Disconnect,
    Xid { corr: u32 },
    /// An I-frame send (`0x0d10`/`0x0d12`), its frames not yet acknowledged.
    Send(SendWait),
    /// Unnumbered information (`0x0740`) held while its station is remote-busy or polling.
    Ui(UiSend),
}

/// An I-frame send held until the remote acknowledges its frames.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SendWait {
    code: u16,
    corr: u32,
    /// The frames each entry went as (one each for `0x0d10`; a PIU's segments for `0x0d12`).
    segments: Vec<u16>,
    /// The frames not yet acknowledged: each one's entry and tag.
    left: Vec<(u16, u64)>,
}

impl SendWait {
    /// Its completion's blob: `0x0d10` `{+6 0xcd10, +8 the
    /// correlator when every entry is acknowledged else 0, +0x0c u16 the entries
    /// acknowledged}`; `0x0d12` `{+6 0xcd12, +8 0, +0x0c u16 the first entry not wholly
    /// acknowledged, +0x0e u16 its segments acknowledged}`.
    fn reply(&self) -> Reply {
        let n = self.segments.len() as u16;
        let first = self.left.iter().map(|(e, _)| *e).min().unwrap_or(n);
        let mut rest = [0u8; 8];
        rest[4..6].copy_from_slice(&first.to_be_bytes());
        if self.code == SEND {
            if first == n {
                rest[..4].copy_from_slice(&self.corr.to_be_bytes());
            }
        } else if first < n {
            let left = self.left.iter().filter(|(e, _)| *e == first).count() as u16;
            rest[6..8].copy_from_slice(&self.segments[first as usize].saturating_sub(left).to_be_bytes());
        }
        station_blob(self.code, &rest)
    }
}

/// The blob a held command ends with when the port ends it early: a send's names what was
/// acknowledged; the others none.
fn ended_blob(w: &Waits) -> Option<Reply> {
    match w {
        Waits::Send(s) => Some(s.reply()),
        _ => None,
    }
}

/// A `0x0740`'s frames (the LLC PDUs, each with its SAP and data length) and what its
/// completion names.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UiSend {
    frames: Vec<(u8, Vec<u8>, usize)>,
    sap_corr: u32,
    entries: u16,
}

#[derive(Debug, Clone)]
struct Held {
    ticket: u64,
    handle: u32,
    waits: Waits,
}

/// The port's link stations and the commands waiting on them.
#[derive(Debug, Default, Clone)]
pub struct Stations {
    pub list: Vec<LinkStation>,
    held: Vec<Held>,
    done: Vec<Completion>,
    next_ticket: u64,
    next_tag: u64,
    /// Frames for a station the system has not opened (a remote calling in), dropped.
    pub unsolicited: u64,
    /// XID commands from remotes the system was asked to answer (`0x4c20`).
    pub xid_asked: u64,
    /// The FID2 PIUs being reassembled on segmenting stations, by station handle.
    assembling: Vec<(u32, Assembly)>,
    /// The stations whose remote's XID command the system has been asked to answer
    /// (`0x4c20` sent, its answer not yet in), with the command's P bit: the port keeps one
    /// such request per station and drops the remote's XID commands while it is out.
    asked: Vec<(u32, bool)>,
    /// The system's answers to `0x4c20` taken.
    pub xid_answered: u64,
    /// The stations whose remote's SABME the system has been asked about (`0x4d00` out):
    /// the station stays connecting until it answers.
    connect_asked: Vec<(u32, bool)>,
    /// Stations closed while the system's answer to their `0x4c20` was still out (a remote
    /// that called in, closed when the system's own open to it collided): the answer that
    /// comes after is expected, and dropped (no station by that handle).  The latest few
    /// only.
    asked_closed: Vec<u32>,
    /// The stations that have held [`ASSEMBLY_MAX_PER_STATION`] assemblies and had their
    /// oldest go up as it was to make room, the trace told (once a station).
    assembly_cap_told: Vec<u32>,
    /// Set by [`Stations::reassemble`] when it sent an assembly up early at the cap.
    assembly_cap_hit: bool,
    /// Assemblies sent up early at the cap, in all.
    pub assemblies_cut_short: u64,
}

/// How many closed stations [`Stations::asked_closed`] remembers.
const ASKED_CLOSED_KEPT: usize = 8;

/// One FID2 PIU being put back together from its segments on a segmenting station
/// (`0x0c0a` parameter `+0x3c` = 1, which the system sets): keyed by the TH's ODAI bit,
/// DAF' and OAF'; the port keeps the first segment's TH and RH, and collects
/// the RU bytes of every segment (the TH, and the RH of a first segment, stripped).  What one
/// assembly holds is bounded by [`ASSEMBLY_MAX_BYTES`] and [`ASSEMBLY_SEGMENTS_LIMIT`].
#[derive(Debug, Clone)]
struct Assembly {
    th: [u8; 6],
    rh: [u8; 3],
    ru: Vec<u8>,
    segments: usize,
}

/// A FID2 PIU's transmission header (6 bytes) and request/response header (3).
type PiuHeaders = ([u8; 6], [u8; 3]);

/// What a segmenting station's I-field becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Up {
    /// As received: `0x4d10` (an HPR network-layer packet, or a frame too short for a TH).
    Field(Vec<u8>),
    /// A whole (or flushed) PIU: `0x4d12` with its TH and RH in the block, the RU as data.
    Piu { th: [u8; 6], rh: [u8; 3], ru: Vec<u8> },
}

/// The system's answer to a `0x4c20`: the extended status of its response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XidAnswer {
    pub handle: u32,
    pub len: u16,
    pub action: u32,
}

/// The code the extended status names: the request's, `0x4c20` with `0xc000` flipped
/// (the answer is taken as the port's own command `0x8c20`).
pub const XID_ANSWER: Declared<u16> = Declared::new(
    0x8c20,
    "required — the system's answer to 0x4c20 names 0x8c20 at extended status +6",
);

impl XidAnswer {
    /// `{+0 u32 handle, +4 u16 length, +6 u16 0x8c20, +8 u32 action}`; `None` when it does not
    /// name `0x8c20` or a station handle.
    pub fn decode(ext: &[u8]) -> Option<XidAnswer> {
        if ext.len() < 0x0c {
            return None;
        }
        let handle = u32::from_be_bytes(ext[0..4].try_into().ok()?);
        let len = u16::from_be_bytes([ext[4], ext[5]]);
        let code = u16::from_be_bytes([ext[6], ext[7]]);
        let action = u32::from_be_bytes(ext[8..12].try_into().ok()?);
        (code == XID_ANSWER.value() && handle & 0xffff_0000 == STATION_HANDLE_PREFIX.value()).then_some(XidAnswer { handle, len, action })
    }
}

/// The most RU bytes one assembly holds: a segment that would take it past this sends the
/// assembly up as it is and starts a new one.  It bounds the RU a `0x4d12` carries (0x10000
/// bytes go up in 17 pages of the system's storage).  The system's RUs are smaller (MAXLENRU
/// up to 32K).
pub const ASSEMBLY_MAX_BYTES: Declared<usize> = Declared::new(
    0x10000,
    "declared — the port puts at most 0x10000 RU bytes in one reassembled PIU (0x4d12); a segment that would take it past that sends the assembly up as it is; the system's RUs (MAXLENRU up to 32K) are smaller",
);
/// One assembly holds fewer than this many segments: the segment that would make it this
/// many sends the assembly up as it is and starts a new one, so at most 39 go into one
/// `0x4d12`.
pub const ASSEMBLY_SEGMENTS_LIMIT: Declared<usize> = Declared::new(
    0x28,
    "declared — the port holds fewer than 0x28 segments in one reassembled PIU: the 0x28th sends the assembly up as it is and starts a new one",
);
/// The most assemblies one station holds at once: the port's own cap, standing in for a
/// receive-buffer pool.  A real partner has a few sessions with a PIU in flight each; past the
/// cap the oldest assembly goes up as it is -- so one frame sends at most this many plus one
/// records up.
const ASSEMBLY_MAX_PER_STATION: usize = 16;

impl Stations {
    /// An I-field received on a segmenting station
    /// (an HPR NHDR goes up as it is; a FID2 PIU's segments are put back together).
    fn reassemble(&mut self, handle: u32, info: Vec<u8>) -> Vec<Up> {
        let mut up = Vec::new();
        if info.first().is_some_and(|b| b & 0xe0 == 0xc0) {
            up.push(Up::Field(info));
            return up;
        }
        let first = info.first().is_some_and(|b| b & 0x08 != 0);
        let hdr = if first { 9 } else { 6 };
        if info.len() < hdr {
            // Not a PIU: what is being assembled goes up as it is, then this frame.
            up.extend(self.flush(handle));
            up.push(Up::Field(info));
            return up;
        }
        let th: [u8; 6] = info[..6].try_into().expect("six bytes");
        let key = |t: &[u8; 6]| (t[0] & 0x02, t[2], t[3]);
        let at = self.assembling.iter().position(|(h, a)| *h == handle && key(&a.th) == key(&th));
        let mpf = th[0] & 0x0c;
        match at {
            Some(i) if !first && self.assembling[i].1.th[4..6] == th[4..6] => {
                let a = &mut self.assembling[i].1;
                if a.ru.len() + info.len() - hdr > ASSEMBLY_MAX_BYTES.value() || a.segments + 1 >= ASSEMBLY_SEGMENTS_LIMIT.value() {
                    let (_, a) = self.assembling.remove(i);
                    up.push(Up::Piu { th: a.th, rh: a.rh, ru: a.ru });
                    self.start(handle, th, &info, hdr, &mut up);
                    return up;
                }
                a.ru.extend_from_slice(&info[hdr..]);
                a.segments += 1;
                if mpf == 0x04 {
                    // The last segment: the PIU is whole, reported as an only segment.
                    let (_, mut a) = self.assembling.remove(i);
                    a.th[0] |= 0x0c;
                    up.push(Up::Piu { th: a.th, rh: a.rh, ru: a.ru });
                }
            }
            Some(i) => {
                // A new first segment (or a sequence number that does not continue it): what
                // was being assembled goes up as it is.
                let (_, a) = self.assembling.remove(i);
                up.push(Up::Piu { th: a.th, rh: a.rh, ru: a.ru });
                self.start(handle, th, &info, hdr, &mut up);
            }
            None => self.start(handle, th, &info, hdr, &mut up),
        }
        up
    }

    fn start(&mut self, handle: u32, th: [u8; 6], info: &[u8], hdr: usize, up: &mut Vec<Up>) {
        let mut rh = [0u8; 3];
        if hdr == 9 {
            rh.copy_from_slice(&info[6..9]);
        }
        let a = Assembly { th, rh, ru: info[hdr..].to_vec(), segments: 1 };
        if th[0] & 0x04 != 0 {
            // An only segment (or a last segment with nothing before it): up at once.
            up.push(Up::Piu { th: a.th, rh: a.rh, ru: a.ru });
        } else {
            if self.assembling.iter().filter(|(h, _)| *h == handle).count() >= ASSEMBLY_MAX_PER_STATION {
                let oldest = self.assembling.iter().position(|(h, _)| *h == handle).expect("counted above");
                let (_, old) = self.assembling.remove(oldest);
                up.push(Up::Piu { th: old.th, rh: old.rh, ru: old.ru });
                self.assembly_cap_hit = true;
                self.assemblies_cut_short += 1;
            }
            self.assembling.push((handle, a));
        }
    }

    /// Everything being assembled on `handle`, as it is.
    fn flush(&mut self, handle: u32) -> Vec<Up> {
        let (mine, rest): (Vec<_>, Vec<_>) = self.assembling.drain(..).partition(|(h, _)| *h == handle);
        self.assembling = rest;
        mine.into_iter().map(|(_, a)| Up::Piu { th: a.th, rh: a.rh, ru: a.ru }).collect()
    }
}

impl Stations {
    fn ticket(&mut self) -> u64 {
        self.next_ticket += 1;
        TICKET_SPACE | self.next_ticket
    }

    fn slot(&self) -> Option<u32> {
        (0..STATION_MAX.value() as u32).find(|i| !self.list.iter().any(|s| s.handle & 0xffff == *i))
    }

    /// A station closes: an XID answer the system still owes it is remembered as expected.
    fn forget_asked(&mut self, handle: u32) {
        if self.asked.iter().any(|(h, _)| *h == handle) {
            self.asked.retain(|(h, _)| *h != handle);
            self.asked_closed.retain(|h| *h != handle);
            self.asked_closed.push(handle);
            if self.asked_closed.len() > ASKED_CLOSED_KEPT {
                self.asked_closed.remove(0);
            }
        }
    }

    fn find(&mut self, handle: u32) -> Option<&mut LinkStation> {
        if handle & 0xffff_0000 != STATION_HANDLE_PREFIX.value() {
            return None;
        }
        self.list.iter_mut().find(|s| s.handle == handle)
    }

    fn complete(&mut self, ticket: u64, status: u32, reply: Option<Reply>, data_in: Vec<u8>) {
        self.done.push(Completion { ticket, status, reply, data_in });
    }

    /// Everything held on `handle` that `pred` matches, completed with `status` and the
    /// blob `blob` makes for it.
    fn finish(&mut self, handle: u32, pred: impl Fn(&Waits) -> bool, status: u32, blob: impl Fn(&Waits) -> Option<Reply>) {
        let (hit, keep): (Vec<Held>, Vec<Held>) = self.held.drain(..).partition(|h| h.handle == handle && pred(&h.waits));
        self.held = keep;
        for h in hit {
            let reply = blob(&h.waits);
            self.complete(h.ticket, status, reply, Vec::new());
        }
    }

    pub fn next_deadline(&self) -> Option<u64> {
        if !self.done.is_empty() {
            return Some(0);
        }
        self.list.iter().filter_map(|s| s.next_deadline()).min()
    }

    pub fn completions(&mut self) -> Vec<Completion> {
        std::mem::take(&mut self.done)
    }

    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// The stations on SAP `sap` go with it (the SAP closed): what waits on each ends with
    /// `status`.  Their handles.
    pub(crate) fn close_on_sap(&mut self, sap: u8, status: u32) -> Vec<u32> {
        let gone: Vec<u32> = self.list.iter().filter(|s| s.sap == sap).map(|s| s.handle).collect();
        self.list.retain(|s| s.sap != sap);
        for &h in &gone {
            self.finish(h, |_| true, status, ended_blob);
            self.assembling.retain(|(x, _)| *x != h);
            self.assembly_cap_told.retain(|x| *x != h);
            self.asked.retain(|(x, _)| *x != h);
            self.connect_asked.retain(|(x, _)| *x != h);
        }
        gone
    }
}

/// A station command's reply blob: the response block `{status, 0, 0, code |
/// 0xc000, ...}` from `+4` on, `rest` from blob `+8`.
fn station_blob(code: u16, rest: &[u8]) -> Reply {
    let mut b = [0u8; REPLY_BLOB_LEN];
    b[0x06..0x08].copy_from_slice(&(code | super::RESPONSE_CODE_BITS.value()).to_be_bytes());
    b[0x08..0x08 + rest.len()].copy_from_slice(rest);
    Reply::Blob(b)
}

fn blob_u32(code: u16, v: u32) -> Reply {
    station_blob(code, &v.to_be_bytes())
}

/// A refusal's blob that names nothing: the code alone.
fn blob_none(code: u16) -> Reply {
    station_blob(code, &[])
}

/// A blob naming a station: `+8` its handle, `+0x0c` its correlator.
fn blob_names(code: u16, handle: u32, corr: u32) -> Reply {
    let mut rest = [0u8; 8];
    rest[..4].copy_from_slice(&handle.to_be_bytes());
    rest[4..].copy_from_slice(&corr.to_be_bytes());
    station_blob(code, &rest)
}

/// A refused `0x0c0b`'s blob: `+0x0a` the command's type, `+0x0c` 0.
fn close_refused(kind: u16) -> Reply {
    let mut rest = [0u8; 4];
    rest[2..4].copy_from_slice(&kind.to_be_bytes());
    station_blob(CLOSE_STATION, &rest)
}

impl Stations {
    /// A command for the port's link stations, on the LLC layer's data connection.
    pub fn station_command(&mut self, p: &mut dyn StationPort, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        match cmd.code {
            OPEN_STATION => self.open_station(p, cmd),
            CLOSE_STATION => self.close_station(p, cmd),
            XID_TEST => self.station_xid(p, cmd, data_in.capacity()),
            CONNECT | DISCONNECT => self.connect_or_disconnect(p, cmd),
            SEND | SEND_SEGMENTED => self.send_i_frames(p, cmd),
            MODIFY_STATION => self.modify_station(p, cmd),
            LOCAL_BUSY => self.local_busy(p, cmd),
            UI_SEND => self.send_ui(p, cmd),
            _ => Outcome::Halt(format!("LAN| link-station command {:#06x} is not decoded: {}", cmd.code, cmd.dump())),
        }
    }

    /// `0x0d50`: the system enters or leaves local busy on a connected station
    ///: RNR on entering, RR on leaving
    /// ([`LinkStation::set_local_busy`]).  Completes at once, blob `{+6 0xcd50, +8 the
    /// station's correlator}`.
    /// What the port refuses ends with its status and that blob ([`LanIoa::refuse`]), the
    /// correlator 0 until the station is found; a block of another length halts.
    fn local_busy(&mut self, p: &mut dyn StationPort, cmd: &Command<'_>) -> Outcome {
        if cmd.block.len() < LOCAL_BUSY_BLOCK_LEN || cmd.block_len() != Some(LOCAL_BUSY_BLOCK_LEN as u16) {
            return Outcome::Halt(format!(
                "LAN| local-busy block is not 0x0d bytes (the refusal would be {:#010x}): {}",
                STATUS_BAD_BLOCK.value(),
                cmd.dump()
            ));
        }
        let busy = cmd.block[0x0c];
        if busy > 1 {
            return refuse(p, cmd, STATUS_BAD_BUSY_FLAG.value(), blob_u32(LOCAL_BUSY, 0), format!("local busy {busy} (0 or 1)"));
        }
        let handle = cmd.u32_at(8).unwrap_or(0);
        let step = cmd.step;
        let Some(s) = self.find(handle) else {
            return refuse(p, cmd, STATUS_NO_STATION.value(), blob_u32(LOCAL_BUSY, 0), format!("local busy names {handle:#010x}, no open station"));
        };
        let (corr, state) = (s.correlator, s.state);
        let mut out = Vec::new();
        if !s.set_local_busy(busy == 1, step, &mut out) {
            return refuse(p, cmd, STATUS_NOT_CONNECTED_UI.value(), blob_u32(LOCAL_BUSY, corr), format!("local busy on a station {state:?}"));
        }
        p.note(format!("LAN| step {step} station {handle:#010x} local busy {}", if busy == 1 { "on: RNR" } else { "off: RR" }));
        self.station_events(p, handle, out, step);
        Outcome::CompleteWith { status: STATUS_PORT_CLEAN.value(), reply: blob_u32(LOCAL_BUSY, corr) }
    }

    /// `0x0740`: unnumbered information from a SAP, addressed by a link station
    ///: each entry's data goes as a UI frame from the SAP
    /// its handle names to the entry's DSAP, at the station's remote address (LLC header
    /// `DSAP, SSAP, 0x03`).  HPR sends its network-layer packets so, SAP C8 to C8, over the link
    /// its LLC2 station on SAP 04 set up.  The station must be connected; while it is
    /// remote-busy or a poll of its is out the port holds the command and sends it when
    /// that clears.  Completes with status 0, blob `{+6 0xc740, +8 the SAP's correlator,
    /// +0x0c u16 the entries sent}`.  What the port refuses ends with its
    /// status and the blob `{+6 0xc740, +8 0, +0x0c u16 the entries sent}` -- none: every entry
    /// is checked before one goes ([`LanIoa::refuse`]); an entry or block not as decoded halts.
    fn send_ui(&mut self, p: &mut dyn StationPort, cmd: &Command<'_>) -> Outcome {
        let len = cmd.block.len();
        if len == 0 || len % UI_SEND_ENTRY_LEN != 0 {
            return Outcome::Halt(format!(
                "LAN| UI send block of {len:#x} bytes is not whole entries (the refusal would be {:#010x}): {}",
                STATUS_BAD_BLOCK.value(),
                cmd.dump()
            ));
        }
        let mut data = cmd.data_out;
        let mut frames = Vec::new();
        let mut handle = None;
        let mut sap_corr = 0;
        for e in cmd.block.chunks(UI_SEND_ENTRY_LEN) {
            let be32 = |o: usize| u32::from_be_bytes([e[o], e[o + 1], e[o + 2], e[o + 3]]);
            if u16::from_be_bytes([e[0], e[1]]) as usize != UI_SEND_ENTRY_LEN || u16::from_be_bytes([e[2], e[3]]) != UI_SEND {
                return Outcome::Halt(format!(
                    "LAN| UI send entry not as decoded (the refusal would be {:#010x}): {}",
                    STATUS_BAD_BLOCK.value(),
                    cmd.dump()
                ));
            }
            let n = u16::from_be_bytes([e[4], e[5]]) as usize;
            let (sap_handle, ls, dsap) = (be32(8), be32(0x0c), e[0x10]);
            let sap = match p.sap(sap_handle) {
                Some(s) if s.sap != super::SAP_TYPE_USER => s,
                Some(_) => {
                    return Outcome::Halt(format!("LAN| UI send from the Ethernet-II type user's SAP 00 is not decoded: {}", cmd.dump()))
                }
                None => {
                    let why = format!("UI send names {sap_handle:#010x}, no open SAP's handle");
                    return refuse(p, cmd, STATUS_NO_SAP.value(), station_blob(UI_SEND, &[0; 6]), why);
                }
            };
            if n as u32 > llc2::PORT_MAX_I.value() {
                let why = format!("UI send of {n:#x} bytes, the SAP's largest {:#x}", llc2::PORT_MAX_I.value());
                return refuse(p, cmd, STATUS_TOO_LONG.value(), station_blob(UI_SEND, &[0; 6]), why);
            }
            if *handle.get_or_insert(ls) != ls {
                return Outcome::Halt(format!("LAN| one UI send names two stations (not supported): {}", cmd.dump()));
            }
            if data.len() < n {
                return Outcome::Halt(format!("LAN| UI send entry asks {n:#x} bytes of {:#x}: {}", data.len(), cmd.dump()));
            }
            let (f, rest) = data.split_at(n);
            data = rest;
            let mut llc = vec![dsap, sap.sap, llc2::control::UI];
            llc.extend_from_slice(f);
            frames.push((sap.sap, llc, n));
            sap_corr = sap.correlator;
        }
        let handle = handle.unwrap_or(0);
        let step = cmd.step;
        let Some(s) = self.find(handle) else {
            let why = format!("UI send names {handle:#010x}, no open station");
            return refuse(p, cmd, STATUS_NO_STATION.value(), station_blob(UI_SEND, &[0; 6]), why);
        };
        if s.state != llc2::State::Connected {
            let why = format!("UI send on a station {:?}", s.state);
            let reply = station_blob(UI_SEND, &[0; 6]);
            if s.state == llc2::State::Disconnected {
                // As an I-frame send: the link went down before it.
                return refuse_expected(p, cmd, STATUS_NOT_CONNECTED_UI.value(), reply, why);
            }
            return refuse(p, cmd, STATUS_NOT_CONNECTED_UI.value(), reply, why);
        }
        let ready = s.can_send_ui();
        let ui = UiSend { frames, sap_corr, entries: (len / UI_SEND_ENTRY_LEN) as u16 };
        if ready {
            let reply = self.ui_out(p, handle, ui, step);
            return Outcome::CompleteWith { status: STATUS_PORT_CLEAN.value(), reply };
        }
        let ticket = self.ticket();
        self.held.push(Held { ticket, handle, waits: Waits::Ui(ui) });
        p.note(format!("LAN| step {step} station {handle:#010x}: UI send held (the remote is busy or a poll is out)"));
        Outcome::Pending { ticket }
    }

    /// A `0x0740`'s frames to the wire, counted on their SAPs; its completion's blob.
    fn ui_out(&mut self, p: &mut dyn StationPort, handle: u32, ui: UiSend, step: u64) -> Reply {
        let mac = self.list.iter().find(|s| s.handle == handle).map_or([0; 6], |s| s.params.remote_mac);
        for (sap, llc, n) in ui.frames {
            let what = format!("UI from SAP {sap:02x} to DSAP {:02x} by station {handle:#010x}", llc[0]);
            if self.station_transmit(p, &mac, &llc, step, &what) {
                p.sap_sent(sap, n);
            }
        }
        let mut rest = [0u8; 6];
        rest[..4].copy_from_slice(&ui.sap_corr.to_be_bytes());
        rest[4..].copy_from_slice(&ui.entries.to_be_bytes());
        station_blob(UI_SEND, &rest)
    }

    /// The `0x0740`s held on `handle`: sent now if the station can take them, ended with
    /// the refusal if it is no longer connected.
    fn release_ui(&mut self, p: &mut dyn StationPort, handle: u32, step: u64) {
        if !self.held.iter().any(|h| h.handle == handle && matches!(h.waits, Waits::Ui(_))) {
            return;
        }
        let (ready, connected) = match self.list.iter().find(|s| s.handle == handle) {
            Some(s) => (s.can_send_ui(), s.state == llc2::State::Connected),
            None => (false, false),
        };
        if !ready && connected {
            return;
        }
        let (hit, keep): (Vec<Held>, Vec<Held>) =
            self.held.drain(..).partition(|h| h.handle == handle && matches!(h.waits, Waits::Ui(_)));
        self.held = keep;
        for h in hit {
            let Waits::Ui(ui) = h.waits else { continue };
            if ready {
                let reply = self.ui_out(p, handle, ui, step);
                self.complete(h.ticket, STATUS_PORT_CLEAN.value(), Some(reply), Vec::new());
            } else {
                // Refused then by the station's state, the blob naming no SAP and
                // the entries sent (none).
                p.note(format!(
                    "{FAILED}step {step} station {handle:#010x}: a held UI send ends, the station no longer connected ({:#010x})",
                    STATUS_NOT_CONNECTED_UI.value()
                ));
                self.complete(h.ticket, STATUS_NOT_CONNECTED_UI.value(), Some(station_blob(UI_SEND, &[0; 6])), Vec::new());
            }
        }
    }

    fn open_station(&mut self, p: &mut dyn StationPort, cmd: &Command<'_>) -> Outcome {
        if cmd.block.len() < 0x10 || cmd.block_len() != Some(0x10) {
            return Outcome::Halt(format!(
                "LAN| open-station block is not 0x10 bytes (the refusal would be {:#010x}): {}",
                STATUS_BAD_BLOCK.value(),
                cmd.dump()
            ));
        }
        let plen = cmd.u16_at(4).unwrap_or(0) as usize;
        let kind = cmd.u16_at(6).unwrap_or(0);
        let named = cmd.u32_at(8).unwrap_or(0);
        let corr = cmd.u32_at(0x0c).unwrap_or(0);
        p.note(format!(
            "LAN| step {} open station: type {kind}, {named:#010x}, correlator {corr:#010x}, parameters {}",
            cmd.step,
            cmd.data_out.iter().map(|b| format!("{b:02x}")).collect::<String>()
        ));
        if kind == 2 {
            return self.adopt_station(p, cmd, named, corr, plen);
        }
        if kind != 4 {
            return refuse(p, cmd, STATUS_OPEN_TYPE.value(), blob_none(OPEN_STATION), format!("open-station type {kind} (2 or 4)"));
        }
        if plen != cmd.data_out.len() {
            return Outcome::Halt(format!(
                "LAN| open-station names {plen:#x} bytes of parameters and carries {:#x}: {}",
                cmd.data_out.len(),
                cmd.dump()
            ));
        }
        let sap = match p.sap(named) {
            Some(s) if s.kind == 3 => s,
            Some(s) => {
                let why = format!("open-station on SAP {:02x}, open for LLC type {} only (no link stations)", s.sap, s.kind);
                return refuse(p, cmd, STATUS_SAP_NO_STATIONS.value(), blob_none(OPEN_STATION), why);
            }
            None => {
                let why = format!("open-station names {named:#010x}, no open SAP's handle");
                return refuse(p, cmd, STATUS_NO_SAP.value(), blob_none(OPEN_STATION), why);
            }
        };
        // The SAPs' own largest I-field (0x0c0d entry +8) is 0 in every open the system sends: the
        // port's applies.  A parameter of 0xff takes the port's declared default.
        let params = match LsParams::decode(cmd.data_out, 0, PortDefaults::default()) {
            Ok(p) => p,
            Err(Refusal::Code(code, why)) => {
                return refuse(p, cmd, code, blob_none(OPEN_STATION), format!("open-station parameters: {why}"));
            }
            Err(Refusal::Unknown(why)) => {
                return Outcome::Halt(format!("LAN| open-station parameters: {why}: {}", cmd.dump()))
            }
        };
        // A station to the same remote address and SAPs: the refusal names the
        // station that is open already, its handle and correlator.  A station the port made
        // for a remote that called in counts as well, from the moment its XID arrives, so the
        // system's own open to a remote that called in first is refused the same way -- a
        // dial collision, not a fault: the system re-sends the open as type 2 naming the
        // station when it saw the call-in while the open was out, and otherwise closes the
        // station named and opens again.  Two stations the system opened
        // itself to one address are a fault.
        if let Some(s) = self.list.iter().find(|s| s.is_for(&params.remote_mac, params.remote_sap, sap.sap)) {
            let (handle, corr, called_in) = (s.handle, s.correlator, s.provisional);
            let to = format!("{} SAP {:02x} from SAP {:02x}", super::fmt_mac(&params.remote_mac), params.remote_sap, sap.sap);
            let blob = blob_names(OPEN_STATION, handle, corr);
            if called_in {
                let why = format!(
                    "open-station: the remote called in first -- station {handle:#010x} to {to}, made for its call, not yet named by the system (a dial collision; the refusal names it)"
                );
                return refuse_expected(p, cmd, STATUS_STATION_EXISTS.value(), blob, why);
            }
            let why = format!("open-station: a station to {to} exists already, {handle:#010x} (correlator {corr:#010x}), opened by the system");
            return refuse(p, cmd, STATUS_STATION_EXISTS.value(), blob, why);
        }
        let Some(slot) = self.slot() else {
            return refuse(p, cmd, STATUS_NO_SLOT.value(), blob_none(OPEN_STATION), "open-station: every station slot is in use");
        };
        let handle = STATION_HANDLE_PREFIX.value() | slot;
        p.note(format!(
            "LAN| step {} station {handle:#010x} open: SAP {:02x} to {} SAP {:02x}; T1 {} T2 {} Ti {} N2 {} N3 {} TW {} (Nw {}{}) connect {}x{}; I-field {:#x}{}",
            cmd.step,
            sap.sap,
            super::fmt_mac(&params.remote_mac),
            params.remote_sap,
            params.t1,
            params.t2,
            params.ti,
            params.n2,
            params.n3,
            params.tw,
            params.nw,
            if params.dynamic_window { ", dynamic" } else { "" },
            params.t_connect,
            params.n_connect,
            params.max_i,
            if params.segmenting { ", FID2 segmenting" } else { "" }
        ));
        self.list.push(LinkStation::new(handle, corr, sap.sap, cmd.conn, params));
        let mut rest = [0u8; 8];
        rest[..4].copy_from_slice(&handle.to_be_bytes());
        rest[4..].copy_from_slice(&corr.to_be_bytes());
        Outcome::CompleteWith { status: STATUS_PORT_CLEAN.value(), reply: station_blob(OPEN_STATION, &rest) }
    }

    /// `0x0c0a` type 2: the system names a station the port made for a remote that called
    /// in, and gives its parameters.  Same reply as a new station's.
    fn adopt_station(&mut self, p: &mut dyn StationPort, cmd: &Command<'_>, handle: u32, corr: u32, plen: usize) -> Outcome {
        if plen != cmd.data_out.len() {
            return Outcome::Halt(format!(
                "LAN| open-station names {plen:#x} bytes of parameters and carries {:#x}: {}",
                cmd.data_out.len(),
                cmd.dump()
            ));
        }
        let Some(s) = self.find(handle) else {
            return refuse(p, cmd, STATUS_NO_STATION.value(), blob_none(OPEN_STATION), format!("open-station type 2 names {handle:#010x}, no station"));
        };
        if !s.provisional {
            // The refusal names the station named.
            let blob = blob_names(OPEN_STATION, s.handle, s.correlator);
            let why = format!("open-station type 2 names {handle:#010x}, a station the system opened itself");
            return refuse(p, cmd, STATUS_STATION_EXISTS.value(), blob, why);
        }
        let params = match LsParams::decode_for(cmd.data_out, 0, PortDefaults::default(), false) {
            Ok(p) => p,
            Err(Refusal::Code(code, why)) => {
                return refuse(p, cmd, code, blob_none(OPEN_STATION), format!("open-station type 2 parameters: {why}"));
            }
            Err(Refusal::Unknown(why)) => return Outcome::Halt(format!("LAN| open-station parameters: {why}: {}", cmd.dump())),
        };
        let s = self.find(handle).expect("found above");
        s.adopt(params, corr);
        p.note(format!("LAN| step {} station {handle:#010x} (a remote that called in) named by the system: correlator {corr:#010x}", cmd.step));
        let mut rest = [0u8; 8];
        rest[..4].copy_from_slice(&handle.to_be_bytes());
        rest[4..].copy_from_slice(&corr.to_be_bytes());
        Outcome::CompleteWith { status: STATUS_PORT_CLEAN.value(), reply: station_blob(OPEN_STATION, &rest) }
    }

    /// An XID command from a remote no station is open to, on an LLC type 2 SAP whose entry
    /// asks for connect indications (entry byte 3 bit 0x40): the port makes a station for
    /// it and asks the system to answer the XID (`0x4c20` kind 2, naming the
    /// new station's handle), on the connection that opened the SAP.
    fn remote_calls_in(&mut self, p: &mut dyn StationPort, src: [u8; 6], ssap: u8, dsap: u8, info: &[u8], step: u64) -> Option<Vec<InboundRecord>> {
        let sap = p.saps().into_iter().find(|s| s.sap == dsap && s.kind == 3 && s.flags & 0x0040 != 0)?;
        let Some(slot) = self.slot() else {
            p.note(format!("{FAILED}step {step} XID from {} calling in: every station slot is in use: dropped", super::fmt_mac(&src)));
            return Some(Vec::new());
        };
        let handle = STATION_HANDLE_PREFIX.value() | slot;
        self.list.push(LinkStation::called_in(handle, dsap, sap.conn, src, ssap));
        p.note(format!(
            "LAN| step {step} {} SAP {ssap:02x} calls in on SAP {dsap:02x} (XID command, {} bytes): station {handle:#010x} made; asking the system (0x4c20 kind 2)",
            super::fmt_mac(&src),
            info.len()
        ));
        Some(self.station_events(p, handle, vec![LsEvent::XidCommand { info: info.to_vec(), pf: true }], step))
    }

    /// `0x0c0c`: the system changes an open station's parameters.  Block `0x10`: `+4 u16`
    /// the parameter block's length (DATA-OUT, the same
    /// layout as `0x0c0a`'s), `+8` the station's handle, `+0x0c u16` the change mask
    /// ([`llc2::modify_bit`]).  Completes at once, blob `{+6 0xcc0c, +8 the station's
    /// correlator}`.  The system sends it when the partner's XID3 names a smaller largest BTU than
    /// the station's largest I-field.
    fn modify_station(&mut self, p: &mut dyn StationPort, cmd: &Command<'_>) -> Outcome {
        if cmd.block.len() < 0x10 || cmd.block_len() != Some(0x10) {
            return Outcome::Halt(format!(
                "LAN| modify-station block is not 0x10 bytes (the refusal would be {:#010x}): {}",
                STATUS_BAD_BLOCK.value(),
                cmd.dump()
            ));
        }
        let plen = cmd.u16_at(4).unwrap_or(0) as usize;
        let handle = cmd.u32_at(8).unwrap_or(0);
        let mask = cmd.u16_at(0x0c).unwrap_or(0);
        if plen != cmd.data_out.len() {
            return Outcome::Halt(format!(
                "LAN| modify-station names {plen:#x} bytes of parameters and carries {:#x}: {}",
                cmd.data_out.len(),
                cmd.dump()
            ));
        }
        let Some(s) = self.find(handle) else {
            return refuse(p, cmd, STATUS_NO_STATION.value(), blob_u32(MODIFY_STATION, 0), format!("modify-station names {handle:#010x}, no open station"));
        };
        if s.provisional {
            let why = format!("modify-station names {handle:#010x}, a station the port made that the system has not named");
            return refuse(p, cmd, STATUS_NOT_NAMED.value(), blob_u32(MODIFY_STATION, 0), why);
        }
        // All or nothing: a check that fails changes no field.
        let params = match s.params.modify(cmd.data_out, mask, PortDefaults::default()) {
            Ok(p) => p,
            Err(Refusal::Code(code, why)) => {
                return refuse(p, cmd, code, blob_u32(MODIFY_STATION, 0), format!("modify-station parameters: {why}"));
            }
            Err(Refusal::Unknown(why)) => return Outcome::Halt(format!("LAN| modify-station parameters: {why}: {}", cmd.dump())),
        };
        let corr = s.correlator;
        p.note(format!(
            "LAN| step {} station {handle:#010x} modified (mask {mask:#06x}): T1 {} T2 {} Ti {} N2 {} N3 {} TW {} (Nw {}) connect {}x{}; I-field {:#x}",
            cmd.step,
            params.t1,
            params.t2,
            params.ti,
            params.n2,
            params.n3,
            params.tw,
            params.nw,
            params.t_connect,
            params.n_connect,
            params.max_i
        ));
        s.modify(params);
        Outcome::CompleteWith { status: STATUS_PORT_CLEAN.value(), reply: blob_u32(MODIFY_STATION, corr) }
    }

    fn close_station(&mut self, p: &mut dyn StationPort, cmd: &Command<'_>) -> Outcome {
        if cmd.block.len() < 0x10 || cmd.block_len() != Some(0x10) {
            return Outcome::Halt(format!(
                "LAN| close-station block is not 0x10 bytes (the refusal would be {:#010x}): {}",
                STATUS_BAD_BLOCK.value(),
                cmd.dump()
            ));
        }
        let kind = cmd.u16_at(6).unwrap_or(0);
        let named = cmd.u32_at(8).unwrap_or(0);
        let sap_handle = cmd.u32_at(0x0c).unwrap_or(0);
        // A refusal's blob names the command's type at +0x0a, and 0.
        let refused = close_refused(kind);
        let Some(sap) = p.sap(sap_handle) else {
            return refuse(p, cmd, STATUS_NO_SAP.value(), refused, format!("close-station names SAP handle {sap_handle:#010x}, no open SAP's"));
        };
        let at = match kind {
            1 => self.list.iter().position(|s| s.correlator == named && s.sap == sap.sap),
            2 => self.list.iter().position(|s| s.handle == named),
            _ => return refuse(p, cmd, STATUS_CLOSE_TYPE.value(), refused, format!("close-station type {kind} (1 or 2)")),
        };
        let Some(at) = at else {
            let status = if kind == 1 { STATUS_NO_CORRELATOR.value() } else { STATUS_NO_STATION.value() };
            return refuse(p, cmd, status, refused, format!("close-station names {named:#010x} (type {kind}), no open station"));
        };
        let s = self.list.remove(at);
        // What waited on the station ends with the station-closed status; a
        // station connecting is sent DM (a connected one is sent
        // nothing: the system disconnects first).
        let handle = s.handle;
        let corr = s.correlator;
        self.finish(handle, |_| true, STATUS_STATION_CLOSED.value(), ended_blob);
        self.assembling.retain(|(h, _)| *h != handle);
        self.assembly_cap_told.retain(|h| *h != handle);
        self.forget_asked(handle);
        if s.state == llc2::State::Connecting {
            let dm = llc2::build(s.params.remote_sap, s.sap, true, llc2::Control::U { kind: llc2::Unnumbered::Dm, pf: false }, &[]);
            self.station_transmit(p, &s.params.remote_mac, &dm, cmd.step, "DM: the station closed while connecting");
        }
        p.note(format!("LAN| step {} station {handle:#010x} closed ({:?})", cmd.step, s.state));
        let mut rest = [0u8; 8];
        rest[2..4].copy_from_slice(&kind.to_be_bytes());
        rest[4..].copy_from_slice(&if kind == 1 { corr } else { handle }.to_be_bytes());
        Outcome::CompleteWith { status: STATUS_PORT_CLEAN.value(), reply: station_blob(CLOSE_STATION, &rest) }
    }

    fn station_xid(&mut self, p: &mut dyn StationPort, cmd: &Command<'_>, room: usize) -> Outcome {
        if cmd.block.len() < 0x10 || cmd.block_len() != Some(0x10) {
            return Outcome::Halt(format!(
                "LAN| XID/TEST block is not 0x10 bytes (the refusal would be {:#010x}): {}",
                STATUS_BAD_BLOCK.value(),
                cmd.dump()
            ));
        }
        let (form, what) = (cmd.block[6], cmd.block[7]);
        if form != 0 || what != 0 {
            return Outcome::Halt(format!(
                "LAN| XID/TEST form {form}/{what} (1/x from a SAP; 0/1 the adapter's own LLC XID) is not decoded (the system sends neither): {}",
                cmd.dump()
            ));
        }
        let len = cmd.u16_at(4).unwrap_or(0) as usize;
        let handle = cmd.u32_at(8).unwrap_or(0);
        let corr = cmd.u32_at(0x0c).unwrap_or(0);
        let step = cmd.step;

        // A refusal's blob is the code alone (the rest is not set: 0 here).
        let Some(s) = self.find(handle) else {
            return refuse(p, cmd, STATUS_NO_STATION.value(), blob_none(XID_TEST), format!("XID names {handle:#010x}, no open station"));
        };
        let (sap, max_i) = (s.sap, s.params.max_i as usize);
        if len != cmd.data_out.len() {
            return Outcome::Halt(format!("LAN| XID names {len:#x} bytes and carries {:#x}: {}", cmd.data_out.len(), cmd.dump()));
        }
        // The remote has asked to connect and the system's answer (to 0x4d00) is not in yet:
        // the port sends no XID and ends the command at once with the status it ends an
        // XID out with when a connection starts.  The system does send one in that window
        // (an XID3 a millisecond before it takes the connection);
        // sent, its retry would reach the partner on the link the answer brings up, and the
        // partner takes an XID command on an active link as a protocol error (DISC).
        if self.connect_asked.iter().any(|(h, _)| *h == handle) {
            let why = format!("XID on station {handle:#010x} while the remote's connect is asked (0x4d00): not sent");
            return refuse_expected(p, cmd, STATUS_XID_CANCELLED.value(), blob_none(XID_TEST), why);
        }
        // One XID command out per station: a second is refused, the first going on.
        if self.held.iter().any(|h| h.handle == handle && matches!(h.waits, Waits::Xid { .. })) {
            let why = format!("XID on station {handle:#010x} while its last is still out");
            return refuse(p, cmd, STATUS_XID_OUT.value(), blob_none(XID_TEST), why);
        }
        if len > max_i || len > XID_MAX_LEN {
            let why = format!("XID of {len:#x} bytes, the largest {:#x}", max_i.min(XID_MAX_LEN));
            return refuse(p, cmd, STATUS_TOO_LONG.value(), blob_none(XID_TEST), why);
        }
        if !p.saps().iter().any(|s| s.sap == sap && s.flags >> 8 == 1) {
            let why = format!("XID carrying the system's field on SAP {sap:02x}, whose entry does not give the system XIDs");
            return refuse(p, cmd, STATUS_SAP_NO_XID.value(), blob_none(XID_TEST), why);
        }
        // The response's information field is the answer's DATA-IN: the system offers room
        // for the largest XID the port carries (0x100 bytes), and a response is
        // delivered whole or not at all.
        if room < XID_MAX_LEN {
            return short_data_in("XID command", room, XID_MAX_LEN, cmd);
        }
        let ticket = self.ticket();
        let mut out = Vec::new();
        let s = self.find(handle).expect("found above");
        s.send_xid(cmd.data_out.to_vec(), step, &mut out);
        self.held.push(Held { ticket, handle, waits: Waits::Xid { corr } });
        p.note(format!("LAN| step {step} station {handle:#010x} XID command, {len:#x} bytes (correlator {corr:#010x})"));
        self.station_events(p, handle, out, step);
        Outcome::Pending { ticket }
    }

    fn connect_or_disconnect(&mut self, p: &mut dyn StationPort, cmd: &Command<'_>) -> Outcome {
        let what = if cmd.code == CONNECT { "connect" } else { "disconnect" };
        if cmd.block.len() < 0x0c || cmd.block_len() != Some(0x0c) {
            return Outcome::Halt(format!(
                "LAN| {what} block is not 0x0c bytes (the refusal would be {:#010x}): {}",
                STATUS_BAD_BLOCK.value(),
                cmd.dump()
            ));
        }
        let handle = cmd.u32_at(8).unwrap_or(0);
        let step = cmd.step;
        let Some(s) = self.find(handle) else {
            return refuse(p, cmd, STATUS_NO_STATION.value(), blob_u32(cmd.code, 0), format!("{what} names {handle:#010x}, no open station"));
        };
        let state = s.state;
        let corr = s.correlator;
        let asked = self.connect_asked.iter().any(|(h, _)| *h == handle);
        let mut out = Vec::new();
        let s = self.find(handle).expect("found above");
        let waits = match (cmd.code, state) {
            (CONNECT, llc2::State::Disconnected) => {
                s.connect(step, &mut out);
                Waits::Connect
            }
            (DISCONNECT, llc2::State::Connected) => {
                s.disconnect(step, &mut out);
                Waits::Disconnect
            }
            (DISCONNECT, llc2::State::Disconnected) if asked => {
                // The remote is connecting and the system was asked (0x4d00): the port
                // refuses it.
                return refuse(p, cmd, STATUS_DISCONNECT_WHILE_ASKED.value(), blob_u32(DISCONNECT, 0), "disconnect while the remote's connect is asked");
            }
            (DISCONNECT, llc2::State::Connecting) => {
                // The port ends the connect and the sends 0x33002a5c, sends DISC, and
                // holds the disconnect for its answer.
                s.disconnect(step, &mut out);
                self.finish(handle, |w| *w == Waits::Connect, STATUS_SENDS_DROPPED.value(), |_| Some(blob_u32(CONNECT, 0)));
                p.note(format!("{FAILED}step {step} station {handle:#010x}: disconnect while connecting: the connect ends 0x33002a5c"));
                Waits::Disconnect
            }
            (DISCONNECT, llc2::State::Rejecting) => {
                // After the station's own FRMR the port sends DM and completes the
                // disconnect, or the system would wait for it forever.
                s.abandon(&mut out);
                self.finish(handle, |w| matches!(w, Waits::Send(_)), STATUS_SENDS_DROPPED.value(), ended_blob);
                p.note(format!("LAN| step {step} station {handle:#010x} disconnect after its FRMR: DM, disconnected"));
                self.station_events(p, handle, out, step);
                return Outcome::CompleteWith { status: STATUS_PORT_CLEAN.value(), reply: blob_u32(DISCONNECT, corr) };
            }
            (DISCONNECT, llc2::State::Disconnected) => {
                // Nothing to disconnect: the port sends DM and ends the command with
                // 0x33002a83; the system sends it when it drops a link the remote
                // never connected.
                s.refuse(false, &mut out);
                p.note(format!("LAN| step {step} station {handle:#010x} disconnect while not connected: DM, 0x33002a83"));
                self.station_events(p, handle, out, step);
                return Outcome::CompleteWith { status: STATUS_NOT_CONNECTED.value(), reply: blob_u32(DISCONNECT, 0) };
            }
            // What the port refuses in a connect or disconnect: the blob is the code and 0.
            (_, state) => {
                let status = match state {
                    llc2::State::Connected => STATUS_ALREADY_CONNECTED.value(),
                    llc2::State::Connecting => STATUS_CONNECTING.value(),
                    _ => STATUS_WRONG_STATE.value(),
                };
                return refuse(p, cmd, status, blob_u32(cmd.code, 0), format!("{what} on a station {state:?}"));
            }
        };
        if cmd.code == DISCONNECT {
            // The sends the disconnect drops end now.
            self.finish(handle, |w| matches!(w, Waits::Send(_)), STATUS_SENDS_DROPPED.value(), ended_blob);
        }
        let ticket = self.ticket();
        self.held.push(Held { ticket, handle, waits });
        p.note(format!("LAN| step {step} station {handle:#010x} {what}"));
        self.station_events(p, handle, out, step);
        Outcome::Pending { ticket }
    }

    fn send_i_frames(&mut self, p: &mut dyn StationPort, cmd: &Command<'_>) -> Outcome {
        let entry_len = if cmd.code == SEND { SEND_ENTRY_LEN } else { SEND_SEGMENTED_ENTRY_LEN };
        let len = cmd.block.len();
        if len == 0 || len % entry_len != 0 {
            return Outcome::Halt(format!("LAN| I-frame send block of {len:#x} bytes is not whole entries: {}", cmd.dump()));
        }
        let mut data = cmd.data_out;
        let mut handle = None;
        // Each entry's I-field (0x0d10), or its PIU's TH and RH and the RU (0x0d12, cut into
        // segments once the station is known).
        let mut pieces: Vec<(Option<PiuHeaders>, Vec<u8>)> = Vec::new();
        for e in cmd.block.chunks(entry_len) {
            let h = u32::from_be_bytes([e[8], e[9], e[10], e[11]]);
            let n = if cmd.code == SEND {
                u16::from_be_bytes([e[4], e[5]]) as usize
            } else {
                u32::from_be_bytes([e[4], e[5], e[6], e[7]]) as usize
            };
            if u16::from_be_bytes([e[0], e[1]]) as usize != entry_len || u16::from_be_bytes([e[2], e[3]]) != cmd.code {
                return Outcome::Halt(format!("LAN| I-frame send entry not as decoded: {}", cmd.dump()));
            }
            if *handle.get_or_insert(h) != h {
                return Outcome::Halt(format!("LAN| one I-frame send names two stations: {}", cmd.dump()));
            }
            if data.len() < n {
                return Outcome::Halt(format!("LAN| I-frame send entry asks {n:#x} bytes of {:#x}: {}", data.len(), cmd.dump()));
            }
            let (f, rest) = data.split_at(n);
            let th_rh = (cmd.code == SEND_SEGMENTED).then(|| {
                let th: [u8; 6] = e[0x0c..0x12].try_into().expect("six bytes");
                let rh: [u8; 3] = e[0x12..0x15].try_into().expect("three bytes");
                (th, rh)
            });
            pieces.push((th_rh, f.to_vec()));
            data = rest;
        }
        // What the port refuses, in order: a handle
        // of no station, a segmented send on a station not segmenting, an I-field longer
        // than the station's largest, then by the station's state.  The blob names the code
        // alone.  (The system never reads the status; the station's recovery is what the
        // port reports of it.)
        let step = cmd.step;
        let refused = || blob_none(cmd.code);
        let handle = handle.unwrap_or(0);
        let Some((state, max_i, segmenting, corr)) =
            self.find(handle).map(|s| (s.state, s.params.max_i, s.params.segmenting, s.correlator))
        else {
            return refuse(p, cmd, STATUS_NO_STATION.value(), refused(), format!("an I-frame send names {handle:#010x}, no open station"));
        };
        if cmd.code == SEND_SEGMENTED && !segmenting {
            return refuse(p, cmd, STATUS_NOT_SEGMENTING.value(), refused(), format!("a segmented send on station {handle:#010x}, not segmenting"));
        }
        let segment = max_i.saturating_sub(9) as usize;
        let mut fields = Vec::new();
        let mut segments = Vec::new();
        for (i, (th_rh, f)) in pieces.into_iter().enumerate() {
            let before = fields.len();
            match th_rh {
                None => fields.push((i as u16, f)),
                Some(_) if segment == 0 => {
                    let why = format!("a segmented send on station {handle:#010x}, its largest I-field {max_i:#x} holding no RU");
                    return refuse(p, cmd, STATUS_TOO_LONG.value(), refused(), why);
                }
                Some((th, rh)) => fields.extend(segment_piu(th, rh, &f, segment).into_iter().map(|x| (i as u16, x))),
            }
            segments.push((fields.len() - before) as u16);
        }
        if let Some((_, f)) = fields.iter().find(|(_, f)| f.len() as u32 > max_i) {
            let why = format!("an I-field of {:#x} bytes, the station's largest {max_i:#x}", f.len());
            return refuse(p, cmd, STATUS_TOO_LONG.value(), refused(), why);
        }
        // Only a connected station sends; while its FRMR is out 0x47002a6a; any other state
        // 0x33002a5e.  (A send is not held while the station resends after a REJ or a poll: the
        // port resends at once, so it has no such state.)
        match state {
            llc2::State::Connected => {}
            llc2::State::Rejecting => {
                return refuse(p, cmd, STATUS_FRMR_SENT.value(), refused(), format!("an I-frame send on station {handle:#010x}, its FRMR out"))
            }
            // A send meeting a link the partner has just taken down is the race every link
            // end allows: the port's trace classes this 0x33002a5e with the expected outcomes,
            // as it does a station closed (0x33002020).
            llc2::State::Disconnected => {
                let why = format!("an I-frame send on station {handle:#010x}, Disconnected (the link went down before it)");
                return refuse_expected(p, cmd, STATUS_NOT_CONNECTED_UI.value(), refused(), why);
            }
            other => {
                return refuse(p, cmd, STATUS_NOT_CONNECTED_UI.value(), refused(), format!("an I-frame send on a station {other:?}"));
            }
        }
        let mut out = Vec::new();
        let mut left = Vec::new();
        for (entry, f) in fields {
            self.next_tag += 1;
            let tag = self.next_tag;
            left.push((entry, tag));
            let s = self.find(handle).expect("found above");
            s.send(f, tag, step, &mut out);
        }
        let ticket = self.ticket();
        let wait = SendWait { code: cmd.code, corr, segments, left };
        self.held.push(Held { ticket, handle, waits: Waits::Send(wait) });
        self.station_events(p, handle, out, step);
        Outcome::Pending { ticket }
    }

    /// An 802.3 frame that is not unnumbered information: a link station's.  `None` when
    /// no LLC type 2 SAP of the port takes it (the frame goes the unit-data way).
    pub fn station_frame(&mut self, p: &mut dyn StationPort, frame: &[u8], step: u64) -> Option<Vec<InboundRecord>> {
        if frame.len() < 17 {
            return None;
        }
        let tl = u16::from_be_bytes([frame[12], frame[13]]) as usize;
        if !(3..0x0600).contains(&tl) || 14 + tl > frame.len() {
            return None;
        }
        let llc = &frame[14..14 + tl];
        if llc[2] & 0xef == llc2::control::UI {
            return None;
        }
        let dsap = llc[0];
        // Every frame this path takes -- a station's, or one the port answers itself -- goes
        // in the communications trace as received, before anything the port sends back.
        if (dsap == NULL_SAP || dsap == GLOBAL_SAP) && !p.saps().is_empty() {
            p.trace_received(frame, step);
            return self.null_or_global_sap(p, llc, &frame[6..12], step);
        }
        let sap = p.saps().into_iter().find(|s| s.sap == dsap)?;
        let src: [u8; 6] = frame[6..12].try_into().expect("six bytes");
        let pdu = match llc2::parse(llc) {
            Ok(p) => p,
            Err(e) if sap.kind == 3 => {
                p.trace_received(frame, step);
                p.dropped();
                p.note(format!("{FAILED}step {step} an LLC frame from {} does not parse ({e:?}): dropped", super::fmt_mac(&src)));
                return Some(Vec::new());
            }
            Err(_) => return None,
        };
        // What the port answers itself on any open SAP, station or none: a TEST command
        // is echoed, and an IEEE 802.2 XID command (format 0x81) is answered with the LLC's
        // own XID -- class 1 or 3 by the SAP's LLC types, the receive window the station's TW
        // or, with no station, the one the command named.  SNA and null XIDs go to the system.
        if let (llc2::Control::U { kind, pf }, false) = (pdu.control, pdu.response) {
            let station_tw = self.list.iter().find(|s| s.is_for(&src, pdu.ssap, dsap)).map(|s| s.params.tw);
            let answer = match kind {
                llc2::Unnumbered::Test => Some((llc2::Unnumbered::Test, pdu.info.to_vec(), "TEST response")),
                llc2::Unnumbered::Xid if pdu.info.len() == 3 && pdu.info[0] == 0x81 => {
                    let class = if sap.kind == 1 { 1 } else { 3 };
                    let rw = station_tw.map_or(pdu.info[2] & 0xfe, |tw| tw << 1);
                    Some((llc2::Unnumbered::Xid, vec![0x81, class, rw], "IEEE 802.2 XID response"))
                }
                _ => None,
            };
            if let Some((kind, info, what)) = answer {
                p.trace_received(frame, step);
                let r = llc2::build(pdu.ssap, dsap, true, llc2::Control::U { kind, pf }, &info);
                self.station_transmit(p, &src, &r, step, what);
                return Some(Vec::new());
            }
        }
        if sap.kind != 3 {
            return None;
        }
        p.trace_received(frame, step);
        let raw_control = &llc[2..llc.len() - pdu.info.len()];
        let Some(at) = self.list.iter().position(|s| s.is_for(&src, pdu.ssap, dsap)) else {
            if pdu.control == (llc2::Control::U { kind: llc2::Unnumbered::Xid, pf: true }) && !pdu.response {
                if let Some(recs) = self.remote_calls_in(p, src, pdu.ssap, dsap, pdu.info, step) {
                    return Some(recs);
                }
            }
            self.unsolicited += 1;
            let what = format!("{:?} from {} SAP {:02x} to SAP {dsap:02x}", pdu.control, super::fmt_mac(&src), pdu.ssap);
            // No station is the disconnected mode (IEEE 802.2): a response is ignored; an I
            // or supervisory command, or DISC, is answered with DM, F = P
            let dm_pf = match pdu.control {
                llc2::Control::I { pf, .. } | llc2::Control::S { pf, .. } | llc2::Control::U { kind: llc2::Unnumbered::Disc, pf } if !pdu.response => Some(pf),
                _ => None,
            };
            if pdu.response {
                p.note(format!("LAN| step {step} {what}: a response no station is open to (one that closed): ignored"));
            } else if let Some(pf) = dm_pf {
                let dm = llc2::build(pdu.ssap, dsap, true, llc2::Control::U { kind: llc2::Unnumbered::Dm, pf }, &[]);
                self.station_transmit(p, &src, &dm, step, &format!("DM: {what}, no station is open to it"));
            } else {
                p.note(format!("{FAILED}step {step} {what}: no station is open to it (a remote calling in is not taken yet): dropped"));
            }
            return Some(Vec::new());
        };
        let mut out = Vec::new();
        let s = &mut self.list[at];
        let handle = s.handle;
        s.on_pdu(&pdu, raw_control, step, &mut out);
        Some(self.station_events(p, handle, out, step))
    }

    /// A frame to the null SAP (00) or the global SAP (FF) while a line is up: the port
    /// answers a TEST command (the information field echoed) and an XID command (its own IEEE
    /// 802.2 XID) itself -- as the null SAP (class I), or, for the global SAP, from every open
    /// SAP (class I or II by the SAP's LLC types).  Nothing goes up; anything else to these
    /// SAPs is dropped.
    fn null_or_global_sap(&mut self, p: &mut dyn StationPort, llc: &[u8], src: &[u8], step: u64) -> Option<Vec<InboundRecord>> {
        let src: [u8; 6] = src.try_into().ok()?;
        let Ok(pdu) = llc2::parse(llc) else {
            p.dropped();
            return Some(Vec::new());
        };
        let llc2::Control::U { kind, pf } = pdu.control else { return Some(Vec::new()) };
        if pdu.response || !matches!(kind, llc2::Unnumbered::Test | llc2::Unnumbered::Xid) {
            return Some(Vec::new());
        }
        let from: Vec<(u8, u8)> = if pdu.dsap == NULL_SAP {
            vec![(NULL_SAP, 1)]
        } else {
            p.saps().iter().map(|s| (s.sap, if s.kind == 1 { 1 } else { 3 })).collect()
        };
        // The receive window an IEEE XID names: the one the command offered, as the port
        // answers when no station is open.
        let rw = if pdu.info.len() == 3 && pdu.info[0] == 0x81 { pdu.info[2] & 0xfe } else { 0 };
        for (sap, class) in from {
            let (info, what) = match kind {
                llc2::Unnumbered::Test => (pdu.info.to_vec(), "TEST response"),
                _ => (vec![0x81, class, rw], "IEEE 802.2 XID response"),
            };
            let r = llc2::build(pdu.ssap, sap, true, llc2::Control::U { kind, pf }, &info);
            let what = format!("{what} from SAP {sap:02x} to SAP {:02x} (its command was to SAP {:02x})", pdu.ssap, pdu.dsap);
            self.station_transmit(p, &src, &r, step, &what);
        }
        Some(Vec::new())
    }

    /// The guest took a record the port sent up.  For a `0x4c20` -- a request the system
    /// answers -- its response carries the answer: the extended status and the reply area's
    /// bytes (the response data), acted on by [`LanIoa::xid_answer`].  A response with no
    /// extended status ends the request with nothing sent.
    pub fn station_record_taken(&mut self, p: &mut dyn StationPort, t: &Taken<'_>) {
        let at = super::AUTOSEND_BLOCK_AT;
        let block = t.buffer.get(at..at + XID_RECEIVED_LEN.value() as usize);
        let code = block.map(|b| u16::from_be_bytes([b[2], b[3]]));
        if t.error() && (code == Some(CONNECT_ASKED.value()) || code == Some(XID_RECEIVED.value())) {
            return self.request_ended_in_error(p, t, code == Some(CONNECT_ASKED.value()));
        }
        if code == Some(CONNECT_ASKED.value()) {
            return self.connect_answer(p, t);
        }
        let Some(block) = block.filter(|b| u16::from_be_bytes([b[2], b[3]]) == XID_RECEIVED.value()) else { return };
        match t.ext {
            Some(ext) => self.xid_answer(p, &ext, t.reply, t.step),
            None => {
                let (kind, named) = (block[7], u32::from_be_bytes(block[8..12].try_into().expect("four bytes")));
                let handle = self
                    .list
                    .iter()
                    .find(|s| if kind == 2 { s.handle == named } else { s.correlator == named && s.conn == t.conn })
                    .map(|s| s.handle);
                if let Some(h) = handle {
                    self.asked.retain(|(x, _)| *x != h);
                }
                let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
                p.note(format!(
                    "{FAILED}step {} the guest took a 0x4c20 (kind {kind}, {named:#010x}) with no answer: response wire {} (status {:#010x}); no XID response sent",
                    t.step,
                    hex(t.wire),
                    t.status()
                ));
            }
        }
    }

    /// The system's answer to a `0x4c20` (its response to that request, naming `0x8c20`):
    /// the 16-byte extended status `{+0 u32 the station's handle, +4 u16 the response data's
    /// length, +6 u16 0x8c20, +8 u32 the action, +0x0c 0}` and the response data (the
    /// system's XID).  What each action does: 0 and 2 send the XID
    /// response -- F the command's P, the response data its information field (none: a null
    /// XID) --, 1 and 3 send nothing, 4 and 5 send the adapter's own (IEEE 802.2) XID; 2, 3 and
    /// 5 also close a station the port made for a remote that called in.
    pub fn xid_answer(&mut self, p: &mut dyn StationPort, ext: &[u8], data: &[u8], step: u64) {
        let Some(a) = XidAnswer::decode(ext) else {
            let hex = ext.iter().map(|b| format!("{b:02x}")).collect::<String>();
            p.note(format!("{FAILED}step {step} an answer to 0x4c20 whose extended status is not as decoded: {hex}"));
            return;
        };
        let handle = a.handle;
        let Some(at) = self.asked.iter().position(|(h, _)| *h == handle) else {
            if let Some(i) = self.asked_closed.iter().position(|h| *h == handle) {
                // The station closed with the request out (the system closes a remote's
                // call-in station when its own open to that remote collides with it): the port
                // finds no request for the answer and drops it.
                self.asked_closed.remove(i);
                p.note(format!(
                    "LAN| step {step} the system answered an XID for station {handle:#010x} (action {}), closed since with the request out: dropped",
                    a.action
                ));
                return;
            }
            p.note(format!(
                "{FAILED}step {step} the system answered an XID for station {handle:#010x} (action {}), which has none out: dropped",
                a.action
            ));
            return;
        };
        let (_, pf) = self.asked.remove(at);
        self.xid_answered += 1;
        let Some(s) = self.list.iter().find(|s| s.handle == handle) else {
            p.note(format!("{FAILED}step {step} the system answered an XID for station {handle:#010x}, closed since: dropped"));
            return;
        };
        let provisional = s.provisional;
        if a.len as usize > data.len() {
            p.note(format!(
                "{FAILED}step {step} station {handle:#010x}: the system's XID answer names {:#x} bytes and carries {:#x}: nothing sent",
                a.len,
                data.len()
            ));
            return;
        }
        let mut out = Vec::new();
        let what = match a.action {
            0 | 2 => {
                let s = self.find(handle).expect("found above");
                s.answer_xid(&data[..a.len as usize], pf, &mut out);
                format!("XID response, {:#x} bytes", a.len)
            }
            1 | 3 => "no response".into(),
            4 | 5 => {
                let s = self.find(handle).expect("found above");
                let class = if p.saps().iter().any(|x| x.sap == s.sap && x.kind == 1) { 1 } else { 3 };
                let info = [0x81, class, s.params.tw << 1];
                s.answer_xid(&info, pf, &mut out);
                "the port's own XID response".into()
            }
            n => {
                p.note(format!(
                    "{FAILED}step {step} station {handle:#010x}: the system answered an XID with action {n}, which the port does not take: nothing sent"
                ));
                return;
            }
        };
        p.note(format!("LAN| step {step} station {handle:#010x}: the system answered the remote's XID (action {}): {what}", a.action));
        self.station_events(p, handle, out, step);
        // A remote with no varied-on controller to match (deleted, varied off, or never
        // created) is declined like this, action 3, at once, and the system logs CPI591A.  It
        // keeps declining every retry of that connection attempt: the controller is
        // auto-created (AUTOCRTCTL(*YES)), or a varied-off one varied on, only for a new
        // attempt -- the remote's operator answering its contact-failed inquiry with R.
        // The 0x4c20 records of the declined and the
        // accepted attempts are alike: it is the system's behaviour, not the port's.
        if matches!(a.action, 2 | 3 | 5) && provisional {
            self.drop_station(handle);
            p.note(format!("LAN| step {step} station {handle:#010x} (a remote that called in) closed: the system declined it"));
        }
    }

    /// The system's answer to a `0x4d00`: an extended status `{+0 u32 the station's handle, +4
    /// u16 0, +6 u16 0x8d00, +8 u32 the action}` (`d3e20000 0000 8d00
    /// 00000000` for a station the system opened).  Action 0 takes the connection: UA, F = the
    /// SABME's P, and the station is up; any other refuses it with DM.  A response with no
    /// extended status ends the request with nothing sent, so the remote's next SABME asks
    /// again.
    /// A `0x4c20` or `0x4d00` the system ended with an error completion (status type 0xc2):
    /// it does so for a record still pending on a connection it is closing -- a normal
    /// close, not a fault.  No answer came, so nothing is sent to the remote; the request is
    /// no longer out, and the station stays as it is: the connection's close takes the
    /// stations it owns, and a station the port made for a remote that called in is asked
    /// about again at the remote's next XID.  (The IEEE 802.2 reading: an unanswered XID or
    /// SABME is the remote's to retry.)
    fn request_ended_in_error(&mut self, p: &mut dyn StationPort, t: &Taken<'_>, connect: bool) {
        let at = super::AUTOSEND_BLOCK_AT;
        let Some(b) = t.buffer.get(at..at + 0x0c) else { return };
        let (kind, named) = (b[7], u32::from_be_bytes(b[8..12].try_into().expect("four bytes")));
        let handle = self
            .list
            .iter()
            .find(|s| if kind == 2 { s.handle == named } else { s.correlator == named && s.conn == t.conn })
            .map(|s| s.handle);
        if let Some(h) = handle {
            if connect {
                self.connect_asked.retain(|(x, _)| *x != h);
            } else {
                self.asked.retain(|(x, _)| *x != h);
            }
        }
        p.note(format!(
            "LAN| step {} {} for {named:#010x} (kind {kind}) ended in error by the system (connection closing): nothing sent",
            t.step,
            if connect { "0x4d00" } else { "0x4c20" }
        ));
    }

    fn connect_answer(&mut self, p: &mut dyn StationPort, t: &Taken<'_>) {
        let at = super::AUTOSEND_BLOCK_AT;
        let Some(b) = t.buffer.get(at..at + CONNECT_ASKED_LEN.value() as usize) else { return };
        let (kind, named) = (b[7], u32::from_be_bytes(b[8..12].try_into().expect("four bytes")));
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let handle = self
            .list
            .iter()
            .find(|s| if kind == 2 { s.handle == named } else { s.correlator == named && s.conn == t.conn })
            .map(|s| s.handle);
        let Some(handle) = handle else {
            p.note(format!("{FAILED}step {} the system answered 0x4d00 for {named:#010x} (kind {kind}), closed since: dropped", t.step));
            return;
        };
        let pf = self.connect_asked.iter().find(|(h, _)| *h == handle).map_or(true, |(_, p)| *p);
        self.connect_asked.retain(|(h, _)| *h != handle);
        let answer = t.ext.filter(|e| u16::from_be_bytes([e[6], e[7]]) == CONNECT_ANSWER.value() && e[0..4] == handle.to_be_bytes());
        let Some(e) = answer else {
            p.note(format!(
                "{FAILED}step {} station {handle:#010x}: the system took 0x4d00 with no answer it names (wire {}, extended status {}): nothing sent",
                t.step,
                hex(t.wire),
                t.ext.map_or("none".into(), |e| hex(&e))
            ));
            return;
        };
        let action = u32::from_be_bytes(e[8..12].try_into().expect("four bytes"));
        let mut out = Vec::new();
        let s = self.find(handle).expect("found above");
        if action == 0 {
            s.accept(pf, t.step, &mut out);
            p.note(format!("LAN| step {} station {handle:#010x}: the system took the remote's connection: UA", t.step));
        } else {
            s.refuse(pf, &mut out);
            p.note(format!("LAN| step {} station {handle:#010x}: the system refused the remote's connection (action {action}): DM", t.step));
        }
        self.station_events(p, handle, out, t.step);
    }

    /// A station goes: what waited on it ends with the station-closed status.
    fn drop_station(&mut self, handle: u32) {
        self.list.retain(|s| s.handle != handle);
        self.finish(handle, |_| true, STATUS_STATION_CLOSED.value(), ended_blob);
        self.assembling.retain(|(h, _)| *h != handle);
        self.assembly_cap_told.retain(|h| *h != handle);
        self.asked.retain(|(h, _)| *h != handle);
        self.connect_asked.retain(|(h, _)| *h != handle);
    }

    /// Run the stations' timers.
    pub fn stations_tick(&mut self, p: &mut dyn StationPort, step: u64) -> Vec<InboundRecord> {
        let due: Vec<u32> = self
            .list
            .iter()
            .filter(|s| s.next_deadline().is_some_and(|at| at <= step))
            .map(|s| s.handle)
            .collect();
        let mut recs = Vec::new();
        for handle in due {
            let mut out = Vec::new();
            if let Some(s) = self.find(handle) {
                s.tick(step, &mut out);
            }
            recs.extend(self.station_events(p, handle, out, step));
        }
        recs
    }

    /// A connection closed: its stations go, and what waited on them with it.
    pub fn stations_closed(&mut self, conn: u32) {
        let gone: Vec<u32> = self.list.iter().filter(|s| s.conn == conn).map(|s| s.handle).collect();
        self.list.retain(|s| s.conn != conn);
        self.held.retain(|h| !gone.contains(&h.handle));
        self.assembling.retain(|(h, _)| !gone.contains(h));
        self.assembly_cap_told.retain(|h| !gone.contains(h));
        for h in gone {
            self.forget_asked(h);
        }
    }

    fn station_transmit(&mut self, p: &mut dyn StationPort, dst: &[u8; 6], llc: &[u8], step: u64, what: &str) -> bool {
        let mut frame = Vec::with_capacity(14 + llc.len());
        frame.extend_from_slice(dst);
        frame.extend_from_slice(&p.address());
        frame.extend_from_slice(&(llc.len() as u16).to_be_bytes());
        frame.extend_from_slice(llc);
        p.transmit(&frame, step, what)
    }

    /// Act on what a station asked: frames to the wire, records up, commands completed.
    fn station_events(&mut self, p: &mut dyn StationPort, handle: u32, events: Vec<LsEvent>, step: u64) -> Vec<InboundRecord> {
        let mut recs = Vec::new();
        let Some(s) = self.list.iter().find(|s| s.handle == handle) else { return recs };
        let (mac, corr, conn) = (s.params.remote_mac, s.correlator, s.conn);
        let (tag, remote_sap, local_sap, segmenting) = (s.params.tag, s.params.remote_sap, s.sap, s.params.segmenting);
        let provisional = s.provisional;
        let sap_corr = p.saps().iter().find(|x| x.sap == local_sap).map_or(0, |x| x.correlator);
        for e in events {
            match e {
                LsEvent::Frame(llc) => {
                    // Command or response said: two stations whose idle timers run out together
                    // each send a poll and answer the other's, two RRs at once on each side.
                    let what = match llc2::parse(&llc) {
                        Ok(p) => format!("LLC {:?} {} for station {handle:#010x}", p.control, if p.response { "response" } else { "command" }),
                        Err(e) => format!("LLC {e:?} for station {handle:#010x}"),
                    };
                    self.station_transmit(p, &mac, &llc, step, &what);
                }
                LsEvent::Data(info) => {
                    let ups = if segmenting { self.reassemble(handle, info) } else { vec![Up::Field(info)] };
                    if std::mem::take(&mut self.assembly_cap_hit) && !self.assembly_cap_told.contains(&handle) {
                        self.assembly_cap_told.push(handle);
                        p.note(format!(
                            "{FAILED}step {step} station {handle:#010x}: the partner has {ASSEMBLY_MAX_PER_STATION} FID2 PIUs part sent at once; the oldest goes up as it is to make room (told once a station)"
                        ));
                    }
                    for u in ups {
                        match u {
                            Up::Field(info) => {
                                let mut b = vec![0u8; I_RECEIVED_LEN.value() as usize];
                                b[0..2].copy_from_slice(&I_RECEIVED_LEN.value().to_be_bytes());
                                b[2..4].copy_from_slice(&I_RECEIVED.value().to_be_bytes());
                                b[4..6].copy_from_slice(&(info.len() as u16).to_be_bytes());
                                b[8..12].copy_from_slice(&corr.to_be_bytes());
                                recs.push(up_record(&b, &info, conn, format!("{} bytes for station {handle:#010x}", info.len())));
                            }
                            Up::Piu { th, rh, ru } => {
                                let mut b = vec![0u8; PIU_RECEIVED_LEN.value() as usize];
                                b[0..2].copy_from_slice(&PIU_RECEIVED_LEN.value().to_be_bytes());
                                b[2..4].copy_from_slice(&PIU_RECEIVED.value().to_be_bytes());
                                b[4..8].copy_from_slice(&(ru.len() as u32).to_be_bytes());
                                b[8..12].copy_from_slice(&corr.to_be_bytes());
                                b[0x10..0x16].copy_from_slice(&th);
                                b[0x16..0x19].copy_from_slice(&rh);
                                p.note(format!(
                                    "LAN| step {step} station {handle:#010x}: PIU up (0x4d12), TH {} RH {} RU {} bytes",
                                    th.iter().map(|x| format!("{x:02x}")).collect::<String>(),
                                    rh.iter().map(|x| format!("{x:02x}")).collect::<String>(),
                                    ru.len()
                                ));
                                let why = format!("a PIU of {} RU bytes for station {handle:#010x}", ru.len());
                                recs.push(piu_record(&b, ru, conn, why));
                            }
                        }
                    }
                }
                LsEvent::Acked(tag) => {
                    let mut finished = None;
                    for h in self.held.iter_mut().filter(|h| h.handle == handle) {
                        if let Waits::Send(w) = &mut h.waits {
                            if let Some(i) = w.left.iter().position(|(_, t)| *t == tag) {
                                w.left.remove(i);
                                if w.left.is_empty() {
                                    finished = Some((h.ticket, w.reply()));
                                }
                                break;
                            }
                        }
                    }
                    if let Some((t, reply)) = finished {
                        self.held.retain(|h| h.ticket != t);
                        self.complete(t, STATUS_PORT_CLEAN.value(), Some(reply), Vec::new());
                    }
                }
                LsEvent::Connected => {
                    p.note(format!("LAN| step {step} station {handle:#010x} connected"));
                    self.finish(handle, |w| *w == Waits::Connect, STATUS_PORT_CLEAN.value(), |_| Some(blob_u32(CONNECT, corr)));
                }
                LsEvent::ConnectFailed(why) => {
                    p.note(format!("{FAILED}step {step} station {handle:#010x} connect failed: {why:?}"));
                    let status = match why {
                        Why::RemoteDm => STATUS_REMOTE_DM.value(),
                        _ => STATUS_NO_ANSWER.value(),
                    };
                    self.finish(handle, |w| *w == Waits::Connect, status, |_| Some(blob_u32(CONNECT, 0)));
                }
                LsEvent::DisconnectDone => {
                    p.note(format!("LAN| step {step} station {handle:#010x} disconnected"));
                    self.finish(handle, |w| *w == Waits::Disconnect, STATUS_PORT_CLEAN.value(), |_| Some(blob_u32(DISCONNECT, corr)));
                }
                LsEvent::DisconnectFailed(why) => {
                    let status = match why {
                        Why::RemoteDm => STATUS_REMOTE_DM.value(),
                        _ => STATUS_NO_ANSWER.value(),
                    };
                    p.note(format!("{FAILED}step {step} station {handle:#010x} disconnect ended {status:#010x}: {why:?}"));
                    self.finish(handle, |w| *w == Waits::Disconnect, status, |_| Some(blob_u32(DISCONNECT, 0)));
                }
                LsEvent::Disconnected(why) => {
                    let reason = why.reason();
                    // The partner's DISC is how a link ends normally; a DM out of turn, a frame
                    // reject or a remote that stopped answering is a fault.
                    let mark = if why == Why::RemoteDisc { "LAN| " } else { FAILED };
                    p.note(format!("{mark}step {step} station {handle:#010x} went down: {why:?} (0x4d01 reason {reason})"));
                    let status = match why {
                        Why::RemoteDm => STATUS_REMOTE_DM.value(),
                        _ => STATUS_NO_ANSWER.value(),
                    };
                    // A disconnect of our own the remote answered some other way ends too.
                    self.finish(handle, |w| *w == Waits::Disconnect, status, |_| Some(blob_u32(DISCONNECT, 0)));
                    self.finish(handle, |w| matches!(w, Waits::Send(_)), status, ended_blob);
                    let mut b = vec![0u8; STATION_DOWN_LEN.value() as usize];
                    b[0..2].copy_from_slice(&STATION_DOWN_LEN.value().to_be_bytes());
                    b[2..4].copy_from_slice(&STATION_DOWN.value().to_be_bytes());
                    b[8..12].copy_from_slice(&corr.to_be_bytes());
                    b[12..16].copy_from_slice(&reason.to_be_bytes());
                    recs.push(up_record(&b, &[], conn, format!("station {handle:#010x} down ({why:?})")));
                }
                LsEvent::FrameReject(r) => {
                    // The port ends the station's sends and tells the system (0x4d1a type 1,
                    // the same status); a FRMR received has it disconnecting meanwhile.
                    let status = match r {
                        Reject::Sent { bits } if bits & 0x04 != 0 => STATUS_FRMR_TOO_LONG.value(),
                        Reject::Sent { .. } | Reject::Resent => STATUS_FRMR_SENT.value(),
                        Reject::Received => STATUS_FRMR_RECEIVED.value(),
                    };
                    p.note(format!("{FAILED}step {step} station {handle:#010x}: frame reject {r:?}: sends end {status:#010x}, 0x4d1a up"));
                    self.finish(handle, |w| matches!(w, Waits::Send(_)), status, ended_blob);
                    let mut b = vec![0u8; STATION_ERROR_LEN.value() as usize];
                    b[0..2].copy_from_slice(&STATION_ERROR_LEN.value().to_be_bytes());
                    b[2..4].copy_from_slice(&STATION_ERROR.value().to_be_bytes());
                    b[6..8].copy_from_slice(&STATION_ERROR_FRMR.value().to_be_bytes());
                    b[8..12].copy_from_slice(&corr.to_be_bytes());
                    b[12..16].copy_from_slice(&status.to_be_bytes());
                    recs.push(up_record(&b, &[], conn, format!("station {handle:#010x} frame reject ({r:?})")));
                }
                LsEvent::XidResponse(info) => {
                    let (hit, keep): (Vec<Held>, Vec<Held>) =
                        self.held.drain(..).partition(|h| h.handle == handle && matches!(h.waits, Waits::Xid { .. }));
                    self.held = keep;
                    for h in hit {
                        let Waits::Xid { corr: xcorr } = h.waits else { continue };
                        let mut rest = [0u8; 8];
                        rest[..4].copy_from_slice(&xcorr.to_be_bytes());
                        rest[4..6].copy_from_slice(&(info.len() as u16).to_be_bytes());
                        self.complete(h.ticket, STATUS_PORT_CLEAN.value(), Some(station_blob(XID_TEST, &rest)), info.clone());
                    }
                }
                LsEvent::XidCancelled => {
                    self.finish(
                        handle,
                        |w| matches!(w, Waits::Xid { .. }),
                        STATUS_XID_CANCELLED.value(),
                        |_| Some(station_blob(XID_TEST, &[])),
                    );
                }
                LsEvent::XidFailed => {
                    self.finish(
                        handle,
                        |w| matches!(w, Waits::Xid { .. }),
                        STATUS_XID_NO_ANSWER.value(),
                        |_| Some(station_blob(XID_TEST, &[])),
                    );
                }
                LsEvent::XidCommand { info, pf } => {
                    // The port asks the system to answer it: 0x4c20, the XID's information
                    // field as data.  The system's answer is its response to that request
                    // (`xid_answer`).  While one is out the remote's XID commands (its
                    // retries) are dropped.
                    if self.asked.iter().any(|(h, _)| *h == handle) {
                        p.note(format!(
                            "LAN| step {step} station {handle:#010x}: XID command from the remote while the system's answer to the last is out: dropped"
                        ));
                        continue;
                    }
                    self.asked.push((handle, pf));
                    self.xid_asked += 1;
                    let mut b = vec![0u8; XID_RECEIVED_LEN.value() as usize];
                    b[0..2].copy_from_slice(&XID_RECEIVED_LEN.value().to_be_bytes());
                    b[2..4].copy_from_slice(&XID_RECEIVED.value().to_be_bytes());
                    b[4..6].copy_from_slice(&(info.len() as u16).to_be_bytes());
                    // Kind 1 names a station the system opened by its correlator; kind 2 one the
                    // port made for a remote that called in, by its handle.
                    b[6] = tag;
                    b[7] = if provisional { 2 } else { 1 };
                    b[8..12].copy_from_slice(&if provisional { handle } else { corr }.to_be_bytes());
                    b[12..16].copy_from_slice(&sap_corr.to_be_bytes());
                    b[16..22].copy_from_slice(&mac);
                    b[22] = remote_sap;
                    b[23] = local_sap;
                    p.note(format!(
                        "LAN| step {step} station {handle:#010x}: XID command from the remote ({} bytes: {}); asked the system (0x4c20)",
                        info.len(),
                        info.iter().take(48).map(|b| format!("{b:02x}")).collect::<String>()
                    ));
                    recs.push(up_request(&b, &info, conn, format!("XID command for station {handle:#010x}"), Some(XID_REPLY_AREA.value())));
                }
                LsEvent::RemoteConnect { pf } => {
                    // The port asks the system (0x4d00: kind 1 a station
                    // the system opened, by its correlator; kind 2 one the port made, by its
                    // handle) and holds the station until the answer; the remote's SABME
                    // retries meanwhile are not asked again.
                    if self.connect_asked.iter().any(|(h, _)| *h == handle) {
                        continue;
                    }
                    self.connect_asked.push((handle, pf));
                    let mut b = vec![0u8; CONNECT_ASKED_LEN.value() as usize];
                    b[0..2].copy_from_slice(&CONNECT_ASKED_LEN.value().to_be_bytes());
                    b[2..4].copy_from_slice(&CONNECT_ASKED.value().to_be_bytes());
                    b[6] = tag;
                    b[7] = if provisional { 2 } else { 1 };
                    b[8..12].copy_from_slice(&if provisional { handle } else { corr }.to_be_bytes());
                    b[12..16].copy_from_slice(&sap_corr.to_be_bytes());
                    b[16..22].copy_from_slice(&mac);
                    b[22] = remote_sap;
                    b[23] = local_sap;
                    p.note(format!("LAN| step {step} station {handle:#010x}: SABME from the remote; asked the system (0x4d00)"));
                    recs.push(up_request(&b, &[], conn, format!("SABME for station {handle:#010x}"), None));
                }
                LsEvent::RemoteBusy(busy) => {
                    // The port tells the system; it drops a change and the one before it
                    // when that one has not reached the system yet -- the port hands every
                    // record over at once.
                    let mut b = vec![0u8; REMOTE_BUSY_LEN.value() as usize];
                    b[0..2].copy_from_slice(&REMOTE_BUSY_LEN.value().to_be_bytes());
                    b[2..4].copy_from_slice(&REMOTE_BUSY.value().to_be_bytes());
                    b[8..12].copy_from_slice(&corr.to_be_bytes());
                    b[12] = busy as u8;
                    p.note(format!(
                        "LAN| step {step} station {handle:#010x}: the remote {} (0x4d50)",
                        if busy { "is busy (RNR)" } else { "is no longer busy" }
                    ));
                    recs.push(up_record(&b, &[], conn, format!("station {handle:#010x} remote busy {}", busy as u8)));
                }
                LsEvent::Ignored(why) => p.note(format!("LAN| step {step} station {handle:#010x}: {why}")),
            }
        }
        self.release_ui(p, handle, step);
        recs
    }
}

/// A link station's statistics record (`0x0442` types 2 and 6), as the port composes
/// it: `+0 u32` the station's handle, `+4` 0, `+5` its tag (parameter
/// `+0x24`), `+6 u16 0x004c`, `+8` the station's 0x40 bytes of counters, `+0x48` the ten
/// bytes the parameter block opened with (the controller's name).  The counters are the
/// station's ([`super::counters::StationStats`]).
pub fn statistics_record(s: &LinkStation) -> Vec<u8> {
    let mut r = vec![0u8; STATS_STATION_RECORD_LEN.value()];
    r[0..4].copy_from_slice(&s.handle.to_be_bytes());
    r[5] = s.params.tag;
    r[6..8].copy_from_slice(&STATS_STATION_RECORD_TAG.value().to_be_bytes());
    r[8..0x48].copy_from_slice(&s.stats.bytes());
    r[0x48..0x52].copy_from_slice(&s.params.head);
    r
}

pub const STATS_STATION_RECORD_LEN: Declared<usize> = Declared::new(
    0x52,
    "required — the link-station statistics record is 0x52 bytes: handle, 0, tag, 0x004c, 0x40 bytes of counters, the parameter block's first ten bytes",
);
pub const STATS_STATION_RECORD_TAG: Declared<u16> =
    Declared::new(0x004c, "required — the halfword at +6 of the link-station statistics record");

/// Every value this module asserts rather than derives, with its source.
pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    let mut v = vec![
        ("LAN_STATION_HANDLE_PREFIX", format!("{:#010x}", STATION_HANDLE_PREFIX.value()), STATION_HANDLE_PREFIX.source),
        ("LAN_STATION_MAX", format!("{:#x}", STATION_MAX.value()), STATION_MAX.source),
        ("LAN_I_RECEIVED", format!("{:#06x}", I_RECEIVED.value()), I_RECEIVED.source),
        ("LAN_I_RECEIVED_LEN", format!("{:#x}", I_RECEIVED_LEN.value()), I_RECEIVED_LEN.source),
        ("LAN_PIU_RECEIVED", format!("{:#06x}", PIU_RECEIVED.value()), PIU_RECEIVED.source),
        ("LAN_PIU_RECEIVED_LEN", format!("{:#x}", PIU_RECEIVED_LEN.value()), PIU_RECEIVED_LEN.source),
        ("LAN_XID_RECEIVED", format!("{:#06x}", XID_RECEIVED.value()), XID_RECEIVED.source),
        ("LAN_XID_RECEIVED_LEN", format!("{:#x}", XID_RECEIVED_LEN.value()), XID_RECEIVED_LEN.source),
        ("LAN_XID_ANSWER", format!("{:#06x}", XID_ANSWER.value()), XID_ANSWER.source),
        ("LAN_CONNECT_ASKED", format!("{:#06x}", CONNECT_ASKED.value()), CONNECT_ASKED.source),
        ("LAN_CONNECT_ANSWER", format!("{:#06x}", CONNECT_ANSWER.value()), CONNECT_ANSWER.source),
        ("LAN_CONNECT_ASKED_LEN", format!("{:#x}", CONNECT_ASKED_LEN.value()), CONNECT_ASKED_LEN.source),
        ("LAN_XID_REPLY_AREA", format!("{:#x}", XID_REPLY_AREA.value()), XID_REPLY_AREA.source),
        ("LAN_STATS_STATION_RECORD_LEN", format!("{:#x}", STATS_STATION_RECORD_LEN.value()), STATS_STATION_RECORD_LEN.source),
        ("LAN_STATS_STATION_RECORD_TAG", format!("{:#06x}", STATS_STATION_RECORD_TAG.value()), STATS_STATION_RECORD_TAG.source),
        ("LAN_STATION_DOWN", format!("{:#06x}", STATION_DOWN.value()), STATION_DOWN.source),
        ("LAN_STATION_DOWN_LEN", format!("{:#x}", STATION_DOWN_LEN.value()), STATION_DOWN_LEN.source),
        ("LAN_STATUS_NO_ANSWER", format!("{:#010x}", STATUS_NO_ANSWER.value()), STATUS_NO_ANSWER.source),
        ("LAN_STATUS_XID_NO_ANSWER", format!("{:#010x}", STATUS_XID_NO_ANSWER.value()), STATUS_XID_NO_ANSWER.source),
        ("LAN_STATUS_XID_CANCELLED", format!("{:#010x}", STATUS_XID_CANCELLED.value()), STATUS_XID_CANCELLED.source),
        ("LAN_STATUS_XID_OUT", format!("{:#010x}", STATUS_XID_OUT.value()), STATUS_XID_OUT.source),
        ("LAN_STATUS_REMOTE_DM", format!("{:#010x}", STATUS_REMOTE_DM.value()), STATUS_REMOTE_DM.source),
        ("LAN_STATUS_NOT_CONNECTED", format!("{:#010x}", STATUS_NOT_CONNECTED.value()), STATUS_NOT_CONNECTED.source),
        ("LAN_STATUS_STATION_CLOSED", format!("{:#010x}", STATUS_STATION_CLOSED.value()), STATUS_STATION_CLOSED.source),
        ("LAN_STATUS_STATION_EXISTS", format!("{:#010x}", STATUS_STATION_EXISTS.value()), STATUS_STATION_EXISTS.source),
        ("LAN_STATUS_SENDS_DROPPED", format!("{:#010x}", STATUS_SENDS_DROPPED.value()), STATUS_SENDS_DROPPED.source),
        ("LAN_REMOTE_BUSY", format!("{:#06x}", REMOTE_BUSY.value()), REMOTE_BUSY.source),
        ("LAN_REMOTE_BUSY_LEN", format!("{:#x}", REMOTE_BUSY_LEN.value()), REMOTE_BUSY_LEN.source),
        ("LAN_STATUS_NOT_CONNECTED_UI", format!("{:#010x}", STATUS_NOT_CONNECTED_UI.value()), STATUS_NOT_CONNECTED_UI.source),
        ("LAN_STATION_ERROR", format!("{:#06x}", STATION_ERROR.value()), STATION_ERROR.source),
        ("LAN_STATION_ERROR_LEN", format!("{:#x}", STATION_ERROR_LEN.value()), STATION_ERROR_LEN.source),
        ("LAN_STATION_ERROR_FRMR", format!("{}", STATION_ERROR_FRMR.value()), STATION_ERROR_FRMR.source),
        ("LAN_STATUS_FRMR_SENT", format!("{:#010x}", STATUS_FRMR_SENT.value()), STATUS_FRMR_SENT.source),
        ("LAN_STATUS_FRMR_TOO_LONG", format!("{:#010x}", STATUS_FRMR_TOO_LONG.value()), STATUS_FRMR_TOO_LONG.source),
        ("LAN_STATUS_FRMR_RECEIVED", format!("{:#010x}", STATUS_FRMR_RECEIVED.value()), STATUS_FRMR_RECEIVED.source),
        ("LAN_STATUS_NOT_SEGMENTING", format!("{:#010x}", STATUS_NOT_SEGMENTING.value()), STATUS_NOT_SEGMENTING.source),
        ("LAN_STATUS_DISCONNECT_WHILE_ASKED", format!("{:#010x}", STATUS_DISCONNECT_WHILE_ASKED.value()), STATUS_DISCONNECT_WHILE_ASKED.source),
        ("LAN_STATUS_BAD_BLOCK", format!("{:#010x}", STATUS_BAD_BLOCK.value()), STATUS_BAD_BLOCK.source),
        ("LAN_STATUS_NO_STATION", format!("{:#010x}", STATUS_NO_STATION.value()), STATUS_NO_STATION.source),
        ("LAN_STATUS_NO_SAP", format!("{:#010x}", STATUS_NO_SAP.value()), STATUS_NO_SAP.source),
        ("LAN_STATUS_TOO_LONG", format!("{:#010x}", STATUS_TOO_LONG.value()), STATUS_TOO_LONG.source),
        ("LAN_STATUS_BAD_BUSY_FLAG", format!("{:#010x}", STATUS_BAD_BUSY_FLAG.value()), STATUS_BAD_BUSY_FLAG.source),
        ("LAN_STATUS_OPEN_TYPE", format!("{:#010x}", STATUS_OPEN_TYPE.value()), STATUS_OPEN_TYPE.source),
        ("LAN_STATUS_SAP_NO_STATIONS", format!("{:#010x}", STATUS_SAP_NO_STATIONS.value()), STATUS_SAP_NO_STATIONS.source),
        ("LAN_STATUS_NO_SLOT", format!("{:#010x}", STATUS_NO_SLOT.value()), STATUS_NO_SLOT.source),
        ("LAN_STATUS_NOT_NAMED", format!("{:#010x}", STATUS_NOT_NAMED.value()), STATUS_NOT_NAMED.source),
        ("LAN_STATUS_CLOSE_TYPE", format!("{:#010x}", STATUS_CLOSE_TYPE.value()), STATUS_CLOSE_TYPE.source),
        ("LAN_STATUS_NO_CORRELATOR", format!("{:#010x}", STATUS_NO_CORRELATOR.value()), STATUS_NO_CORRELATOR.source),
        ("LAN_STATUS_SAP_NO_XID", format!("{:#010x}", STATUS_SAP_NO_XID.value()), STATUS_SAP_NO_XID.source),
        ("LAN_STATUS_ALREADY_CONNECTED", format!("{:#010x}", STATUS_ALREADY_CONNECTED.value()), STATUS_ALREADY_CONNECTED.source),
        ("LAN_STATUS_CONNECTING", format!("{:#010x}", STATUS_CONNECTING.value()), STATUS_CONNECTING.source),
        ("LAN_STATUS_WRONG_STATE", format!("{:#010x}", STATUS_WRONG_STATE.value()), STATUS_WRONG_STATE.source),
        ("LAN_ASSEMBLY_MAX_BYTES", format!("{:#x}", ASSEMBLY_MAX_BYTES.value()), ASSEMBLY_MAX_BYTES.source),
        ("LAN_ASSEMBLY_SEGMENTS_LIMIT", format!("{:#x}", ASSEMBLY_SEGMENTS_LIMIT.value()), ASSEMBLY_SEGMENTS_LIMIT.source),
    ];
    v.extend(llc2::declarations());
    v
}


// -- the state file (`solstice_formats::state`)
use solstice_formats::state::{Reader as StReader, State as StState, StateError as StError, Writer as StWriter};

solstice_formats::state_struct!(SendWait { code, corr, segments, left });
solstice_formats::state_struct!(UiSend { frames, sap_corr, entries });

impl StState for Waits {
    fn put(&self, w: &mut StWriter) {
        match self {
            Waits::Connect => w.u8(0),
            Waits::Disconnect => w.u8(1),
            Waits::Xid { corr } => {
                w.u8(2);
                w.u32(*corr);
            }
            Waits::Send(s) => {
                w.u8(3);
                w.put(s);
            }
            Waits::Ui(u) => {
                w.u8(4);
                w.put(u);
            }
        }
    }
    fn get(r: &mut StReader) -> Result<Self, StError> {
        Ok(match r.u8()? {
            0 => Waits::Connect,
            1 => Waits::Disconnect,
            2 => Waits::Xid { corr: r.u32()? },
            3 => Waits::Send(r.get()?),
            4 => Waits::Ui(r.get()?),
            _ => return Err(r.error("not a held station command")),
        })
    }
}

solstice_formats::state_struct!(Held { ticket, handle, waits });
solstice_formats::state_struct!(Assembly { th, rh, ru, segments });
solstice_formats::state_struct!(Stations {
    list, held, done, next_ticket, next_tag, unsolicited, xid_asked, assembling, asked, xid_answered, connect_asked,
    asked_closed, assembly_cap_told, assembly_cap_hit, assemblies_cut_short
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{code, IopControlIoa, FIRST_ACTIVATION_ID};
    use crate::declarations::{Resource, Topology};
    use crate::lan::{LanIoa, LAYER_LLC, LAYER_MAC, OPEN_SAPS, PROTOCOL_ETHERNET};
    use crate::testing::{block12, Bench, Shared, IN};
    use solstice_bus::ipcf::ServiceSelector;
    use solstice_bus::ring::{OFF_REPLY_BLOB, OFF_REPLY_GATE, REPLY_GATE_VAL};
    use solstice_bus::sink::Event;

    const PEER: [u8; 6] = [0x02, 0x00, 0x35, 0x27, 0x23, 0x0b];

    fn activate_data(layer: u8) -> Vec<u8> {
        let mut d = vec![0u8; 0x14];
        d[0x0c] = PROTOCOL_ETHERNET;
        d[0x0d] = layer;
        d
    }

    /// A port with a wire, its layers up, SAP 04 open for LLC type 2 as the system opens
    /// it (entry `04 03 0140 00000001`): the bench, the wire, the LLC data connection.
    fn port() -> (Bench, solstice_devices::FakePort, u32, std::rc::Rc<std::cell::RefCell<LanIoa>>) {
        let control = IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_FFFF, "6756", "", "")]));
        let wire = solstice_devices::FakePort::new();
        let lan = LanIoa::new(control.activations()).with_wire(Box::new(wire.clone()));
        let (control, _) = Shared::new(control);
        let (lan, handle) = Shared::new(lan);
        let mut b = Bench::new(Box::new(control));
        b.bus.units[0].ioas.insert(0, Box::new(lan));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(LAYER_MAC), &[]).completed();
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(LAYER_LLC), &[]).completed();
        let llc = b.open_to(ServiceSelector::new(0x20, 0x20), FIRST_ACTIVATION_ID + 1, 0x0001_c00a);
        let mut blk = vec![0u8; 0x28];
        blk[0..2].copy_from_slice(&0x28u16.to_be_bytes());
        blk[2..4].copy_from_slice(&OPEN_SAPS.to_be_bytes());
        blk[4..6].copy_from_slice(&0x14u16.to_be_bytes());
        blk[6..8].copy_from_slice(&1u16.to_be_bytes());
        let mut e = vec![0u8; 0x14];
        e[..8].copy_from_slice(&[0x04, 0x03, 0x01, 0x40, 0, 0, 0, 1]);
        b.ring(llc, &blk, &e, &[(IN[0].0, 0x12c)]).completed();
        (b, wire, llc, handle)
    }

    fn params() -> Vec<u8> {
        let mut p = vec![0u8; 0x40];
        p[llc2::param_off::REMOTE_MAC..llc2::param_off::REMOTE_MAC + 6].copy_from_slice(&PEER);
        p[llc2::param_off::REMOTE_SAP] = 0x04;
        for (o, v) in [(0x18, 100u8), (0x19, 10), (0x1a, 1), (0x1b, 10), (0x1c, 1), (0x1d, 2), (0x1f, 1), (0x20, 70), (0x21, 10)] {
            p[o] = v;
        }
        p
    }

    fn blob_of(rec: &[u8]) -> [u8; REPLY_BLOB_LEN] {
        assert_eq!(rec[OFF_REPLY_GATE], REPLY_GATE_VAL, "the reply blob's gate");
        rec[OFF_REPLY_BLOB..OFF_REPLY_BLOB + REPLY_BLOB_LEN].try_into().unwrap()
    }

    fn open(b: &mut Bench, llc: u32) -> u32 {
        open_with(b, llc, &params())
    }

    fn open_with(b: &mut Bench, llc: u32, p: &[u8]) -> u32 {
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&OPEN_STATION.to_be_bytes());
        blk[4..6].copy_from_slice(&0x40u16.to_be_bytes());
        blk[6..8].copy_from_slice(&4u16.to_be_bytes());
        blk[8..12].copy_from_slice(&0xe2c1_d704u32.to_be_bytes());
        blk[12..16].copy_from_slice(&0x0000_7777u32.to_be_bytes());
        let a = b.ring(llc, &blk, p, &[]);
        assert_eq!(a.completed(), 0);
        let blob = blob_of(a.record.as_ref().unwrap());
        assert_eq!(&blob[6..8], &[0xcc, 0x0a]);
        assert_eq!(&blob[12..16], &0x7777u32.to_be_bytes());
        u32::from_be_bytes(blob[8..12].try_into().unwrap())
    }

    /// A frame from the peer to the port carrying `llc`.
    fn from_peer(llc: &[u8]) -> Vec<u8> {
        let mut f = crate::lan::DEFAULT_MAC.value().to_vec();
        f.extend_from_slice(&PEER);
        f.extend_from_slice(&(llc.len() as u16).to_be_bytes());
        f.extend_from_slice(llc);
        f
    }

    /// The LLC PDU of the last frame the port sent.
    fn last_sent(wire: &solstice_devices::FakePort) -> Vec<u8> {
        let f = wire.sent.borrow().last().cloned().expect("a frame was sent");
        assert_eq!(&f[0..6], &PEER);
        let n = u16::from_be_bytes([f[12], f[13]]) as usize;
        f[14..14 + n].to_vec()
    }

    fn cmd12(code: u16, handle: u32) -> Vec<u8> {
        let mut blk = vec![0u8; 0x0c];
        blk[0..2].copy_from_slice(&0x0cu16.to_be_bytes());
        blk[2..4].copy_from_slice(&code.to_be_bytes());
        blk[8..12].copy_from_slice(&handle.to_be_bytes());
        blk
    }

    /// Let the port look at its wire and run its timers; what the bus did meanwhile.
    fn later(b: &mut Bench) -> solstice_bus::sink::Outbox {
        b.sink.drain();
        b.step += 200_000 + 2 * crate::lan::WIRE_POLL.value();
        let at = b.step;
        b.settle(at);
        std::mem::replace(&mut b.sink, solstice_bus::sink::Outbox::new())
    }

    fn posted(sink: &solstice_bus::sink::Outbox, kind: &str) -> Vec<(u32, Vec<u8>)> {
        sink.events
            .iter()
            .filter_map(|e| match e {
                Event::Posted { kind: k, status, record, .. } if *k == kind => Some((*status, record.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_station_opens_on_an_llc2_sap_and_its_handle_and_correlator_come_back() {
        let (mut b, _wire, llc, port) = port();
        assert_eq!(open(&mut b, llc), 0xd3e2_0000);
        let p = port.borrow();
        let s = &p.stations.list[0];
        assert_eq!((s.params.t1, s.params.tw, s.params.max_i, s.correlator), (10, 2, 0x5d8, 0x7777));
    }

    #[test]
    fn a_station_whose_timers_and_retries_ask_for_the_ports_default_opens_with_the_declared_ones() {
        let (mut b, wire, llc, port) = port();
        let mut p = params();
        for o in [llc2::param_off::T1, llc2::param_off::N2, llc2::param_off::T_CONNECT, llc2::param_off::N_CONNECT] {
            p[o] = 0xff;
        }
        let ls = open_with(&mut b, llc, &p);
        {
            let lan = port.borrow();
            let s = &lan.stations.list[0];
            let (t, n) = (llc2::DEFAULT_TIMER.value(), llc2::DEFAULT_RETRIES.value());
            assert_eq!((s.params.t1, s.params.n2, s.params.t_connect, s.params.n_connect), (t, n, t, n));
        }
        // The station works with them: a connect goes out and the remote's UA completes it.
        let a = b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
        assert!(a.status.is_none() && a.halt.is_none(), "held: {:?} {:?}", a.status, a.halt);
        assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x7f]);
        wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
        let ends = posted(&later(&mut b), "command");
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].0, 0);
        // A change to 0xff takes them too.
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&MODIFY_STATION.to_be_bytes());
        blk[4..6].copy_from_slice(&0x40u16.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        blk[12..14].copy_from_slice(&llc2::modify_bit::T1.to_be_bytes());
        let mut q = params();
        q[llc2::param_off::T1] = 0xff;
        assert_eq!(b.ring(llc, &blk, &q, &[]).completed(), 0);
        assert_eq!(port.borrow().stations.list[0].params.t1, llc2::DEFAULT_TIMER.value());
    }

    #[test]
    fn xid_connect_data_and_disconnect_with_a_scripted_peer() {
        let (mut b, wire, llc, port) = port();
        let ls = open(&mut b, llc);

        // XID: held until the peer's response arrives, then answered with it.
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&XID_TEST.to_be_bytes());
        blk[4..6].copy_from_slice(&3u16.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        blk[12..16].copy_from_slice(&0x0000_0abcu32.to_be_bytes());
        let a = b.ring(llc, &blk, &[0x32, 0x40, 0x01], &[(IN[0].0, 0x100)]);
        assert!(a.status.is_none() && a.halt.is_none(), "held: {:?} {:?}", a.status, a.halt);
        assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0xbf, 0x32, 0x40, 0x01]);
        assert_eq!(b.bus.units[0].parked(), 1);
        wire.deliver(from_peer(&[0x04, 0x05, 0xbf, 0x32, 0x99]));
        let sink = later(&mut b);
        let ends = posted(&sink, "command");
        assert_eq!(ends.len(), 1, "{:?}", sink.events);
        assert_eq!(ends[0].0, 0);
        let blob = blob_of(&ends[0].1);
        assert_eq!(&blob[6..14], &[0xcc, 0x20, 0, 0, 0x0a, 0xbc, 0, 2]);
        assert!(sink.events.iter().any(|e| matches!(e, Event::Filled { code: XID_TEST, head, .. } if head[..2] == [0x32, 0x99])));

        // Connect: SABME out; UA completes it.
        let a = b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
        assert!(a.status.is_none() && a.halt.is_none());
        assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x7f]);
        wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
        let sink = later(&mut b);
        let ends = posted(&sink, "command");
        assert_eq!(ends.len(), 1);
        assert_eq!(&blob_of(&ends[0].1)[6..12], &[0xcd, 0x00, 0, 0, 0x77, 0x77]);

        // Send two I-fields: held until the peer's N(R) covers both.
        let mut blk = Vec::new();
        for n in [4u16, 2] {
            let mut e = vec![0u8; SEND_ENTRY_LEN];
            e[0..2].copy_from_slice(&(SEND_ENTRY_LEN as u16).to_be_bytes());
            e[2..4].copy_from_slice(&SEND.to_be_bytes());
            e[4..6].copy_from_slice(&n.to_be_bytes());
            e[8..12].copy_from_slice(&ls.to_be_bytes());
            blk.extend_from_slice(&e);
        }
        let a = b.ring(llc, &blk, b"PIU1PC", &[]);
        assert!(a.status.is_none() && a.halt.is_none());
        let sent: Vec<Vec<u8>> = wire.sent.borrow().iter().rev().take(2).rev().cloned().collect();
        assert_eq!(&sent[0][14..18 + 4], &[0x04, 0x04, 0x00, 0x00, b'P', b'I', b'U', b'1']);
        assert_eq!(&sent[1][14..18 + 2], &[0x04, 0x04, 0x02, 0x00, b'P', b'C']);
        wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x02])); // RR N(R)=1: one of two
        let sink = later(&mut b);
        assert!(posted(&sink, "command").is_empty());
        wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x04])); // RR N(R)=2: both
        let sink = later(&mut b);
        let ends = posted(&sink, "command");
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].0, 0);
        // The blob: the code, the station's correlator, the entries acknowledged.
        assert_eq!(&blob_of(&ends[0].1)[..0x10], &[0, 0, 0, 0, 0, 0, 0xcd, 0x10, 0, 0, 0x77, 0x77, 0, 2, 0, 0]);

        // An I-frame from the peer goes up as 0x4d10 under the station's correlator, and is
        // acknowledged (N3 = 1).
        wire.deliver(from_peer(&[0x04, 0x04, 0x00, 0x04, 0x2d, 0x00, 0x01]));
        let sink = later(&mut b);
        let up = posted(&sink, "inbound");
        assert_eq!(up.len(), 1);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x01, 0x02]);
        let seq = port.borrow().stations.list[0].sequence();
        assert_eq!(seq, (2, 1, 2));

        // The peer disconnects: UA, and 0x4d01 reason 2.
        wire.deliver(from_peer(&[0x04, 0x04, 0x53]));
        let sink = later(&mut b);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x73]);
        assert_eq!(posted(&sink, "inbound").len(), 1);
        assert_eq!(port.borrow().stations.list[0].state, llc2::State::Disconnected);
    }

    #[test]
    fn an_xid_nobody_answers_ends_with_the_no_answer_status() {
        let (mut b, _wire, llc, _port) = port();
        let ls = open(&mut b, llc);
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&XID_TEST.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        // Too little room for the response: halts, nothing sent.
        let why = b.ring(llc, &blk, &[], &[(IN[0].0, 0x80)]).halted().to_string();
        assert!(why.contains("XID command: the host offers 0x80 bytes of DATA-IN for the 0x100-byte answer"), "{why}");
        assert!(b.ring(llc, &blk, &[], &[(IN[0].0, 0x100)]).status.is_none());
        let mut last = None;
        for _ in 0..20 {
            b.step += 71 * llc2::TIMER_TICK.value();
            let sink = later(&mut b);
            if let Some(e) = posted(&sink, "command").first() {
                last = Some(e.0);
                break;
            }
        }
        assert_eq!(last, Some(STATUS_XID_NO_ANSWER.value()));
    }

    #[test]
    fn a_segmenting_station_puts_fid2_segments_back_together() {
        let mut st = Stations::default();
        // An only segment (MPF 11): up at once, TH and RH in the block, the RU as data.
        let only = [0x2c, 0x00, 0x01, 0x02, 0x00, 0x07, 0x6b, 0x80, 0x00, 0xaa, 0xbb];
        assert_eq!(
            st.reassemble(1, only.to_vec()),
            vec![Up::Piu { th: [0x2c, 0, 1, 2, 0, 7], rh: [0x6b, 0x80, 0], ru: vec![0xaa, 0xbb] }]
        );
        // First (10), middle (00), last (01) with the same DAF'/OAF'/SNF: one PIU.
        assert!(st.reassemble(1, vec![0x28, 0, 1, 2, 0, 8, 0x03, 0x80, 0x00, 1, 2]).is_empty());
        assert!(st.reassemble(1, vec![0x20, 0, 1, 2, 0, 8, 3]).is_empty());
        assert_eq!(
            st.reassemble(1, vec![0x24, 0, 1, 2, 0, 8, 4, 5]),
            vec![Up::Piu { th: [0x2c, 0, 1, 2, 0, 8], rh: [0x03, 0x80, 0], ru: vec![1, 2, 3, 4, 5] }]
        );
        // An HPR network-layer packet goes up as it is.
        assert_eq!(st.reassemble(1, vec![0xc6, 1, 2]), vec![Up::Field(vec![0xc6, 1, 2])]);
        // A frame too short for a TH flushes what was being assembled, then goes up itself.
        assert!(st.reassemble(1, vec![0x28, 0, 3, 4, 0, 9, 0x6b, 0x80, 0, 7]).is_empty());
        assert_eq!(
            st.reassemble(1, vec![0x20, 0]),
            vec![Up::Piu { th: [0x28, 0, 3, 4, 0, 9], rh: [0x6b, 0x80, 0], ru: vec![7] }, Up::Field(vec![0x20, 0])]
        );
    }

    #[test]
    fn a_piu_too_long_for_its_page_goes_up_as_one_0x4d12_with_its_ru_out_of_line() {
        let (th, rh) = ([0x2c, 0x00, 0x01, 0x02, 0x00, 0x07], [0x03, 0x80, 0x00]);
        for (len, spilled) in [(4036, false), (4037, true), (4095, true), (4097, true), (16_384, true), (65_536, true)] {
            let ru: Vec<u8> = (0..len).map(|i| (i * 7 + (i >> 12)) as u8).collect();
            let mut st = Stations::default();
            let mut up = Vec::new();
            for seg in segment_piu(th, rh, &ru, 1_991) {
                up.extend(st.reassemble(1, seg));
            }
            assert_eq!(up.len(), 1, "{len}: one PIU");
            let Up::Piu { th: t, rh: h, ru: got } = up.remove(0) else { panic!("{len}: not a PIU") };
            assert_eq!((t, h, got.len()), (th, rh, len));
            let mut b = vec![0u8; PIU_RECEIVED_LEN.value() as usize];
            b[0..4].copy_from_slice(&[0x00, 0x1c, 0x4d, 0x12]);
            b[4..8].copy_from_slice(&(len as u32).to_be_bytes());
            let r = piu_record(&b, got, 5, String::new());
            assert_eq!(&r.buffer[crate::lan::AUTOSEND_BLOCK_AT..crate::lan::AUTOSEND_BLOCK_AT + 8], &b[..8], "{len}: the block, +4 the RU's length");
            let mlen = u16::from_be_bytes([r.msgdata[msgdata::MLEN], r.msgdata[msgdata::MLEN + 1]]) as usize;
            assert_eq!(mlen, r.buffer.len());
            if spilled {
                assert_eq!((r.buffer.len(), r.spill.as_slice()), (0x38, ru.as_slice()), "{len}: header and request in line, the RU out");
            } else {
                assert!(r.spill.is_empty());
                // Composed in line, filling its page: the bus moves the RU out of line.
                assert_eq!(r.buffer.len(), 0x1000, "{len}: in line, filling its page");
                assert_eq!(&r.buffer[0x38..0x3c], &[0x70, 0x00, 0x0f, 0xc4]);
                assert_eq!(&r.buffer[0x3c..0x3c + len], ru.as_slice());
            }
        }
    }

    #[test]
    fn a_remote_that_calls_in_gets_a_station_the_system_then_names() {
        let (mut b, wire, llc, port) = port();
        wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
        let sink = later(&mut b);
        let up = posted(&sink, "inbound");
        assert_eq!(up.len(), 1, "{:?}", sink.events);
        let (handle, provisional) = {
            let p = port.borrow();
            (p.stations.list[0].handle, p.stations.list[0].provisional)
        };
        assert_eq!((handle, provisional), (0xd3e2_0000, true));
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&OPEN_STATION.to_be_bytes());
        blk[4..6].copy_from_slice(&0x40u16.to_be_bytes());
        blk[6..8].copy_from_slice(&2u16.to_be_bytes());
        blk[8..12].copy_from_slice(&handle.to_be_bytes());
        blk[12..16].copy_from_slice(&0x0000_0009u32.to_be_bytes());
        let mut p = params();
        p[llc2::param_off::REMOTE_MAC..llc2::param_off::REMOTE_MAC + 6].fill(0);
        let a = b.ring(llc, &blk, &p, &[]);
        assert_eq!(a.completed(), 0);
        assert_eq!(&blob_of(a.record.as_ref().unwrap())[6..16], &[0xcc, 0x0a, 0xd3, 0xe2, 0, 0, 0, 0, 0, 9]);
        let p = port.borrow();
        let s = &p.stations.list[0];
        assert!(!s.provisional);
        assert_eq!((s.params.remote_mac, s.params.t1, s.correlator), (PEER, 10, 9));
    }

    /// The extended status the system sends: B's null XID answer and its
    /// XID3 answer to a remote that called in.
    const ANSWER_NULL: [u8; 16] = [0xd3, 0xe2, 0, 0, 0, 0, 0x8c, 0x20, 0, 0, 0, 0, 0, 0, 0, 0];
    const ANSWER_XID3: [u8; 16] = [0xd3, 0xe2, 0, 0, 0, 0x44, 0x8c, 0x20, 0, 0, 0, 0, 0, 0, 0, 0];

    #[test]
    fn the_systems_answers_decode() {
        assert_eq!(XidAnswer::decode(&ANSWER_NULL), Some(XidAnswer { handle: 0xd3e2_0000, len: 0, action: 0 }));
        assert_eq!(XidAnswer::decode(&ANSWER_XID3), Some(XidAnswer { handle: 0xd3e2_0000, len: 0x44, action: 0 }));
        let mut other = ANSWER_NULL;
        other[6..8].copy_from_slice(&0x8c0au16.to_be_bytes());
        assert_eq!(XidAnswer::decode(&other), None);
        assert_eq!(XidAnswer::decode(&[0; 8]), None);
    }

    #[test]
    fn the_systems_answer_to_an_xid_command_is_the_xid_response() {
        let (mut b, wire, _llc, port) = port();
        // A remote calls in with a null XID command (P=1), and retries it before the answer:
        // one 0x4c20 goes up (kind 2) asking for an answer; the retry is dropped.  The
        // system answers with a null XID: an XID response, F = P, no information field.
        b.answers.push_back((ANSWER_NULL, Vec::new()));
        wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
        wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
        let sink = later(&mut b);
        let up = posted(&sink, "inbound");
        assert_eq!(up.len(), 1, "{:?}", sink.events);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0xbf]);
        assert!(b.answers.is_empty());
        // The remote's XID3 command: asked again, answered with the system's XID3 from the
        // reply area.
        let xid3: Vec<u8> = (0..0x44u8).collect();
        b.answers.push_back((ANSWER_XID3, xid3.clone()));
        wire.deliver(from_peer(&[0x04, 0x04, 0xbf, 0x32, 0x44]));
        assert_eq!(posted(&later(&mut b), "inbound").len(), 1);
        let mut want = vec![0x04, 0x05, 0xbf];
        want.extend_from_slice(&xid3);
        assert_eq!(last_sent(&wire), want);
        let p = port.borrow();
        assert_eq!((p.stations.xid_asked, p.stations.xid_answered), (2, 2));
        assert!(p.stations.list[0].provisional, "the station is the system's to name");
    }

    #[test]
    fn an_answer_that_declines_sends_nothing_and_closes_a_station_the_port_made() {
        let (mut b, wire, _llc, port) = port();
        let mut decline = ANSWER_NULL;
        decline[8..12].copy_from_slice(&3u32.to_be_bytes());
        b.answers.push_back((decline, Vec::new()));
        let frames_before = wire.sent.borrow().len();
        wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
        later(&mut b);
        assert_eq!(wire.sent.borrow().len(), frames_before);
        assert!(port.borrow().stations.list.is_empty());
        // Action 4: the port's own XID (IEEE 802.2, class 3, the station's window).
        let mut own = ANSWER_NULL;
        own[8..12].copy_from_slice(&4u32.to_be_bytes());
        b.answers.push_back((own, Vec::new()));
        wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
        later(&mut b);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0xbf, 0x81, 0x03, 0x02]);
        assert_eq!(port.borrow().stations.list.len(), 1);
        // An answer for a station with nothing asked is dropped, marked.
        port.borrow_mut().xid_answer(&ANSWER_NULL, &[], 7);
        let notes = port.borrow().notes.lines().filter(|l| l.starts_with(FAILED)).map(String::from).collect::<Vec<_>>();
        assert!(notes.iter().any(|n| n.contains("has none out")), "{notes:?}");
    }

    #[test]
    fn a_0x4c20_taken_with_no_answer_ends_the_request() {
        let (mut b, wire, _llc, port) = port();
        wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
        let sink = later(&mut b);
        assert!(sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.starts_with(FAILED) && t.contains("with no answer"))));
        // The remote's retry is asked again.
        wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
        assert_eq!(posted(&later(&mut b), "inbound").len(), 1);
        assert_eq!(port.borrow().stations.xid_asked, 2);
    }

    #[test]
    fn a_sabme_for_a_station_not_connecting_asks_the_system() {
        let (mut b, wire, llc, port) = port();
        let _ls = open(&mut b, llc);
        // SABME and its retry before the answer: one 0x4d00 (kind 1, the station's
        // correlator), asking for an answer with no reply area.
        wire.deliver(from_peer(&[0x04, 0x04, 0x7f]));
        wire.deliver(from_peer(&[0x04, 0x04, 0x7f]));
        let sink = later(&mut b);
        let up = posted(&sink, "inbound");
        assert_eq!(up.len(), 1, "{:?}", sink.events);
        assert!(sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("asked the system (0x4d00)"))));
        // Taken with no answer: noted, and the next SABME asks again.
        assert!(sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.starts_with(FAILED) && t.contains("took 0x4d00 with no answer"))));
        // The system takes it (d3e20000 0000 8d00 00000000): UA, F = P, and up.
        b.answers.push_back(([0xd3, 0xe2, 0, 0, 0, 0, 0x8d, 0x00, 0, 0, 0, 0, 0, 0, 0, 0], Vec::new()));
        wire.deliver(from_peer(&[0x04, 0x04, 0x7f]));
        assert_eq!(posted(&later(&mut b), "inbound").len(), 1);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x73]);
        assert_eq!(port.borrow().stations.list[0].state, llc2::State::Connected);
    }

    #[test]
    fn a_piu_is_cut_into_fid2_segments() {
        let th = [0x2d, 0x00, 0x01, 0x00, 0x00, 0x00];
        let rh = [0x83, 0x01, 0x00];
        // An only segment.
        assert_eq!(segment_piu(th, rh, &[0x60, 0, 0], 0x5cf), vec![vec![0x2d, 0, 1, 0, 0, 0, 0x83, 1, 0, 0x60, 0, 0]]);
        // Five RU bytes, two per segment: first (RH), middle, last.
        let s = segment_piu(th, rh, &[1, 2, 3, 4, 5], 2);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0], vec![0x29, 0, 1, 0, 0, 0, 0x83, 1, 0, 1, 2]);
        assert_eq!(s[1], vec![0x21, 0, 1, 0, 0, 0, 3, 4]);
        assert_eq!(s[2], vec![0x25, 0, 1, 0, 0, 0, 5]);
    }

    #[test]
    fn a_segmented_send_goes_as_i_frames_and_completes_when_acknowledged() {
        let (mut b, wire, llc, _port) = port();
        let mut p = params();
        p[llc2::param_off::SEGMENTING] = 1;
        let ls = open_with(&mut b, llc, &p);
        b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
        wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
        later(&mut b);
        // The system's 0x0d12: 00180d12 00000003 d3e20000 2d0001000000 830100 000000, RU 600000.
        let mut blk = vec![0u8; 0x18];
        blk[0..4].copy_from_slice(&[0x00, 0x18, 0x0d, 0x12]);
        blk[4..8].copy_from_slice(&3u32.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        blk[0x0c..0x15].copy_from_slice(&[0x2d, 0, 1, 0, 0, 0, 0x83, 1, 0]);
        let a = b.ring(llc, &blk, &[0x60, 0, 0], &[]);
        assert!(a.status.is_none() && a.halt.is_none(), "{:?}", a.halt);
        assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x00, 0x00, 0x2d, 0, 1, 0, 0, 0, 0x83, 1, 0, 0x60, 0, 0]);
        wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x02]));
        let ends = posted(&later(&mut b), "command");
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].0, 0);
        // The blob: the code, 0, the first entry not wholly acknowledged (past the last),
        // its segments acknowledged.
        assert_eq!(&blob_of(&ends[0].1)[..0x10], &[0, 0, 0, 0, 0, 0, 0xcd, 0x12, 0, 0, 0, 0, 0, 1, 0, 0]);
    }

    #[test]
    fn test_and_ieee_xid_commands_are_answered_by_the_port() {
        let (mut b, wire, _llc, _port) = port();
        wire.deliver(from_peer(&[0x04, 0x04, 0xf3, 0x68, 0x69]));
        later(&mut b);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0xf3, 0x68, 0x69]);
        wire.deliver(from_peer(&[0x04, 0x04, 0xbf, 0x81, 0x01, 0x0e]));
        later(&mut b);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0xbf, 0x81, 0x03, 0x0e]);
    }

    #[test]
    fn the_null_and_the_global_sap_answer_test_and_xid() {
        let (mut b, wire, _llc, _port) = port();
        // TEST to the null SAP: echoed from it.
        wire.deliver(from_peer(&[0x00, 0x04, 0xf3, 0x61]));
        let sink = later(&mut b);
        assert!(posted(&sink, "inbound").is_empty());
        assert_eq!(last_sent(&wire), vec![0x04, 0x01, 0xf3, 0x61]);
        // Its trace names the SAP it goes to, the sender's: 04.
        assert!(
            sink.events.iter().any(|e| matches!(e, Event::Trace(t) if t.contains("TEST response from SAP 00 to SAP 04 (its command was to SAP 00)"))),
            "the TEST response's trace line"
        );
        // A null XID to the null SAP: the port's own XID, class I.
        wire.deliver(from_peer(&[0x00, 0x04, 0xbf]));
        later(&mut b);
        assert_eq!(last_sent(&wire), vec![0x04, 0x01, 0xbf, 0x81, 0x01, 0x00]);
        // An IEEE XID to the global SAP: every open SAP answers (here SAP 04, LLC type 2).
        let n = wire.sent.borrow().len();
        wire.deliver(from_peer(&[0xff, 0x04, 0xbf, 0x81, 0x01, 0x0e]));
        later(&mut b);
        assert_eq!(wire.sent.borrow().len(), n + 1);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0xbf, 0x81, 0x03, 0x0e]);
        // Responses and other frames to them are dropped.
        wire.deliver(from_peer(&[0x00, 0x05, 0xf3]));
        later(&mut b);
        assert_eq!(wire.sent.borrow().len(), n + 1);
    }

    #[test]
    fn a_held_command_whose_connection_closes_is_dropped_with_its_station() {
        let (mut b, wire, llc, port) = port();
        let ls = open(&mut b, llc);
        let a = b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
        assert!(a.status.is_none());
        assert_eq!(b.bus.units[0].parked(), 1);
        b.close(llc);
        assert_eq!(b.bus.units[0].parked(), 0);
        assert!(port.borrow().stations.list.is_empty());
        // The UA that would have answered it finds no station: nothing is posted.
        wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
        let sink = later(&mut b);
        assert!(posted(&sink, "command").is_empty());
    }

    /// With no station open to a remote, the SAP is in the disconnected mode: a response from
    /// it (a UA after the station closed) is ignored, and its I or supervisory commands and DISC
    /// are answered with DM, F = P.
    #[test]
    fn a_frame_no_station_is_open_to_is_the_disconnected_modes() {
        let (mut b, wire, llc, port) = port();
        let ls = open(&mut b, llc);
        b.ring(llc, &close_block(2, ls), &[], &[]).completed();
        assert!(port.borrow().stations.list.is_empty());
        let n = wire.sent.borrow().len();
        let mut log = Vec::new();
        wire.deliver(from_peer(&[0x04, 0x05, 0x73])); // UA, F=1
        let mut sink = later(&mut b);
        assert!(posted(&sink, "command").is_empty());
        assert_eq!(wire.sent.borrow().len(), n, "a response is ignored");
        grab(&mut log, &mut sink, &port);
        assert!(failed(&log).is_empty(), "and is no fault: {log:?}");
        wire.deliver(from_peer(&[0x04, 0x04, 0x53])); // DISC, P=1
        later(&mut b);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x1f], "DM, F=1");
        wire.deliver(from_peer(&[0x04, 0x04, 0x01, 0x00])); // RR, P=0
        later(&mut b);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x0f], "DM, F=0");
        wire.deliver(from_peer(&[0x04, 0x04, 0x00, 0x01, 0xaa])); // I, P=1
        later(&mut b);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x1f]);
        assert_eq!(wire.sent.borrow().len(), n + 3);
        assert!(posted(&later(&mut b), "command").is_empty());
    }

    fn modify(ls: u32, mask: u16) -> Vec<u8> {
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&MODIFY_STATION.to_be_bytes());
        blk[4..6].copy_from_slice(&0x40u16.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        blk[12..14].copy_from_slice(&mask.to_be_bytes());
        blk
    }

    #[test]
    fn a_station_modified_takes_the_fields_its_mask_names() {
        let (mut b, _wire, llc, port) = port();
        let ls = open(&mut b, llc);
        // The partner's XID3 names a smaller largest BTU: the largest I-field shrinks, and
        // with the window bits a new TW; T1 is not named and stays.
        let mut p = params();
        p[llc2::param_off::MAX_I..llc2::param_off::MAX_I + 4].copy_from_slice(&0x400u32.to_be_bytes());
        p[llc2::param_off::TW] = 7;
        p[llc2::param_off::NW] = 7;
        p[llc2::param_off::T1] = 99;
        let a = b.ring(llc, &modify(ls, llc2::modify_bit::MAX_I | llc2::modify_bit::TW | llc2::modify_bit::NW), &p, &[]);
        assert_eq!(a.completed(), 0);
        assert_eq!(&blob_of(a.record.as_ref().unwrap())[6..12], &[0xcc, 0x0c, 0, 0, 0x77, 0x77]);
        {
            let p = port.borrow();
            let s = &p.stations.list[0].params;
            assert_eq!((s.max_i, s.tw, s.nw, s.t1), (0x400, 7, 7, 10));
        }
        // Growing the largest I-field is refused: its status, the blob {cc0c, 0},
        // and nothing changes.
        p[llc2::param_off::MAX_I..llc2::param_off::MAX_I + 4].copy_from_slice(&0x5d8u32.to_be_bytes());
        let (status, blob) = refused(b.ring(llc, &modify(ls, llc2::modify_bit::MAX_I | llc2::modify_bit::T1), &p, &[]));
        assert_eq!((status, &blob[6..12]), (0x3300_2ada, &[0xcc, 0x0c, 0, 0, 0, 0][..]));
        let p = port.borrow();
        assert_eq!((p.stations.list[0].params.max_i, p.stations.list[0].params.t1), (0x400, 10));
    }

    #[test]
    fn an_open_station_has_statistics_records_of_the_declared_shape() {
        let (mut b, _wire, llc, _port) = port();
        let ls = open(&mut b, llc);
        let mut blk = vec![0u8; 0x0f];
        blk[0..2].copy_from_slice(&0x0fu16.to_be_bytes());
        blk[2..4].copy_from_slice(&super::super::STATISTICS.to_be_bytes());
        blk[6..8].copy_from_slice(&6u16.to_be_bytes());
        let a = b.ring(llc, &blk, &[], &[(IN[0].0, 0x100)]);
        assert_eq!(a.completed(), 0);
        assert_eq!(&blob_of(a.record.as_ref().unwrap())[6..10], &[0xc4, 0x42, 0x00, 0x52]);
        let head = b.sink.events.iter().rev().find_map(|e| match e {
            Event::Filled { code: super::super::STATISTICS, head, .. } => Some(head.clone()),
            _ => None,
        });
        let mut want = ls.to_be_bytes().to_vec();
        want.extend_from_slice(&[0, 0, 0x00, 0x4c]);
        assert_eq!(&head.expect("DATA-IN written")[..8], &want[..]);
        // One station by its handle; a handle that names none is refused: no bytes,
        // the token.
        blk[6..8].copy_from_slice(&2u16.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        blk[0x0c..0x0e].copy_from_slice(&0x1234u16.to_be_bytes());
        assert_eq!(b.ring(llc, &blk, &[], &[(IN[0].0, 0x100)]).completed(), 0);
        blk[8..12].copy_from_slice(&(ls + 1).to_be_bytes());
        let (status, blob) = refused(b.ring(llc, &blk, &[], &[(IN[0].0, 0x100)]));
        assert_eq!((status, &blob[6..14]), (0x3300_2a4d, &[0xc4, 0x42, 0, 0, 0x12, 0x34, 0, 0][..]));
    }

    fn busy_block(ls: u32, on: u8) -> Vec<u8> {
        let mut blk = vec![0u8; LOCAL_BUSY_BLOCK_LEN];
        blk[0..2].copy_from_slice(&(LOCAL_BUSY_BLOCK_LEN as u16).to_be_bytes());
        blk[2..4].copy_from_slice(&LOCAL_BUSY.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        blk[12] = on;
        blk
    }

    /// A station opened and connected to the peer.
    fn connected(b: &mut Bench, wire: &solstice_devices::FakePort, llc: u32) -> u32 {
        let ls = open(b, llc);
        b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
        wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
        assert_eq!(posted(&later(b), "command").len(), 1);
        ls
    }

    #[test]
    fn local_busy_sends_rnr_and_rr_and_completes_with_the_correlator() {
        let (mut b, wire, llc, port) = port();
        let ls = connected(&mut b, &wire, llc);
        let a = b.ring(llc, &busy_block(ls, 1), &[], &[]);
        assert_eq!(a.completed(), 0);
        assert_eq!(&blob_of(a.record.as_ref().unwrap())[6..12], &[0xcd, 0x50, 0, 0, 0x77, 0x77]);
        // RNR, a response, F=0, N(R) 0.
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x05, 0x00]);
        // An I-frame meanwhile is not taken: nothing goes up.
        wire.deliver(from_peer(&[0x04, 0x04, 0x00, 0x00, 0x2d, 0, 1]));
        assert!(posted(&later(&mut b), "inbound").is_empty());
        assert!(port.borrow().stations.list[0].local_busy());
        // Cleared: RR as a command with P=1.
        assert_eq!(b.ring(llc, &busy_block(ls, 0), &[], &[]).completed(), 0);
        assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x01, 0x01]);
        // A value other than 0/1, a handle of no station: refused, the blob
        // naming no station.  A block of another length the system never builds: a halt.
        let (status, blob) = refused(b.ring(llc, &busy_block(ls, 2), &[], &[]));
        assert_eq!((status, &blob[6..12]), (0x3300_2aae, &[0xcd, 0x50, 0, 0, 0, 0][..]));
        let (status, blob) = refused(b.ring(llc, &busy_block(ls + 1, 1), &[], &[]));
        assert_eq!((status, &blob[6..12]), (0x3300_2a4d, &[0xcd, 0x50, 0, 0, 0, 0][..]));
        assert!(!port.borrow().stations.list[0].local_busy(), "nothing changed");
        let mut long = busy_block(ls, 1);
        long.push(0);
        long[0..2].copy_from_slice(&0x0eu16.to_be_bytes());
        assert!(b.ring(llc, &long, &[], &[]).halted().contains("0x33002aa4"));
    }

    #[test]
    fn the_remotes_busy_state_goes_up_as_0x4d50() {
        let (mut b, wire, llc, port) = port();
        let ls = connected(&mut b, &wire, llc);
        let _ = ls;
        let step = b.step;
        let rnr = from_peer(&[0x04, 0x05, 0x05, 0x00]);
        let recs = port.borrow_mut().station_frame(&rnr, step).expect("a station's frame");
        assert_eq!(recs.len(), 1);
        let at = crate::lan::AUTOSEND_BLOCK_AT;
        assert_eq!(&recs[0].buffer[at..at + 0x10], &[0, 0x10, 0x4d, 0x50, 0, 0, 0, 0, 0, 0, 0x77, 0x77, 1, 0, 0, 0]);
        // Another RNR: no change, nothing up.
        assert!(port.borrow_mut().station_frame(&rnr, step).unwrap().is_empty());
        let rr = from_peer(&[0x04, 0x05, 0x01, 0x00]);
        let recs = port.borrow_mut().station_frame(&rr, step).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].buffer[at + 0x0c], 0);
    }

    /// SAP C8 opened as the system opens it (entry `c8 01 0220`, correlator 4): HPR's,
    /// class 2, its unit data owned from the open.
    fn open_hpr_sap(b: &mut Bench, llc: u32) {
        let mut blk = vec![0u8; 0x28];
        blk[0..2].copy_from_slice(&0x28u16.to_be_bytes());
        blk[2..4].copy_from_slice(&OPEN_SAPS.to_be_bytes());
        blk[4..6].copy_from_slice(&0x14u16.to_be_bytes());
        blk[6..8].copy_from_slice(&1u16.to_be_bytes());
        let mut e = vec![0u8; 0x14];
        e[..8].copy_from_slice(&[0xc8, 0x01, 0x02, 0x20, 0, 0, 0, 4]);
        b.ring(llc, &blk, &e, &[(IN[0].0, 0x12c)]).completed();
    }

    fn ui_entry(ls: u32, n: u16) -> Vec<u8> {
        let mut e = vec![0u8; UI_SEND_ENTRY_LEN];
        e[0..2].copy_from_slice(&(UI_SEND_ENTRY_LEN as u16).to_be_bytes());
        e[2..4].copy_from_slice(&UI_SEND.to_be_bytes());
        e[4..6].copy_from_slice(&n.to_be_bytes());
        e[8..12].copy_from_slice(&0xe2c1_d7c8u32.to_be_bytes());
        e[12..16].copy_from_slice(&ls.to_be_bytes());
        e[16] = 0xc8;
        e
    }

    #[test]
    fn ui_by_sap_and_station_goes_to_the_stations_remote_and_waits_out_its_busy_state() {
        let (mut b, wire, llc, port) = port();
        open_hpr_sap(&mut b, llc);
        let ls = connected(&mut b, &wire, llc);
        // Two entries: two UI frames from SAP C8 to DSAP C8 at the station's remote address.
        let mut blk = ui_entry(ls, 3);
        blk.extend_from_slice(&ui_entry(ls, 2));
        let a = b.ring(llc, &blk, b"NLPxy", &[]);
        assert_eq!(a.completed(), 0);
        assert_eq!(&blob_of(a.record.as_ref().unwrap())[6..14], &[0xc7, 0x40, 0, 0, 0, 4, 0, 2]);
        let sent: Vec<Vec<u8>> = wire.sent.borrow().iter().rev().take(2).rev().cloned().collect();
        assert_eq!(&sent[0][..6], &PEER);
        assert_eq!(&sent[0][12..20], &[0, 6, 0xc8, 0xc8, 0x03, b'N', b'L', b'P']);
        assert_eq!(&sent[1][12..19], &[0, 5, 0xc8, 0xc8, 0x03, b'x', b'y']);
        let hpr = port.borrow().saps.iter().find(|s| s.sap == 0xc8).unwrap().stats;
        assert_eq!((hpr.frames_sent, hpr.bytes_sent), (2, 5));
        // The remote is busy: held until it is not.
        wire.deliver(from_peer(&[0x04, 0x05, 0x05, 0x00]));
        assert_eq!(posted(&later(&mut b), "inbound").len(), 1, "0x4d50");
        let n = wire.sent.borrow().len();
        let a = b.ring(llc, &ui_entry(ls, 1), b"z", &[]);
        assert!(a.status.is_none() && a.halt.is_none(), "held: {:?}", a.halt);
        assert_eq!(wire.sent.borrow().len(), n);
        wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x00]));
        let sink = later(&mut b);
        let ends = posted(&sink, "command");
        assert_eq!(ends.len(), 1);
        assert_eq!(&blob_of(&ends[0].1)[6..14], &[0xc7, 0x40, 0, 0, 0, 4, 0, 1]);
        assert_eq!(&last_sent(&wire), &[0xc8, 0xc8, 0x03, b'z']);
        // A UI send held when the station goes down ends with the refusal.
        wire.deliver(from_peer(&[0x04, 0x05, 0x05, 0x00]));
        later(&mut b);
        assert!(b.ring(llc, &ui_entry(ls, 1), b"q", &[]).status.is_none());
        wire.deliver(from_peer(&[0x04, 0x04, 0x53]));
        let ends = posted(&later(&mut b), "command");
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].0, STATUS_NOT_CONNECTED_UI.value());
        // On a station not connected it is refused: no entry sent.
        let n = wire.sent.borrow().len();
        let (status, blob) = refused(b.ring(llc, &ui_entry(ls, 1), b"q", &[]));
        assert_eq!((status, &blob[6..14]), (0x3300_2a5e, &[0xc7, 0x40, 0, 0, 0, 0, 0, 0][..]));
        // A SAP handle that names no open SAP, a station handle no open station's.
        let mut e = ui_entry(ls, 1);
        e[11] = 0x12;
        assert_eq!(refused(b.ring(llc, &e, b"q", &[])).0, 0x3300_2aa9);
        assert_eq!(refused(b.ring(llc, &ui_entry(ls + 1, 1), b"q", &[])).0, 0x3300_2a4d);
        assert_eq!(wire.sent.borrow().len(), n, "nothing sent");
    }

    #[test]
    fn unit_data_goes_up_only_for_a_sap_a_connection_owns() {
        let (mut b, _wire, llc, port) = port();
        open_hpr_sap(&mut b, llc);
        let ui = |dsap: u8| {
            let mut f = crate::lan::DEFAULT_MAC.value().to_vec();
            f.extend_from_slice(&PEER);
            f.extend_from_slice(&[0, 7, dsap, 0xc8, 0x03, 0xc6, 0x40, 0, 1]);
            f
        };
        // HPR's SAP owns its unit data from the open (0x0220): an NLP goes up as 0x4d11, the
        // congestion bits in its byte 1 as they came (the port never sets them).
        let r = port.borrow_mut().receive(&ui(0xc8)).expect("up");
        let at = crate::lan::AUTOSEND_BLOCK_AT;
        assert_eq!(&r.buffer[at + 2..at + 4], &[0x4d, 0x11]);
        assert_eq!(&r.buffer[at + 8..at + 12], &4u32.to_be_bytes());
        assert_eq!(&r.buffer[at + 4..at + 6], &4u16.to_be_bytes(), "the data's length");
        assert!(r.buffer[at + 0x1c..].windows(4).any(|w| w == [0xc6, 0x40, 0, 1]), "the NLP as it came");
        // SAP 04 (0x0140: link-station events only) has no owner of its unit data: dropped.
        assert!(port.borrow_mut().receive(&ui(0x04)).is_none());
        // A connection claims it (0x0c0f, register for unit data): up; released: dropped.
        for (reg, up) in [(0xa0u8, true), (0x20, false)] {
            let mut m = vec![0u8; crate::lan::SAP_ENTRY_LEN];
            m[0] = 0x80;
            m[3] = reg;
            m[4..8].copy_from_slice(&0xe2c1_d704u32.to_be_bytes());
            let mut blk = vec![0u8; 0x28];
            blk[0..2].copy_from_slice(&0x28u16.to_be_bytes());
            blk[2..4].copy_from_slice(&crate::lan::MODIFY_SAPS.to_be_bytes());
            blk[4..6].copy_from_slice(&(m.len() as u16).to_be_bytes());
            blk[6..8].copy_from_slice(&1u16.to_be_bytes());
            assert_eq!(b.ring(llc, &blk, &m, &[(IN[0].0, 0x12c)]).completed(), 0);
            assert_eq!(port.borrow_mut().receive(&ui(0x04)).is_some(), up, "registration {reg:#04x}");
        }
    }

    #[test]
    fn the_communications_trace_records_what_stations_take_and_what_the_port_answers() {
        use crate::lan::trace;
        let (mut b, wire, llc, port) = port();
        // A trace running, both directions, frames kept whole.
        let mut blk = vec![0u8; trace::START_BLOCK_LEN];
        blk[0..2].copy_from_slice(&(trace::START_BLOCK_LEN as u16).to_be_bytes());
        blk[2..4].copy_from_slice(&trace::START.to_be_bytes());
        blk[0x0e] = trace::DIR_BOTH;
        blk[0x10..0x12].copy_from_slice(&0x4000u16.to_be_bytes());
        blk[0x12] = 1;
        blk[0x14..0x16].copy_from_slice(&0x600u16.to_be_bytes());
        let cmd = crate::testing::fake_command(trace::START, &blk, &[], ServiceSelector::new(3, 3));
        {
            let mut p = port.borrow_mut();
            let p = &mut *p;
            assert!(matches!(p.trace.start(&cmd, &mut p.notes), Outcome::CompleteWith { status: 0, .. }));
        }
        let records = |port: &std::rc::Rc<std::cell::RefCell<LanIoa>>| port.borrow().trace.records;
        let ls = connected(&mut b, &wire, llc);
        let _ = ls;
        // The UA the connect took: sent SABME and received UA, both recorded.
        let before = records(&port);
        // An I-frame from the peer (up, and the RR the port answers): two records.
        wire.deliver(from_peer(&[0x04, 0x04, 0x00, 0x00, 0x2d, 0, 1]));
        later(&mut b);
        assert_eq!(records(&port), before + 2);
        // A TEST the port answers itself, on the SAP and on the null SAP: received and sent each.
        wire.deliver(from_peer(&[0x04, 0x04, 0xf3, 0x61]));
        wire.deliver(from_peer(&[0x00, 0x04, 0xf3, 0x61]));
        later(&mut b);
        assert_eq!(records(&port), before + 6);
    }

    #[test]
    fn what_is_not_decoded_halts() {
        let (mut b, _wire, llc, _port) = port();
        let ls = open(&mut b, llc);
        // A disconnect on a station never connected: DM, 0x33002a83.
        assert_eq!(b.ring(llc, &cmd12(DISCONNECT, ls), &[], &[]).completed(), 0x3300_2a83);
        let why = b.ring(llc, &cmd12(CONNECT, ls), &[], &[]).status;
        assert!(why.is_none());
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&XID_TEST.to_be_bytes());
        blk[6] = 1;
        let why = b.ring(llc, &blk, &[], &[]).halted().to_string();
        assert!(why.contains("form 1/0"), "{why}");
        // Local busy on a station not connected is refused, the blob naming the
        // station's correlator.
        let (status, blob) = refused(b.ring(llc, &busy_block(ls, 1), &[], &[]));
        assert_eq!((status, &blob[6..12]), (0x3300_2a5e, &[0xcd, 0x50, 0, 0, 0x77, 0x77][..]));
    }

    /// A refused command's op-end: its status and blob.
    fn refused(a: crate::testing::Answer) -> (u32, [u8; REPLY_BLOB_LEN]) {
        let status = a.completed();
        assert_ne!(status, 0, "refused");
        (status, blob_of(a.record.as_ref().unwrap()))
    }

    /// Open one more SAP, its entry's first four bytes `entry`.
    fn open_sap(b: &mut Bench, llc: u32, entry: [u8; 4]) {
        let mut blk = vec![0u8; 0x28];
        blk[0..2].copy_from_slice(&0x28u16.to_be_bytes());
        blk[2..4].copy_from_slice(&OPEN_SAPS.to_be_bytes());
        blk[4..6].copy_from_slice(&0x14u16.to_be_bytes());
        blk[6..8].copy_from_slice(&1u16.to_be_bytes());
        let mut e = vec![0u8; 0x14];
        e[..4].copy_from_slice(&entry);
        e[4..8].copy_from_slice(&2u32.to_be_bytes());
        b.ring(llc, &blk, &e, &[(IN[0].0, 0x12c)]).completed();
    }

    fn open_block(kind: u16, handle: u32, corr: u32) -> Vec<u8> {
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&OPEN_STATION.to_be_bytes());
        blk[4..6].copy_from_slice(&0x40u16.to_be_bytes());
        blk[6..8].copy_from_slice(&kind.to_be_bytes());
        blk[8..12].copy_from_slice(&handle.to_be_bytes());
        blk[12..16].copy_from_slice(&corr.to_be_bytes());
        blk
    }

    #[test]
    fn a_refused_open_station_ends_with_its_status_and_blob() {
        let (mut b, _wire, llc, port) = port();
        let ls = open(&mut b, llc);
        let nothing = [0xcc, 0x0a, 0, 0, 0, 0, 0, 0, 0, 0];
        // A second station to the same remote address and SAPs (two controllers to one
        // ADPTADR): 0x33002005, the blob naming the station open already.
        let (status, blob) = refused(b.ring(llc, &open_block(4, 0xe2c1_d704, 0x8888), &params(), &[]));
        assert_eq!(status, 0x3300_2005);
        assert_eq!(&blob[6..16], &[0xcc, 0x0a, 0xd3, 0xe2, 0, 0, 0, 0, 0x77, 0x77]);
        assert_eq!(port.borrow().stations.list.len(), 1);
        // A type the port does not take.
        let (status, blob) = refused(b.ring(llc, &open_block(3, 0xe2c1_d704, 0x8888), &params(), &[]));
        assert_eq!((status, &blob[6..16]), (0x3300_2a48, &nothing[..]));
        // A SAP handle of no open SAP.
        let (status, blob) = refused(b.ring(llc, &open_block(4, 0xe2c1_d712, 0x8888), &params(), &[]));
        assert_eq!((status, &blob[6..16]), (0x3300_2aa9, &nothing[..]));
        // A SAP open for LLC type 1 only (a controller whose SSAP is a type-1 SAP).
        open_sap(&mut b, llc, [0x12, 0x01, 0x00, 0x00]);
        let (status, blob) = refused(b.ring(llc, &open_block(4, 0xe2c1_d712, 0x8888), &params(), &[]));
        assert_eq!((status, &blob[6..16]), (0x3300_2a59, &nothing[..]));
        // A parameter the port refuses: an odd remote SAP.
        let mut p = params();
        p[llc2::param_off::REMOTE_SAP] = 0x05;
        let (status, blob) = refused(b.ring(llc, &open_block(4, 0xe2c1_d704, 0x8888), &p, &[]));
        assert_eq!((status, &blob[6..16]), (0x3300_2a4f, &nothing[..]));
        // Type 2 naming no station, and naming one the system opened itself (the blob names it).
        let (status, blob) = refused(b.ring(llc, &open_block(2, 0xd3e2_0009, 0x8888), &params(), &[]));
        assert_eq!((status, &blob[6..16]), (0x3300_2a4d, &nothing[..]));
        let (status, blob) = refused(b.ring(llc, &open_block(2, ls, 0x8888), &params(), &[]));
        assert_eq!((status, &blob[6..16]), (0x3300_2005, &[0xcc, 0x0a, 0xd3, 0xe2, 0, 0, 0, 0, 0x77, 0x77][..]));
        let p = port.borrow();
        assert_eq!((p.stations.list.len(), p.stations.list[0].correlator), (1, 0x7777));
    }

    #[test]
    fn every_station_slot_in_use_refuses_an_open() {
        let (mut b, _wire, llc, port) = port();
        for i in 0..STATION_MAX.value() as u16 {
            let mut p = params();
            p[llc2::param_off::REMOTE_MAC + 4..llc2::param_off::REMOTE_MAC + 6].copy_from_slice(&i.to_be_bytes());
            b.ring(llc, &open_block(4, 0xe2c1_d704, i as u32), &p, &[]).completed();
        }
        let mut p = params();
        p[llc2::param_off::REMOTE_MAC] = 0x0a;
        let (status, blob) = refused(b.ring(llc, &open_block(4, 0xe2c1_d704, 0x8888), &p, &[]));
        assert_eq!((status, &blob[6..16]), (0x3300_2a84, &[0xcc, 0x0a, 0, 0, 0, 0, 0, 0, 0, 0][..]));
        assert_eq!(port.borrow().stations.list.len(), STATION_MAX.value());
    }

    #[test]
    fn refused_close_modify_and_xid_end_with_their_status_and_blob() {
        let (mut b, _wire, llc, port) = port();
        let ls = open(&mut b, llc);
        let close = |kind: u16, named: u32, sap: u32| {
            let mut blk = vec![0u8; 0x10];
            blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
            blk[2..4].copy_from_slice(&CLOSE_STATION.to_be_bytes());
            blk[6..8].copy_from_slice(&kind.to_be_bytes());
            blk[8..12].copy_from_slice(&named.to_be_bytes());
            blk[12..16].copy_from_slice(&sap.to_be_bytes());
            blk
        };
        // Close: the blob names the command's type at +0x0a.  After every refused open the
        // system closes by its own correlator, which names no station: 0x33002a57.
        for (kind, named, sap, want) in [
            (1u16, 0x8888u32, 0xe2c1_d704u32, 0x3300_2a57u32),
            (2, 0xd3e2_0009, 0xe2c1_d704, 0x3300_2a4d),
            (3, ls, 0xe2c1_d704, 0x3300_2a86),
            (2, ls, 0xe2c1_d7f0, 0x3300_2aa9),
        ] {
            let (status, blob) = refused(b.ring(llc, &close(kind, named, sap), &[], &[]));
            let mut k = [0xcc, 0x0b, 0, 0, 0, 0, 0, 0, 0, 0];
            k[4..6].copy_from_slice(&kind.to_be_bytes());
            assert_eq!((status, &blob[6..16]), (want, &k[..]), "type {kind} {named:#x}");
        }
        assert_eq!(port.borrow().stations.list.len(), 1);
        // Modify naming no station.
        let (status, blob) = refused(b.ring(llc, &modify(0xd3e2_0009, llc2::modify_bit::T1), &params(), &[]));
        assert_eq!((status, &blob[6..12]), (0x3300_2a4d, &[0xcc, 0x0c, 0, 0, 0, 0][..]));
        // XID: no station, too long, and on a SAP whose entry keeps XIDs from the system.
        let xid = |ls: u32, len: u16| {
            let mut blk = vec![0u8; 0x10];
            blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
            blk[2..4].copy_from_slice(&XID_TEST.to_be_bytes());
            blk[4..6].copy_from_slice(&len.to_be_bytes());
            blk[8..12].copy_from_slice(&ls.to_be_bytes());
            blk
        };
        let nothing = [0xcc, 0x20, 0, 0, 0, 0, 0, 0, 0, 0];
        let (status, blob) = refused(b.ring(llc, &xid(0xd3e2_0009, 0), &[], &[(IN[0].0, 0x100)]));
        assert_eq!((status, &blob[6..16]), (0x3300_2a4d, &nothing[..]));
        let (status, blob) = refused(b.ring(llc, &xid(ls, 0x101), &[0; 0x101], &[(IN[0].0, 0x100)]));
        assert_eq!((status, &blob[6..16]), (0x3300_2a5d, &nothing[..]));
        open_sap(&mut b, llc, [0x08, 0x03, 0x00, 0x40]);
        let ls8 = {
            let mut p = params();
            p[llc2::param_off::REMOTE_SAP] = 0x08;
            let a = b.ring(llc, &open_block(4, 0xe2c1_d708, 0x9999), &p, &[]);
            assert_eq!(a.completed(), 0);
            u32::from_be_bytes(blob_of(a.record.as_ref().unwrap())[8..12].try_into().unwrap())
        };
        let (status, blob) = refused(b.ring(llc, &xid(ls8, 3), &[0x32, 0x40, 0x01], &[(IN[0].0, 0x100)]));
        assert_eq!((status, &blob[6..16]), (0x3300_2a49, &nothing[..]));
        assert_eq!(b.bus.units[0].parked(), 0);
    }

    #[test]
    fn a_refused_connect_or_disconnect_ends_with_its_status() {
        let (mut b, wire, llc, _port) = port();
        let ls = open(&mut b, llc);
        let (status, blob) = refused(b.ring(llc, &cmd12(CONNECT, 0xd3e2_0009), &[], &[]));
        assert_eq!((status, &blob[6..12]), (0x3300_2a4d, &[0xcd, 0x00, 0, 0, 0, 0][..]));
        let (status, blob) = refused(b.ring(llc, &cmd12(DISCONNECT, 0xd3e2_0009), &[], &[]));
        assert_eq!((status, &blob[6..12]), (0x3300_2a4d, &[0xcd, 0x01, 0, 0, 0, 0][..]));
        // Connecting: a second connect 0x33002a61.
        assert!(b.ring(llc, &cmd12(CONNECT, ls), &[], &[]).status.is_none());
        let (status, blob) = refused(b.ring(llc, &cmd12(CONNECT, ls), &[], &[]));
        assert_eq!((status, &blob[6..12]), (0x3300_2a61, &[0xcd, 0x00, 0, 0, 0, 0][..]));
        // Connected: a connect 0x43002a7c.
        wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
        assert_eq!(posted(&later(&mut b), "command")[0].0, 0);
        let (status, blob) = refused(b.ring(llc, &cmd12(CONNECT, ls), &[], &[]));
        assert_eq!((status, &blob[6..12]), (0x4300_2a7c, &[0xcd, 0x00, 0, 0, 0, 0][..]));
        // Disconnecting: a connect and a disconnect 0x33002a62.
        assert!(b.ring(llc, &cmd12(DISCONNECT, ls), &[], &[]).status.is_none());
        let (status, _) = refused(b.ring(llc, &cmd12(CONNECT, ls), &[], &[]));
        assert_eq!(status, 0x3300_2a62);
        let (status, blob) = refused(b.ring(llc, &cmd12(DISCONNECT, ls), &[], &[]));
        assert_eq!((status, &blob[6..12]), (0x3300_2a62, &[0xcd, 0x01, 0, 0, 0, 0][..]));
    }

    fn send_entry(ls: u32, n: u16) -> Vec<u8> {
        let mut e = vec![0u8; SEND_ENTRY_LEN];
        e[0..2].copy_from_slice(&(SEND_ENTRY_LEN as u16).to_be_bytes());
        e[2..4].copy_from_slice(&SEND.to_be_bytes());
        e[4..6].copy_from_slice(&n.to_be_bytes());
        e[8..12].copy_from_slice(&ls.to_be_bytes());
        e
    }

    fn segmented_entry(ls: u32, n: u32) -> Vec<u8> {
        let mut blk = vec![0u8; SEND_SEGMENTED_ENTRY_LEN];
        blk[0..4].copy_from_slice(&[0x00, 0x18, 0x0d, 0x12]);
        blk[4..8].copy_from_slice(&n.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        blk[0x0c..0x15].copy_from_slice(&[0x2d, 0, 1, 0, 0, 0, 0x83, 1, 0]);
        blk
    }

    /// A refused send's blob: the code alone.
    fn blank(code: u16) -> [u8; 0x10] {
        let mut b = [0u8; 0x10];
        b[6..8].copy_from_slice(&(code | 0xc000).to_be_bytes());
        b
    }

    #[test]
    fn a_refused_i_frame_send_ends_with_its_status_and_the_code_alone() {
        let (mut b, wire, llc, port) = port();
        let ls = open(&mut b, llc);
        // Not connected: 0x33002a5e.  No station: 0x33002a4d.  Segmented on a station not
        // segmenting: 0x33002adb.
        let (status, blob) = refused(b.ring(llc, &send_entry(ls, 2), b"PC", &[]));
        assert_eq!((status, &blob[..0x10]), (0x3300_2a5e, &blank(SEND)[..]));
        let (status, blob) = refused(b.ring(llc, &send_entry(0xd3e2_0009, 2), b"PC", &[]));
        assert_eq!((status, &blob[..0x10]), (0x3300_2a4d, &blank(SEND)[..]));
        let (status, blob) = refused(b.ring(llc, &segmented_entry(0xd3e2_0009, 3), &[0x60, 0, 0], &[]));
        assert_eq!((status, &blob[..0x10]), (0x3300_2a4d, &blank(SEND_SEGMENTED)[..]));
        let (status, blob) = refused(b.ring(llc, &segmented_entry(ls, 3), &[0x60, 0, 0], &[]));
        assert_eq!((status, &blob[..0x10]), (0x3300_2adb, &blank(SEND_SEGMENTED)[..]));
        // Connected, an I-field longer than the station's largest: 0x33002a5d.
        b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
        wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
        later(&mut b);
        let big = vec![0u8; 0x5d9];
        let (status, blob) = refused(b.ring(llc, &send_entry(ls, big.len() as u16), &big, &[]));
        assert_eq!((status, &blob[..0x10]), (0x3300_2a5d, &blank(SEND)[..]));
        // The station's FRMR out: 0x47002a6a.
        let step = b.step;
        port.borrow_mut().station_frame(&from_peer(&[0x04, 0x05, 0x01, 0x0a]), step);
        assert_eq!(port.borrow().stations.list[0].state, llc2::State::Rejecting);
        let (status, blob) = refused(b.ring(llc, &send_entry(ls, 2), b"PC", &[]));
        assert_eq!((status, &blob[..0x10]), (0x4700_2a6a, &blank(SEND)[..]));
        assert_eq!(b.bus.units[0].parked(), 0);
    }

    /// The `0x4d1a` block a record carries.
    fn station_error(rec: &InboundRecord) -> Vec<u8> {
        let at = crate::lan::AUTOSEND_BLOCK_AT;
        rec.buffer[at..at + 0x1c].to_vec()
    }

    fn down_reason(rec: &InboundRecord) -> Option<u32> {
        let at = crate::lan::AUTOSEND_BLOCK_AT;
        let b = &rec.buffer[at..at + 0x10];
        (b[2..4] == [0x4d, 0x01]).then(|| u32::from_be_bytes(b[12..16].try_into().unwrap()))
    }

    #[test]
    fn a_frmr_received_ends_the_sends_tells_the_system_and_disconnects() {
        let (mut b, wire, llc, port) = port();
        let mut p = params();
        p[llc2::param_off::FLAG_23] = 1;
        let ls = open_with(&mut b, llc, &p);
        b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
        wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
        later(&mut b);
        assert!(b.ring(llc, &send_entry(ls, 2), b"PC", &[]).status.is_none());
        b.sink.drain();
        // FRMR: DISC P=1, the send ends 0x47002a6c (no entry acknowledged), 0x4d1a type 1 up.
        let step = b.step;
        let frmr = from_peer(&[0x04, 0x05, 0x87, 0x00, 0x00, 0x02, 0x00, 0x08]);
        let recs = port.borrow_mut().station_frame(&frmr, step).expect("a station's frame");
        assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x53]);
        assert_eq!(recs.len(), 1);
        let mut want = vec![0, 0x1c, 0x4d, 0x1a, 0, 0, 0, 1, 0, 0, 0x77, 0x77, 0x47, 0x00, 0x2a, 0x6c];
        want.resize(0x1c, 0);
        assert_eq!(station_error(&recs[0]), want);
        let ends = posted(&later(&mut b), "command");
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].0, 0x4700_2a6c);
        assert_eq!(&blob_of(&ends[0].1)[..0x10], &blank(SEND)[..]);
        // The UA: down, 0x4d01 reason 5.
        let step = b.step;
        let recs = port.borrow_mut().station_frame(&from_peer(&[0x04, 0x05, 0x73]), step).unwrap();
        assert_eq!(recs.iter().filter_map(down_reason).collect::<Vec<_>>(), vec![5]);
        assert_eq!(port.borrow().stations.list[0].state, llc2::State::Disconnected);
    }

    #[test]
    fn a_frmr_the_port_sends_ends_the_sends_tells_the_system_and_gives_up_unanswered() {
        let (mut b, wire, llc, port) = port();
        let ls = connected(&mut b, &wire, llc);
        assert!(b.ring(llc, &send_entry(ls, 2), b"PC", &[]).status.is_none());
        b.sink.drain();
        // An RR acknowledging what was never sent: FRMR (Z), the send ends 0x47002a6a.
        let step = b.step;
        let recs = port.borrow_mut().station_frame(&from_peer(&[0x04, 0x05, 0x01, 0x0a]), step).unwrap();
        let f = last_sent(&wire);
        assert_eq!((f[2], f[7]), (0x87, 0x08));
        assert_eq!(&station_error(&recs[0])[..0x10], &[0, 0x1c, 0x4d, 0x1a, 0, 0, 0, 1, 0, 0, 0x77, 0x77, 0x47, 0x00, 0x2a, 0x6a]);
        let ends = posted(&later(&mut b), "command");
        assert_eq!(ends.iter().map(|e| e.0).collect::<Vec<_>>(), vec![0x4700_2a6a]);
        // Nothing answers: the FRMR again on T1, then DISC and 0x4d01 reason 3.
        let mut reasons = Vec::new();
        let mut frmrs = 0;
        while reasons.is_empty() {
            let at = port.borrow().stations.list[0].next_deadline().expect("a timer runs");
            let recs = port.borrow_mut().stations_tick(at);
            reasons.extend(recs.iter().filter_map(down_reason));
            frmrs += (reasons.is_empty() && last_sent(&wire)[2] == 0x87) as usize;
        }
        assert_eq!(reasons, vec![3]);
        assert_eq!(frmrs, 10, "N2 resends");
        assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x53]);
    }

    #[test]
    fn an_i_field_too_long_ends_the_sends_with_its_own_status() {
        let (mut b, wire, llc, port) = port();
        let ls = connected(&mut b, &wire, llc);
        port.borrow_mut().stations.list[0].params.max_i = 4;
        assert!(b.ring(llc, &send_entry(ls, 2), b"PC", &[]).status.is_none());
        b.sink.drain();
        let step = b.step;
        let recs = port.borrow_mut().station_frame(&from_peer(&[0x04, 0x04, 0x00, 0x00, 1, 2, 3, 4, 5]), step).unwrap();
        assert_eq!(&station_error(&recs[0])[12..16], &[0x47, 0x00, 0x2a, 0x7d]);
        let ends = posted(&later(&mut b), "command");
        assert_eq!(ends.iter().map(|e| e.0).collect::<Vec<_>>(), vec![0x4700_2a7d]);
    }

    #[test]
    fn a_disconnect_while_connecting_ends_the_connect_and_sends_disc() {
        let (mut b, wire, llc, _port) = port();
        let ls = open(&mut b, llc);
        assert!(b.ring(llc, &cmd12(CONNECT, ls), &[], &[]).status.is_none());
        // The connect ends 0x33002a5c, its blob the code alone; DISC P=1; the disconnect held.
        let a = b.ring(llc, &cmd12(DISCONNECT, ls), &[], &[]);
        assert!(a.halt.is_none(), "{:?}", a.halt);
        assert_eq!(a.status, Some(0x3300_2a5c));
        assert_eq!(&blob_of(a.record.as_ref().unwrap())[..0x10], &blank(CONNECT)[..]);
        assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x53]);
        assert_eq!(b.bus.units[0].parked(), 1);
        // UA completes it with the correlator.
        wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
        let ends = posted(&later(&mut b), "command");
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].0, 0);
        assert_eq!(&blob_of(&ends[0].1)[6..12], &[0xcd, 0x01, 0, 0, 0x77, 0x77]);

        // DM answers it: 0x27002a5a.
        b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
        b.ring(llc, &cmd12(DISCONNECT, ls), &[], &[]);
        wire.deliver(from_peer(&[0x04, 0x05, 0x1f]));
        let ends = posted(&later(&mut b), "command");
        assert_eq!(ends.iter().map(|e| e.0).collect::<Vec<_>>(), vec![0x2700_2a5a]);
    }

    #[test]
    fn a_disconnect_after_the_ports_frmr_sends_dm_and_completes() {
        let (mut b, wire, llc, port) = port();
        let ls = connected(&mut b, &wire, llc);
        let step = b.step;
        port.borrow_mut().station_frame(&from_peer(&[0x04, 0x05, 0x01, 0x0a]), step);
        let a = b.ring(llc, &cmd12(DISCONNECT, ls), &[], &[]);
        assert_eq!(a.completed(), 0);
        assert_eq!(&blob_of(a.record.as_ref().unwrap())[6..12], &[0xcd, 0x01, 0, 0, 0x77, 0x77]);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x0f]);
        assert_eq!(port.borrow().stations.list[0].state, llc2::State::Disconnected);
    }

    #[test]
    fn a_disconnect_while_the_remotes_connect_is_asked_is_refused() {
        let (mut b, _wire, llc, port) = port();
        let ls = open(&mut b, llc);
        let step = b.step;
        let recs = port.borrow_mut().station_frame(&from_peer(&[0x04, 0x04, 0x7f]), step).unwrap();
        assert_eq!(recs.len(), 1);
        let (status, blob) = refused(b.ring(llc, &cmd12(DISCONNECT, ls), &[], &[]));
        assert_eq!((status, &blob[6..12]), (0x3300_2aaf, &[0xcd, 0x01, 0, 0, 0, 0][..]));
    }

    /// An XID command block for station `ls` carrying `len` bytes.
    fn xid_block(ls: u32, len: u16) -> Vec<u8> {
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&XID_TEST.to_be_bytes());
        blk[4..6].copy_from_slice(&len.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        blk[12..16].copy_from_slice(&1u32.to_be_bytes());
        blk
    }

    /// The system takes the remote's connection: its answer to the 0x4d00 in `recs`
    /// (`d3e20000 0000 8d00 00000000`).
    fn take_connection(port: &std::rc::Rc<std::cell::RefCell<LanIoa>>, recs: &[InboundRecord], step: u64) {
        let wire12 = [0u8, 0, 0x80, 0x02, 0, 0, 0, 1, 0, 0, 0, 0];
        let ext = [0xd3, 0xe2, 0, 0, 0, 0, 0x8d, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];
        let t = Taken { conn: recs[0].conn, step, wire: &wire12, buffer: &recs[0].buffer, ext: Some(ext), reply: &[] };
        port.borrow_mut().station_record_taken(&t);
    }

    /// The XID commands among the frames the port sent from `from` on.
    fn xid_commands_sent(wire: &solstice_devices::FakePort, from: usize) -> usize {
        wire.sent.borrow()[from..].iter().filter(|f| f.len() > 16 && f[15] & 1 == 0 && f[16] & 0xef == 0xaf).count()
    }

    #[test]
    fn an_xid_while_the_remotes_connect_is_asked_is_refused_and_never_sent() {
        // The remote's SABME is asked (0x4d00), and before it
        // answers the system sends an XID3.  The port refuses it 0x33002a58 and sends
        // nothing; the system then takes the connection and no XID follows on the link.
        let (mut b, wire, llc, port) = port();
        let ls = open(&mut b, llc);
        let step = b.step;
        let recs = port.borrow_mut().station_frame(&from_peer(&[0x04, 0x04, 0x7f]), step).unwrap();
        assert_eq!(recs.len(), 1);
        let before = wire.sent.borrow().len();
        let (status, blob) = refused(b.ring(llc, &xid_block(ls, 0x42), &[0x32; 0x42], &[(IN[0].0, 0x100)]));
        assert_eq!((status, &blob[6..16]), (0x3300_2a58, &[0xcc, 0x20, 0, 0, 0, 0, 0, 0, 0, 0][..]));
        assert_eq!(wire.sent.borrow().len(), before, "nothing sent");
        assert_eq!(b.bus.units[0].parked(), 0);
        let mut log = Vec::new();
        grab(&mut log, &mut b.sink, &port);
        assert_eq!(failed(&log), Vec::<&String>::new(), "a race the protocol allows, not a fault");
        let step = b.step;
        take_connection(&port, &recs, step);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x73]);
        assert_eq!(port.borrow().stations.list[0].state, llc2::State::Connected);
        // Well past the XID's retry time: no XID on the active link.
        for _ in 0..20 {
            b.step += 71 * llc2::TIMER_TICK.value();
            later(&mut b);
        }
        assert_eq!(xid_commands_sent(&wire, before), 0);
        // Once the answer is in, an XID is the system's to send again.
        let a = b.ring(llc, &xid_block(ls, 0x42), &[0x32; 0x42], &[(IN[0].0, 0x100)]);
        assert!(a.status.is_none() && a.halt.is_none(), "{:?}", a.halt);
        assert_eq!(xid_commands_sent(&wire, before), 1);
    }

    #[test]
    fn an_xid_out_when_the_remote_asks_to_connect_ends_and_is_never_retried() {
        // The other order: the XID is out when the remote's SABME arrives.  The port ends
        // it 0x33002a58 there and asks the system; taken, the link carries no XID retry.
        let (mut b, wire, llc, port) = port();
        let ls = open(&mut b, llc);
        let before = wire.sent.borrow().len();
        let a = b.ring(llc, &xid_block(ls, 0x42), &[0x32; 0x42], &[(IN[0].0, 0x100)]);
        assert!(a.status.is_none() && a.halt.is_none(), "{:?}", a.halt);
        assert_eq!(xid_commands_sent(&wire, before), 1);
        // A second while it is out: refused 0x33002a71, the first going on.
        let (status, _) = refused(b.ring(llc, &xid_block(ls, 0x42), &[0x32; 0x42], &[(IN[0].0, 0x100)]));
        assert_eq!(status, 0x3300_2a71);
        assert_eq!(xid_commands_sent(&wire, before), 1);
        let step = b.step;
        let recs = port.borrow_mut().station_frame(&from_peer(&[0x04, 0x04, 0x7f]), step).unwrap();
        assert_eq!(recs.len(), 1);
        let ends = posted(&later(&mut b), "command");
        assert_eq!(ends.iter().map(|e| e.0).collect::<Vec<_>>(), vec![0x3300_2a58]);
        let step = b.step;
        take_connection(&port, &recs, step);
        assert_eq!(port.borrow().stations.list[0].state, llc2::State::Connected);
        for _ in 0..20 {
            b.step += 71 * llc2::TIMER_TICK.value();
            later(&mut b);
        }
        assert_eq!(xid_commands_sent(&wire, before), 1, "the one XID, never retried");
    }

    /// The trace lines the port wrote so far: those the bus took into `sink` (taken from
    /// it) and those it still holds.
    fn grab(log: &mut Vec<String>, sink: &mut solstice_bus::sink::Outbox, port: &std::rc::Rc<std::cell::RefCell<LanIoa>>) {
        for e in sink.events.drain(..) {
            if let Event::Trace(t) = e {
                log.push(t);
            }
        }
        log.extend(port.borrow().notes.lines().map(String::from));
        port.borrow_mut().notes.take();
    }

    fn failed(log: &[String]) -> Vec<&String> {
        log.iter().filter(|l| l.contains(FAILED)).collect()
    }

    fn close_block(kind: u16, named: u32) -> Vec<u8> {
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&CLOSE_STATION.to_be_bytes());
        blk[6..8].copy_from_slice(&kind.to_be_bytes());
        blk[8..12].copy_from_slice(&named.to_be_bytes());
        blk[12..16].copy_from_slice(&0xe2c1_d704u32.to_be_bytes());
        blk
    }

    #[test]
    fn the_systems_open_to_a_remote_that_called_in_first_is_refused_naming_its_station() {
        // A dial collision (two systems at IPL): the remote's XID arrives and
        // the port makes a station for it, asking the system (0x4c20 kind 2); before the
        // system has taken that, its own controller opens a station to the same remote and
        // SAPs.  The port refuses the open 0x33002005, the blob naming the station it
        // made; the system closes that station by its handle, its answer to the 0x4c20 then
        // finds none and is dropped, and its open again succeeds.  None of it is a fault.
        let (mut b, _wire, llc, port) = port();
        let mut log = Vec::new();
        grab(&mut log, &mut b.sink, &port);
        let step = b.step;
        let recs = port.borrow_mut().with_stations(|st, p| st.remote_calls_in(p, PEER, 0x04, 0x04, &[], step)).expect("SAP 04 takes calls");
        assert_eq!(recs.len(), 1, "0x4c20 up");
        let (status, blob) = refused(b.ring(llc, &open_block(4, 0xe2c1_d704, 0x0002), &params(), &[]));
        assert_eq!((status, &blob[6..16]), (0x3300_2005, &[0xcc, 0x0a, 0xd3, 0xe2, 0, 0, 0, 0, 0, 0][..]));
        grab(&mut log, &mut b.sink, &port);
        assert!(log.iter().any(|l| l.contains("the remote called in first") && l.contains("0x0c0a refused 0x33002005")), "{log:#?}");
        // The system closes the station the refusal named.
        let a = b.ring(llc, &close_block(2, 0xd3e2_0000), &[], &[]);
        assert_eq!(a.completed(), 0);
        assert!(port.borrow().stations.list.is_empty());
        // Its answer to the remote's XID (action 3: send nothing, close) comes after.
        let mut decline = ANSWER_NULL;
        decline[8..12].copy_from_slice(&3u32.to_be_bytes());
        let step = b.step;
        port.borrow_mut().xid_answer(&decline, &[], step);
        grab(&mut log, &mut b.sink, &port);
        assert!(log.iter().any(|l| l.contains("closed since with the request out: dropped")), "{log:#?}");
        // The open again: the same slot, the station the system's.
        assert_eq!(open(&mut b, llc), 0xd3e2_0000);
        assert!(!port.borrow().stations.list[0].provisional);
        grab(&mut log, &mut b.sink, &port);
        assert_eq!(failed(&log), Vec::<&String>::new());
        // A second open to the same remote and SAPs while the system's own station is open
        // (two controllers to one address) stays a fault.
        let (status, _) = refused(b.ring(llc, &open_block(4, 0xe2c1_d704, 0x0003), &params(), &[]));
        assert_eq!(status, 0x3300_2005);
        grab(&mut log, &mut b.sink, &port);
        let f = failed(&log);
        assert!(f.len() == 1 && f[0].contains("exists already, 0xd3e20000"), "{f:?}");
    }

    #[test]
    fn the_partner_disconnecting_is_not_a_fault_and_a_send_after_it_is_refused_unmarked() {
        let (mut b, wire, llc, port) = port();
        let ls = connected(&mut b, &wire, llc);
        let mut log = Vec::new();
        wire.deliver(from_peer(&[0x04, 0x04, 0x53])); // DISC, P=1
        let mut sink = later(&mut b);
        assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x73]);
        assert_eq!(posted(&sink, "inbound").len(), 1);
        grab(&mut log, &mut sink, &port);
        assert!(log.iter().any(|l| l.contains("went down: RemoteDisc")), "{log:#?}");
        // The system's send that crossed the DISC: the 0x33002a5e.
        let (status, _) = refused(b.ring(llc, &send_entry(ls, 2), b"PC", &[]));
        assert_eq!(status, 0x3300_2a5e);
        grab(&mut log, &mut b.sink, &port);
        assert!(log.iter().any(|l| l.contains("refused 0x33002a5e")), "{log:#?}");
        assert_eq!(failed(&log), Vec::<&String>::new());

        // A DM out of turn is a fault.
        let (mut b2, wire2, llc2_conn, port2) = self::port();
        connected(&mut b2, &wire2, llc2_conn);
        let mut log = Vec::new();
        wire2.deliver(from_peer(&[0x04, 0x05, 0x1f])); // DM, F=1
        let mut sink = later(&mut b2);
        grab(&mut log, &mut sink, &port2);
        let f = failed(&log);
        assert!(f.iter().any(|l| l.contains("went down: RemoteDm")), "{f:?}");
    }

    #[test]
    fn an_idle_station_sends_one_poll_per_inactivity_interval() {
        // Ti (10 s here) runs out on an idle link: one RR command P=1, answered F=1 by the
        // remote; then nothing until Ti runs out again.
        let (mut b, wire, llc, port) = port();
        connected(&mut b, &wire, llc);
        let ti = (100 + 1) * llc2::TIMER_TICK.value();
        let mut last = None;
        for round in 0..4 {
            let at = port.borrow().stations.next_deadline().expect("Ti runs");
            if let Some(prev) = last {
                assert_eq!(at, prev + 1 + ti, "round {round}: due Ti after the answer");
            }
            let before = wire.sent.borrow().len();
            assert!(port.borrow_mut().stations_tick(at - 1).is_empty());
            assert_eq!(wire.sent.borrow().len(), before, "round {round}: nothing before Ti");
            port.borrow_mut().stations_tick(at);
            let sent: Vec<Vec<u8>> = wire.sent.borrow()[before..].to_vec();
            assert_eq!(sent.len(), 1, "round {round}: one poll, {sent:02x?}");
            assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x01, 0x01], "RR command, P=1, N(R)=0");
            port.borrow_mut().station_frame(&from_peer(&[0x04, 0x05, 0x01, 0x01]), at + 1);
            assert_eq!(wire.sent.borrow().len(), before + 1, "round {round}: the answer needs none");
            last = Some(at);
        }
        let notes = port.borrow().notes.lines().filter(|l| l.contains("LLC S {")).count();
        assert_eq!(notes, 4, "one frame traced per poll");
        assert!(port.borrow().notes.lines().any(|l| l.contains("LLC S { kind: Rr, nr: 0, pf: true } command")));
    }

    #[test]
    fn a_0x4c20_or_0x4d00_the_system_ends_in_error_is_a_close_not_a_fault() {
        // The system ends a record still pending on a connection it closes with an error
        // completion (0xc2): no extended status, no reply.
        let (mut b, _wire, _llc, port) = port();
        let wire12 = [0u8, 0, 0, 0xc2, 0, 0, 0, 1, 0, 0, 0, 0];
        let step = b.step;
        let recs = port.borrow_mut().with_stations(|st, p| st.remote_calls_in(p, PEER, 0x04, 0x04, &[], step)).expect("SAP 04 takes calls");
        assert_eq!(port.borrow().stations.asked.len(), 1);
        let t = Taken { conn: recs[0].conn, step, wire: &wire12, buffer: &recs[0].buffer, ext: None, reply: &[] };
        port.borrow_mut().station_record_taken(&t);
        {
            let p = port.borrow();
            assert!(p.stations.asked.is_empty(), "the request is no longer out");
            assert!(p.stations.list[0].provisional, "the call-in station waits for the remote's next XID");
            assert!(p.notes.lines().any(|l| l.contains("0x4c20 for 0xd3e20000 (kind 2) ended in error")));
        }
        let mut log = Vec::new();
        grab(&mut log, &mut b.sink, &port);
        // The remote's SABME on a station the system opened: 0x4d00, ended in error.
        let (mut b, _wire, llc2_conn, port2) = self::port();
        let ls = open(&mut b, llc2_conn);
        let step = b.step;
        let recs = port2.borrow_mut().station_frame(&from_peer(&[0x04, 0x04, 0x7f]), step).unwrap();
        assert_eq!(port2.borrow().stations.connect_asked.len(), 1);
        let t = Taken { conn: recs[0].conn, step, wire: &wire12, buffer: &recs[0].buffer, ext: None, reply: &[] };
        port2.borrow_mut().station_record_taken(&t);
        assert!(port2.borrow().stations.connect_asked.is_empty());
        assert!(port2.borrow().notes.lines().any(|l| l.contains("0x4d00 for 0x00007777 (kind 1) ended in error")));
        grab(&mut log, &mut b.sink, &port2);
        assert_eq!(failed(&log), Vec::<&String>::new());
        // Nothing waits on the answer now: the system's disconnect is taken (DM, 0x33002a83).
        let a = b.ring(llc2_conn, &cmd12(DISCONNECT, ls), &[], &[]);
        assert_eq!(a.completed(), 0x3300_2a83);
    }

    #[test]
    fn a_station_holds_a_bounded_number_of_assemblies_the_oldest_going_up_first() {
        let mut st = Stations::default();
        let first = |k: u8| {
            let mut piu = vec![0x28, 0x00, k, k, 0x00, 0x01, 0x6b, 0x80, 0x00];
            piu.extend_from_slice(&[k; 4]);
            piu
        };
        let mut up = Vec::new();
        for k in 0..(ASSEMBLY_MAX_PER_STATION as u8 + 4) {
            up.extend(st.reassemble(0xd3e2_0000, first(k)));
        }
        // Another station's are its own.
        assert!(st.reassemble(0xd3e2_0001, first(0x80)).is_empty());
        assert_eq!(st.assembling.iter().filter(|(h, _)| *h == 0xd3e2_0000).count(), ASSEMBLY_MAX_PER_STATION);
        assert_eq!(st.assemblies_cut_short, 4);
        let ru: Vec<Vec<u8>> = up
            .into_iter()
            .map(|u| match u {
                Up::Piu { ru, .. } => ru,
                Up::Field(_) => panic!("a PIU"),
            })
            .collect();
        assert_eq!(ru, (0..4u8).map(|k| vec![k; 4]).collect::<Vec<_>>(), "the oldest first, as they were");
        // A frame too short for a TH flushes what is held: the cap, and the frame.
        assert_eq!(st.reassemble(0xd3e2_0000, vec![0x2c, 0x00]).len(), ASSEMBLY_MAX_PER_STATION + 1);
    }
}
