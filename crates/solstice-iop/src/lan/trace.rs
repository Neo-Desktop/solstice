//! The communications trace (`STRCMNTRC` / `ENDCMNTRC` on the line): the MAC layer's
//! frame trace, as the system drives it on the MAC layer's data connection.
//!
//! The commands and records (offsets in the blocks and records that cross the bus):
//!
//! * **`0x0101` start**: block `0x18` bytes `{+4 u16 the filter's DATA-OUT
//!   length (<= 0x0c), +6 u16 a filter follows (0/1), +8 u32 0, +0x0c u16 the system's
//!   token, +0x0e u8 direction (1 received, 2 sent, 3 both; another value is taken as 3),
//!   +0x10 u16 the trace buffer's size (0 = 0x468c), +0x14 u16 the most bytes kept of a
//!   frame (0, or more than the adapter's 1514, = 1514)}`.  The filter, in DATA-OUT, is
//!   `{+0 u16 length, +2 u16 kind, +4 the value}` ([`Filter`]).  Answered with a response
//!   block `{status, 0, 0, 0xc101, token}`.
//! * **Records**: every frame the adapter sends (at the
//!   transmit's completion) and receives (the frame as the chip delivered it, without its
//!   FCS), that the direction and the filter take, is appended to the trace buffer as
//!   `{u16 sequence, u8 direction code (3 received, 2 sent), the frame's first bytes from
//!   its destination address on, u16 the frame's length, u32 0, u32 the IOP's clock in 10 us
//!   units, u16 the record's length}` -- [`RECORD_OVERHEAD`] bytes around the frame's.
//!   That is the RISC system's record ([`RecordForm::Risc`]).  The CISC system's
//!   ([`RecordForm::Cisc`]) ends shorter: `{.., u16 the frame's length, u32 0, u16 the IOP's
//!   clock in 100 ms units, u16 the record's length}`, [`CISC_RECORD_OVERHEAD`] bytes around
//!   the frame's.  Its printer reads the frame between the record's third byte and the
//!   trailer's 10 bytes, the frame's length at the trailer's `+0`, and prints the clock
//!   as it stands, in seconds (0 to 6553.5).
//! * **`0x4101` up**: a buffer the next record does not fit goes up on the
//!   connection the trace was started on, as a 16-byte block `{0x0010, 0x4101, u16 the
//!   bytes, 0, u32 0, u16 token, u16 why: 1 full, 2 the trace stopped}` and the records.
//! * **`0x0103` stop**: block `0x0e` bytes, `+0x0c` the token.  The last
//!   buffer goes up (why 2) if it holds a record; then 12 bytes of DATA-IN `{u8 4, u8 0,
//!   u16 0, u32 0, u32 the IOP's clock now}` and the response block `{0, 0, 0, 0xc103,
//!   token}`.
//!
//! The system takes each `0x4101`'s data as-is, uses only the block's `+4` and `+0x0e`, and
//! times the records back from the stop: the stop's DATA-IN `+4..+0x0b` is the IOP's clock
//! then, each record's stamp is counted back from it in 10 us units to the time of day it
//! took at the stop; DATA-IN `+0` must be 4 or the records get no times.
//!
//! What the port refuses it answers with a `0x3300xxxx` status and its response block
//! ([`Refusal`], answered through `LanIoa::refuse`):
//!
//! * **start**: a block not 0x18 bytes `0x33001aa4`; `+6` not 0 or 1, or `+8` not 0,
//!   `0x3300146c`; a trace already running `0x33001464`; a filter longer than 0x0c bytes
//!   `0x33001502`, of a kind it does not know `0x33001500`, of the wrong length for its kind
//!   `0x33001501`, longer than its DATA-OUT `0x33001503`; a buffer smaller than the frame
//!   limit `0x33001467`.  The blob `{0xc101, the start block's token}`, no trace started.
//!   The system fails STRCMNTRC on any of them.
//! * **stop**: a block not 0x0e bytes `0x33001aa4`; no trace running, or a token not the
//!   running trace's, `0x33001450`.  No DATA-IN; the blob `{0xc103, the stop block's token}`;
//!   a trace running runs on.  The system only logs it.

use solstice_bus::declared::Declared;
use solstice_bus::ioa::{Command, InboundRecord, Notes, Outcome, Reply};
use solstice_bus::rrcb::DataIn;

use super::{response_blob, short_data_in, up_record, FAILED, STATUS_PORT_CLEAN};

/// The refusals of a start and a stop (see the module's description).  The system's STRCMNTRC
/// and ENDCMNTRC send only blocks the port takes, so these answer only a malformed or repeated
/// command.
pub const REFUSED_LENGTH: u32 = 0x3300_1aa4;
pub const REFUSED_BLOCK: u32 = 0x3300_146c;
pub const REFUSED_RUNNING: u32 = 0x3300_1464;
pub const REFUSED_FILTER_LONG: u32 = 0x3300_1502;
pub const REFUSED_FILTER_KIND: u32 = 0x3300_1500;
pub const REFUSED_FILTER_LENGTH: u32 = 0x3300_1501;
pub const REFUSED_FILTER_SHORT: u32 = 0x3300_1503;
pub const REFUSED_LIMIT: u32 = 0x3300_1467;
pub const REFUSED_NOT_RUNNING: u32 = 0x3300_1450;

/// A start or stop the port refuses: its status, its blob, and why (for the port's
/// [`FAILED`] line).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: u32,
    pub reply: Reply,
    pub why: String,
}

/// `0x0101`: start the trace.
pub const START: u16 = 0x0101;
pub const START_BLOCK_LEN: usize = 0x18;
/// `0x0103`: stop it.
pub const STOP: u16 = 0x0103;
pub const STOP_BLOCK_LEN: usize = 0x0e;
/// The stop's DATA-IN: `{u8 4, u8 0, u16 0, u32 0, u32 the IOP's clock}`.
pub const STOP_ANSWER_LEN: usize = 12;

/// The MAC layer's upward trace-data block.
pub const TRACE_DATA: Declared<u16> = Declared::new(
    0x4101,
    "required — the trace-data block to the host, {0x0010, 0x4101, u16 bytes, 0, u32 0, u16 token, u16 why} and the records; PRTCMNTRC prints the frames sent this way",
);
pub const TRACE_DATA_LEN: usize = 0x10;
/// Why a buffer went up.
pub const WHY_FULL: u16 = 1;
pub const WHY_STOPPED: u16 = 2;

/// The record's direction codes (3 a frame received, 2 a frame sent, recorded at the
/// transmit's completion).
pub const CODE_RECEIVED: u8 = 3;
pub const CODE_SENT: u8 = 2;
/// The start block's direction values (another is taken as both).
pub const DIR_RECEIVED: u8 = 1;
pub const DIR_SENT: u8 = 2;
pub const DIR_BOTH: u8 = 3;

/// The bytes a record carries besides the frame's: 3 before, 12 after.
pub const RECORD_OVERHEAD: usize = 15;
/// The CISC system's record: 3 before, 10 after.
pub const CISC_RECORD_OVERHEAD: usize = 13;

/// Whose record the trace makes: the RISC system's, or the CISC system's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecordForm {
    /// `{seq, code, frame, u16 length, u32 0, u32 clock (10 us), u16 record length}`.
    #[default]
    Risc,
    /// `{seq, code, frame, u16 length, u32 0, u16 clock (100 ms), u16 record length}`.
    Cisc,
}

impl RecordForm {
    /// The bytes a record carries besides the frame's.
    pub fn overhead(self) -> usize {
        match self {
            RecordForm::Risc => RECORD_OVERHEAD,
            RecordForm::Cisc => CISC_RECORD_OVERHEAD,
        }
    }
}

/// The trace buffer's size when the start block's `+0x10` is 0.
pub const DEFAULT_BUFFER: Declared<usize> = Declared::new(
    0x468c,
    "declared — the trace buffer size when the start block's +0x10 is 0; the system's STRCMNTRC always names a size (MAXSTG), so the default is never used",
);
/// The most bytes of a frame a record can carry: the port's largest frame without its
/// FCS, the limit when the start block's `+0x14` is 0 or more.
pub const FRAME_MAX: Declared<usize> = Declared::new(
    1514,
    "required — the largest frame without its FCS (0x5ea, Ethernet's 1514), the limit when the start block's +0x14 is 0 or more",
);
/// The shortest frame on the wire, without its FCS: what the port delivers and sends of a
/// shorter one.
pub const FRAME_MIN: Declared<usize> = Declared::new(
    60,
    "required — Ethernet's shortest frame without its FCS (IEEE 802.3): a shorter frame is sent and traced as 60 bytes, padded with zeros",
);
/// The records one `0x4101` can carry here: an IOP-originated message goes up in one 4 KB
/// page of the bus's window, and must not fill it -- the composed message is at most
/// [`UP_MESSAGE_MAX`] bytes -- so a buffer larger than this goes up at this size.
pub const UP_BYTES_MAX: Declared<usize> = Declared::new(
    4036,
    "declared — an upward message is at most 0xff8 bytes of one 4 KB page (0x18 header, 0x18 block record, 4 data record header, the data rounded up to 8): a larger trace buffer goes up in pieces of at most 4036 bytes; a message of the whole 0x1000-byte page halts the system",
);
/// The longest `0x4101` message the port sends: the header, the block's record and the data
/// record, short of a whole page.
pub const UP_MESSAGE_MAX: usize = 0xff8;
/// The IOP clock stamped in a record, in units a second.
pub const CLOCK_RATE: Declared<u64> = Declared::new(
    100_000,
    "required — the system reads the IOP clock in a record's stamp in 10 us units",
);
/// The IOP clock in the CISC system's record, in units a second: a halfword that wraps.
pub const CISC_CLOCK_RATE: Declared<u64> = Declared::new(
    10,
    "required — the CISC system prints a record's halfword stamp as seconds to 100 ms, 0 to 6553.5",
);
/// The bus's clock, in ticks a second, when the port is not told the machine's: the time base
/// at the reference `clock.rate` (see [`super::REFERENCE_RATE`]).  The port is told the declared
/// rate at attach ([`CommTrace::set_rate`]).
pub const BUS_RATE: Declared<u64> = Declared::new(
    51_200_000,
    "declared — the bus's clock is the time base; 51,200,000 ticks a second unless the machine's declared clock.rate is given at attach",
);

/// Every value the trace asserts rather than derives, with its source.
pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("LAN_TRACE_DATA", format!("{:#06x}", TRACE_DATA.value()), TRACE_DATA.source),
        ("LAN_TRACE_DEFAULT_BUFFER", format!("{:#x}", DEFAULT_BUFFER.value()), DEFAULT_BUFFER.source),
        ("LAN_TRACE_FRAME_MAX", format!("{}", FRAME_MAX.value()), FRAME_MAX.source),
        ("LAN_TRACE_FRAME_MIN", format!("{}", FRAME_MIN.value()), FRAME_MIN.source),
        ("LAN_TRACE_UP_BYTES_MAX", format!("{}", UP_BYTES_MAX.value()), UP_BYTES_MAX.source),
        ("LAN_TRACE_CLOCK_RATE", format!("{}", CLOCK_RATE.value()), CLOCK_RATE.source),
        ("LAN_TRACE_CISC_CLOCK_RATE", format!("{}", CISC_CLOCK_RATE.value()), CISC_CLOCK_RATE.source),
        ("LAN_TRACE_BUS_RATE", format!("{}", BUS_RATE.value()), BUS_RATE.source),
    ]
}

/// What a start block's DATA-OUT asks the trace to keep (as the MAC layer parses it and
/// its recorders apply it).  The MAC and SAPs are those of the frame's
/// far end: its destination on a frame sent, its source on one received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    /// Every frame.
    All,
    /// Kind 1, 8 bytes: a remote controller -- its MAC, and the remote and local SAPs.
    Controller { mac: [u8; 6], remote_sap: u8, local_sap: u8 },
    /// Kind 2, 6 bytes: a remote MAC.
    Mac([u8; 6]),
    /// Kind 3, 1 byte: the remote SAP.
    RemoteSap(u8),
    /// Kind 4, 1 byte: the local SAP.
    LocalSap(u8),
    /// Kind 5, 1 byte: the IP protocol.
    Protocol(u8),
    /// Kind 6, 8 bytes: a remote IP address and its mask.
    Ip { addr: u32, mask: u32 },
}

/// Ethernet-II type `0x80d5`: SNA over Ethernet, its LLC header 3 bytes into the data.
const TYPE_80D5: u16 = 0x80d5;
/// Below this the type field is an 802.3 length.
const LENGTH_LIMIT: u16 = 1501;

impl Filter {
    /// The filter in a start block's DATA-OUT, or the status the MAC layer refuses it with and
    /// why.  A filter shorter than its own header is refused as one longer than its DATA-OUT
    /// (the system sends no such filter).
    pub fn parse(d: &[u8]) -> Result<Filter, (u32, String)> {
        if d.len() < 4 {
            return Err((REFUSED_FILTER_SHORT, format!("the filter is {} bytes, shorter than its header", d.len())));
        }
        let len = u16::from_be_bytes([d[0], d[1]]) as usize;
        let kind = u16::from_be_bytes([d[2], d[3]]);
        if d.len() - 4 < len {
            return Err((REFUSED_FILTER_SHORT, format!("the filter says {len} bytes and DATA-OUT holds {}", d.len() - 4)));
        }
        let v = &d[4..4 + len];
        let want = match kind {
            1 | 6 => 8,
            2 => 6,
            3..=5 => 1,
            _ => return Err((REFUSED_FILTER_KIND, format!("filter kind {kind} is not one the MAC layer knows"))),
        };
        if len != want {
            return Err((REFUSED_FILTER_LENGTH, format!("filter kind {kind} is {len} bytes, not {want}")));
        }
        let mac = |v: &[u8]| [v[0], v[1], v[2], v[3], v[4], v[5]];
        let be32 = |o: usize| u32::from_be_bytes([v[o], v[o + 1], v[o + 2], v[o + 3]]);
        Ok(match kind {
            1 => Filter::Controller { mac: mac(v), remote_sap: v[6] & 0xfe, local_sap: v[7] & 0xfe },
            2 => Filter::Mac(mac(v)),
            3 => Filter::RemoteSap(v[0] & 0xfe),
            4 => Filter::LocalSap(v[0] & 0xfe),
            5 => Filter::Protocol(v[0]),
            _ => Filter::Ip { addr: be32(0) & be32(4), mask: be32(4) },
        })
    }

    /// Whether the MAC layer records `frame`, `sent` or received -- its tests as it makes
    /// them, the odd ones too (a remote-SAP test on an Ethernet-II frame reads its type
    /// field).
    pub fn takes(&self, frame: &[u8], sent: bool) -> bool {
        let at = |o: usize| frame.get(o).copied().unwrap_or(0);
        let kind = u16::from_be_bytes([at(12), at(13)]);
        // The far end's address: the destination of a frame sent; the source of one
        // received, its first byte's top bit masked (compared under 7f ff ff ff ff ff).
        let far_is = |mac: &[u8; 6]| {
            if sent {
                (0..6).all(|i| at(i) == mac[i])
            } else {
                (0..6).all(|i| at(6 + i) & if i == 0 { 0x7f } else { 0xff } == mac[i] & if i == 0 { 0x7f } else { 0xff })
            }
        };
        // The LLC header: after the length of an 802.3 frame, 3 bytes into a 0x80d5 one.
        let llc = if kind < LENGTH_LIMIT {
            Some(14)
        } else if kind == TYPE_80D5 {
            Some(17)
        } else {
            None
        };
        // The far end's SAP is the DSAP of a frame sent and the SSAP of one received.
        let (far, near) = if sent { (0, 1) } else { (1, 0) };
        match *self {
            Filter::All => true,
            Filter::Controller { mac, remote_sap, local_sap } => {
                far_is(&mac)
                    && llc.is_some_and(|l| at(l + far) & 0xfe == remote_sap && at(l + near) & 0xfe == local_sap)
            }
            Filter::Mac(mac) => far_is(&mac),
            // An Ethernet-II frame's "LLC" is its type field (the bytes there are tested).
            Filter::RemoteSap(s) => at(llc.unwrap_or(12) + far) & 0xfe == s,
            Filter::LocalSap(s) => llc.is_some_and(|l| at(l + near) & 0xfe == s),
            Filter::Protocol(p) => {
                if kind < LENGTH_LIMIT {
                    snap_ip(frame) && at(31) == p
                } else {
                    kind == 0x0800 && at(23) == p
                }
            }
            Filter::Ip { addr, mask } => {
                // The far end's address: the destination of a datagram sent, the source of
                // one received.
                let ip = if kind < LENGTH_LIMIT {
                    if !snap_ip(frame) {
                        return false;
                    }
                    22
                } else if kind == 0x0800 {
                    14
                } else {
                    return false;
                };
                let o = ip + if sent { 16 } else { 12 };
                let a = u32::from_be_bytes([at(o), at(o + 1), at(o + 2), at(o + 3)]);
                a & mask == addr
            }
        }
    }
}

/// An 802.3 frame carrying IPv4 under SNAP: `aa aa 03`, type `0x0800`.
fn snap_ip(frame: &[u8]) -> bool {
    frame.len() >= 22 && frame[14] == 0xaa && frame[15] == 0xaa && frame[16] == 0x03 && frame[20..22] == [0x08, 0x00]
}

/// One running trace.
#[derive(Clone, Debug)]
struct Session {
    /// The connection it was started on: its buffers go up there.
    conn: u32,
    token: u16,
    direction: u8,
    /// The most bytes of a frame a record keeps.
    limit: usize,
    /// The trace buffer's size, and what goes up at once here ([`UP_BYTES_MAX`]).
    buffer: usize,
    filter: Filter,
    /// The next record's sequence number (the first is 1).
    seq: u16,
    /// The records not yet sent up.
    held: Vec<u8>,
}

/// The MAC layer's frame trace: off, or one session.
#[derive(Clone, Debug)]
pub struct CommTrace {
    session: Option<Session>,
    /// Trace data owed to the host, each with the step it became due.
    up: Vec<(u64, InboundRecord)>,
    /// Records made, and buffers sent up, over the run.
    pub records: u64,
    pub buffers_up: u64,
    /// The bus's clock, in ticks a second: what a step is in the IOP's clock.
    rate: u64,
    /// Whose record it makes: the machine's, not saved ([`CommTrace::set_form`]).
    form: RecordForm,
}

impl Default for CommTrace {
    fn default() -> CommTrace {
        CommTrace { session: None, up: Vec::new(), records: 0, buffers_up: 0, rate: BUS_RATE.value(), form: RecordForm::Risc }
    }
}

impl CommTrace {
    /// The bus's clock rate, in ticks a second (the machine's declared `clock.rate`).
    pub fn set_rate(&mut self, rate: u64) {
        self.rate = rate.max(1);
    }

    pub fn rate(&self) -> u64 {
        self.rate
    }

    /// Whose record the trace makes (the RISC system's unless told): the machine's, set at
    /// attach and again after a snapshot's load.
    pub fn set_form(&mut self, form: RecordForm) {
        self.form = form;
    }

    pub fn form(&self) -> RecordForm {
        self.form
    }

    /// The IOP's clock at `step`, in [`CLOCK_RATE`] units.
    fn clock(&self, step: u64) -> u32 {
        clock(step, self.rate)
    }

    pub fn running(&self) -> bool {
        self.session.is_some()
    }

    /// The IOP was reset: a trace running ends, its data unsent.  The run's counts run on.
    pub fn reset(&mut self) {
        self.session = None;
        self.up.clear();
    }

    /// `0x0101`, on connection `cmd.conn`, its refusal answered here (a [`FAILED`] line and the
    /// refusal's op-end); the port answers it through `LanIoa::refuse` ([`CommTrace::try_start`]).
    pub fn start(&mut self, cmd: &Command<'_>, notes: &mut Notes) -> Outcome {
        self.try_start(cmd, notes).unwrap_or_else(|r| {
            notes.push(format!("{FAILED}step {} {:#06x} refused {:#010x}: {}", cmd.step, cmd.code, r.status, r.why));
            Outcome::CompleteWith { status: r.status, reply: r.reply }
        })
    }

    /// `0x0101`, on connection `cmd.conn`: started, or the MAC layer's refusal (no trace
    /// started, nothing changed).
    pub fn try_start(&mut self, cmd: &Command<'_>, notes: &mut Notes) -> Result<Outcome, Refusal> {
        let b = cmd.block;
        let refuse = |status: u32, why: String| Refusal {
            status,
            reply: Reply::Blob(response_blob(START, [cmd.u16_at(0x0c).unwrap_or(0), 0, 0])),
            why: format!("trace start: {why}"),
        };
        if b.len() != START_BLOCK_LEN || cmd.block_len() != Some(START_BLOCK_LEN as u16) {
            return Err(refuse(REFUSED_LENGTH, format!("the block is not {START_BLOCK_LEN:#x} bytes")));
        }
        let be16 = |o: usize| u16::from_be_bytes([b[o], b[o + 1]]);
        let filtered = be16(6);
        if filtered > 1 {
            return Err(refuse(REFUSED_BLOCK, format!("+6 is {filtered:#06x}, not 0 or 1")));
        }
        if u32::from_be_bytes([b[8], b[9], b[10], b[11]]) != 0 {
            return Err(refuse(REFUSED_BLOCK, "+8 is not 0".into()));
        }
        if let Some(s) = &self.session {
            return Err(refuse(REFUSED_RUNNING, format!("a trace is already running (token {:#06x})", s.token)));
        }
        let filter = if filtered == 1 {
            let n = be16(4) as usize;
            if n > 0x0c {
                return Err(refuse(REFUSED_FILTER_LONG, format!("the filter's DATA-OUT is {n:#x} bytes, more than 0x0c")));
            }
            match Filter::parse(&cmd.data_out[..n.min(cmd.data_out.len())]) {
                Ok(f) => f,
                Err((status, why)) => return Err(refuse(status, why)),
            }
        } else {
            Filter::All
        };
        let token = be16(0x0c);
        let direction = match b[0x0e] {
            d @ (DIR_RECEIVED | DIR_SENT | DIR_BOTH) => d,
            _ => DIR_BOTH,
        };
        let asked = be16(0x10) as usize;
        let buffer = (if asked == 0 { DEFAULT_BUFFER.value() } else { asked } + 3) & !3;
        let raw_limit = be16(0x14) as usize;
        if buffer < raw_limit {
            return Err(refuse(
                REFUSED_LIMIT,
                format!("the buffer ({buffer:#x}) is smaller than the frame limit ({raw_limit:#x})"),
            ));
        }
        let limit = if raw_limit == 0 || raw_limit > FRAME_MAX.value() { FRAME_MAX.value() } else { raw_limit };
        let up = buffer.min(UP_BYTES_MAX.value());
        if limit + self.form.overhead() > up {
            // The port's own bound (its upward page): no refusal status names it.
            return Ok(Outcome::Halt(format!(
                "LAN| trace start: a {limit}-byte frame's record does not fit the {up:#x}-byte buffer the port sends up: {}",
                cmd.dump()
            )));
        }
        self.session = Some(Session {
            conn: cmd.conn,
            token,
            direction,
            limit,
            buffer: up,
            filter,
            seq: 1,
            held: Vec::new(),
        });
        notes.push(format!(
            "LAN| step {} trace started on connection {}: token {token:#06x}, {}, {limit} bytes of a frame, buffer {buffer:#x}{}, {filter:?}",
            cmd.step,
            cmd.conn,
            match direction {
                DIR_RECEIVED => "received",
                DIR_SENT => "sent",
                _ => "both directions",
            },
            if up < buffer { format!(" (up in {up:#x}-byte pieces)") } else { String::new() },
        ));
        Ok(Outcome::CompleteWith {
            status: STATUS_PORT_CLEAN.value(),
            reply: Reply::Blob(response_blob(START, [token, 0, 0])),
        })
    }

    /// `0x0103`: the last buffer goes up, the IOP's clock into DATA-IN -- or the MAC layer's
    /// refusal (no DATA-IN, a trace running runs on).
    pub fn stop(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>, notes: &mut Notes) -> Result<Outcome, Refusal> {
        if let Some(r) = self.stop_refusal(cmd) {
            return Err(r);
        }
        // Room for the answer before the trace ends: a stop the port cannot answer leaves it
        // running, its records held.
        if data_in.capacity() < STOP_ANSWER_LEN {
            return Ok(short_data_in("trace stop", data_in.capacity(), STOP_ANSWER_LEN, cmd));
        }
        let answer = self.stop_answer(cmd)?;
        data_in.put(&answer);
        notes.push(format!(
            "LAN| step {} trace stopped: {} records, {} buffers up in all",
            cmd.step, self.records, self.buffers_up
        ));
        Ok(Outcome::CompleteWith {
            status: STATUS_PORT_CLEAN.value(),
            reply: Reply::Blob(response_blob(STOP, [cmd.u16_at(0x0c).unwrap_or(0), 0, 0])),
        })
    }

    /// Why the MAC layer refuses the stop `cmd`, if it does.
    fn stop_refusal(&self, cmd: &Command<'_>) -> Option<Refusal> {
        let token = cmd.u16_at(0x0c).unwrap_or(0);
        let refuse = |status: u32, why: String| Refusal {
            status,
            reply: Reply::Blob(response_blob(STOP, [token, 0, 0])),
            why: format!("trace stop: {why}"),
        };
        if cmd.block.len() != STOP_BLOCK_LEN || cmd.block_len() != Some(STOP_BLOCK_LEN as u16) {
            return Some(refuse(REFUSED_LENGTH, format!("the block is not {STOP_BLOCK_LEN:#x} bytes")));
        }
        match &self.session {
            None => Some(refuse(REFUSED_NOT_RUNNING, format!("token {token:#06x}: no trace is running"))),
            Some(s) if s.token != token => Some(refuse(
                REFUSED_NOT_RUNNING,
                format!("token {token:#06x} is not the running trace's {:#06x}", s.token),
            )),
            Some(_) => None,
        }
    }

    /// The stop's DATA-IN, the session ended and its last buffer owed -- or the MAC layer's
    /// refusal.
    pub fn stop_answer(&mut self, cmd: &Command<'_>) -> Result<[u8; STOP_ANSWER_LEN], Refusal> {
        if let Some(r) = self.stop_refusal(cmd) {
            return Err(r);
        }
        self.flush(WHY_STOPPED, cmd.step);
        self.session = None;
        let mut a = [0u8; STOP_ANSWER_LEN];
        a[0] = 4;
        a[8..12].copy_from_slice(&self.clock(cmd.step).to_be_bytes());
        Ok(a)
    }

    /// A frame the adapter sent, at `step`.
    pub fn sent(&mut self, frame: &[u8], step: u64) {
        self.record(frame, true, step);
    }

    /// A frame the adapter received (its address, or broadcast), at `step`.
    pub fn received(&mut self, frame: &[u8], step: u64) {
        self.record(frame, false, step);
    }

    fn record(&mut self, frame: &[u8], sent: bool, step: u64) {
        let Some(s) = self.session.as_ref() else { return };
        let wanted = if sent { s.direction != DIR_RECEIVED } else { s.direction != DIR_SENT };
        if !wanted || !s.filter.takes(frame, sent) {
            return;
        }
        let len = frame.len().max(FRAME_MIN.value());
        let kept = len.min(s.limit);
        let need = kept + self.form.overhead();
        if need > s.buffer - s.held.len() {
            self.flush(WHY_FULL, step);
        }
        let stamp = self.clock(step);
        let tenths = (step as u128 * CISC_CLOCK_RATE.value() as u128 / self.rate.max(1) as u128) as u16;
        let form = self.form;
        let Some(s) = self.session.as_mut() else { return };
        let mut r = Vec::with_capacity(need);
        r.extend_from_slice(&s.seq.to_be_bytes());
        r.push(if sent { CODE_SENT } else { CODE_RECEIVED });
        r.extend_from_slice(&frame[..kept.min(frame.len())]);
        r.resize(3 + kept, 0);
        r.extend_from_slice(&(len as u16).to_be_bytes());
        r.extend_from_slice(&[0; 4]);
        match form {
            RecordForm::Risc => r.extend_from_slice(&stamp.to_be_bytes()),
            RecordForm::Cisc => r.extend_from_slice(&tenths.to_be_bytes()),
        }
        r.extend_from_slice(&(need as u16).to_be_bytes());
        s.held.extend_from_slice(&r);
        s.seq = s.seq.wrapping_add(1);
        self.records += 1;
    }

    /// Send the held records up, `why`, if there are any.
    fn flush(&mut self, why: u16, step: u64) {
        let Some(s) = self.session.as_mut() else { return };
        if s.held.is_empty() {
            return;
        }
        let data = std::mem::take(&mut s.held);
        let mut block = vec![0u8; TRACE_DATA_LEN];
        block[0..2].copy_from_slice(&(TRACE_DATA_LEN as u16).to_be_bytes());
        block[2..4].copy_from_slice(&TRACE_DATA.value().to_be_bytes());
        block[4..6].copy_from_slice(&(data.len() as u16).to_be_bytes());
        block[0x0c..0x0e].copy_from_slice(&s.token.to_be_bytes());
        block[0x0e..0x10].copy_from_slice(&why.to_be_bytes());
        let what = format!(
            "trace data, {} bytes, {}",
            data.len(),
            if why == WHY_FULL { "the buffer is full" } else { "the trace stopped" }
        );
        self.up.push((step, up_record(&block, &data, s.conn, what)));
        self.buffers_up += 1;
    }

    /// The trace data due by `step`.
    pub fn take_up(&mut self, step: u64) -> Vec<InboundRecord> {
        let (due, later): (Vec<_>, Vec<_>) = self.up.drain(..).partition(|(at, _)| *at <= step);
        self.up = later;
        due.into_iter().map(|(_, r)| r).collect()
    }

    /// Trace buffers composed and not yet handed to the host.
    pub fn unsent(&self) -> usize {
        self.up.len()
    }

    /// When the next trace data is due.
    pub fn due(&self) -> Option<u64> {
        self.up.iter().map(|(at, _)| *at).min()
    }

    /// The connection `conn` closed: a trace started there ends, its data unsent (the buffer
    /// is dropped).
    pub fn connection_closed(&mut self, conn: u32, notes: &mut Notes) {
        self.up.retain(|(_, r)| r.conn != conn);
        if self.session.as_ref().is_some_and(|s| s.conn == conn) {
            self.session = None;
            notes.push(format!("{FAILED}connection {conn} closed: the trace running on it ended, its data unsent"));
        }
    }
}

/// The IOP's clock at `step` of a bus clock of `rate` ticks a second.
fn clock(step: u64, rate: u64) -> u32 {
    (step as u128 * CLOCK_RATE.value() as u128 / rate.max(1) as u128) as u32
}


// -- the state file (`solstice_formats::state`)
use solstice_formats::state::{Reader as StReader, State as StState, StateError as StError, Writer as StWriter};
impl StState for Filter {
    fn put(&self, w: &mut StWriter) {
        match *self {
            Filter::All => w.u8(0),
            Filter::Controller { mac, remote_sap, local_sap } => {
                w.u8(1);
                w.put(&mac);
                w.u8(remote_sap);
                w.u8(local_sap);
            }
            Filter::Mac(mac) => {
                w.u8(2);
                w.put(&mac);
            }
            Filter::RemoteSap(s) => {
                w.u8(3);
                w.u8(s);
            }
            Filter::LocalSap(s) => {
                w.u8(4);
                w.u8(s);
            }
            Filter::Protocol(p) => {
                w.u8(5);
                w.u8(p);
            }
            Filter::Ip { addr, mask } => {
                w.u8(6);
                w.u32(addr);
                w.u32(mask);
            }
        }
    }
    fn get(r: &mut StReader) -> Result<Self, StError> {
        Ok(match r.u8()? {
            0 => Filter::All,
            1 => Filter::Controller { mac: r.get()?, remote_sap: r.u8()?, local_sap: r.u8()? },
            2 => Filter::Mac(r.get()?),
            3 => Filter::RemoteSap(r.u8()?),
            4 => Filter::LocalSap(r.u8()?),
            5 => Filter::Protocol(r.u8()?),
            6 => Filter::Ip { addr: r.u32()?, mask: r.u32()? },
            _ => return Err(r.error("not a trace filter")),
        })
    }
}

solstice_formats::state_struct!(Session { conn, token, direction, limit, buffer, filter, seq, held });
solstice_formats::state_struct!(CommTrace { session, up, records, buffers_up, rate } skip { form = RecordForm::Risc });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::fake_command;
    use solstice_bus::ipcf::ServiceSelector;

    const MAC_DATA: ServiceSelector = ServiceSelector::new(3, 3);
    const OURS: [u8; 6] = [0x02, 0x00, 0x35, 0x27, 0x23, 0x04];
    const HOST: [u8; 6] = [0x02, 0x00, 0x0a, 0x5e, 0x00, 0x01];

    fn start_block(token: u16, dir: u8, buffer: u16, limit: u16, filter_len: u16) -> Vec<u8> {
        let mut b = vec![0u8; START_BLOCK_LEN];
        b[0..2].copy_from_slice(&(START_BLOCK_LEN as u16).to_be_bytes());
        b[2..4].copy_from_slice(&START.to_be_bytes());
        b[4..6].copy_from_slice(&filter_len.to_be_bytes());
        b[6..8].copy_from_slice(&u16::from(filter_len > 0).to_be_bytes());
        b[0x0c..0x0e].copy_from_slice(&token.to_be_bytes());
        b[0x0e] = dir;
        b[0x10..0x12].copy_from_slice(&buffer.to_be_bytes());
        b[0x12] = 1;
        b[0x14..0x16].copy_from_slice(&limit.to_be_bytes());
        b
    }

    fn stop_block(token: u16) -> Vec<u8> {
        let mut b = vec![0u8; STOP_BLOCK_LEN];
        b[0..2].copy_from_slice(&(STOP_BLOCK_LEN as u16).to_be_bytes());
        b[2..4].copy_from_slice(&STOP.to_be_bytes());
        b[0x0c..0x0e].copy_from_slice(&token.to_be_bytes());
        b
    }

    fn started(dir: u8, buffer: u16, limit: u16) -> CommTrace {
        let mut t = CommTrace::default();
        let blk = start_block(0x1234, dir, buffer, limit, 0);
        let out = t.start(&fake_command(START, &blk, &[], MAC_DATA), &mut Notes::default());
        assert_eq!(
            out,
            Outcome::CompleteWith {
                status: 0,
                reply: Reply::Blob(response_blob(START, [0x1234, 0, 0]))
            }
        );
        t
    }

    /// An Ethernet-II IPv4 frame `from` -> `to`, `ip_len` bytes of datagram.
    fn ipv4(to: [u8; 6], from: [u8; 6], src: [u8; 4], dst: [u8; 4], proto: u8, ip_len: usize) -> Vec<u8> {
        let mut f = to.to_vec();
        f.extend_from_slice(&from);
        f.extend_from_slice(&[0x08, 0x00]);
        let mut ip = vec![0u8; ip_len.max(20)];
        ip[0] = 0x45;
        ip[9] = proto;
        ip[12..16].copy_from_slice(&src);
        ip[16..20].copy_from_slice(&dst);
        f.extend_from_slice(&ip);
        f
    }

    /// The records of one 0x4101's buffer.
    fn records_of(r: &InboundRecord) -> (Vec<u8>, Vec<u8>) {
        use crate::control::{AUTOSEND_BLOCK_AT, AUTOSEND_HEADER_LEN};
        let block = r.buffer[AUTOSEND_BLOCK_AT..AUTOSEND_BLOCK_AT + TRACE_DATA_LEN].to_vec();
        // The data record after the block's record (the 0x10-byte block rounds to 0x18).
        let d = AUTOSEND_HEADER_LEN + 0x18;
        let n = u16::from_be_bytes([r.buffer[d + 2], r.buffer[d + 3]]) as usize;
        (block, r.buffer[d + 4..d + 4 + n].to_vec())
    }

    #[test]
    fn a_record_is_the_frame_between_its_sequence_and_its_trailer() {
        let mut t = started(DIR_BOTH, 0, 100);
        let f = ipv4(HOST, OURS, [10, 94, 0, 2], [10, 94, 0, 1], 1, 84);
        t.sent(&f, 512_000);
        let rx = ipv4(OURS, HOST, [10, 94, 0, 1], [10, 94, 0, 2], 1, 28);
        t.received(&rx, 1_024_000);
        assert!(t.take_up(u64::MAX).is_empty(), "nothing goes up while the buffer has room");
        let blk = stop_block(0x1234);
        let answer = t.stop_answer(&fake_command(STOP, &blk, &[], MAC_DATA)).expect("stops");
        assert_eq!(answer[0], 4);
        assert_eq!(&answer[8..12], &clock(1_000, BUS_RATE.value()).to_be_bytes());
        let up = t.take_up(1_000);
        assert_eq!(up.len(), 1);
        let (block, data) = records_of(&up[0]);
        assert_eq!(&block[0..4], &[0x00, 0x10, 0x41, 0x01]);
        assert_eq!(u16::from_be_bytes([block[4], block[5]]) as usize, data.len());
        assert_eq!(&block[0x0c..0x10], &[0x12, 0x34, 0x00, WHY_STOPPED as u8]);
        // The first: 98 bytes sent, kept whole under the 100-byte limit.
        assert_eq!(&data[0..3], &[0, 1, CODE_SENT]);
        assert_eq!(&data[3..3 + 98], &f[..]);
        let tail = &data[101..113];
        assert_eq!(&tail[0..2], &98u16.to_be_bytes());
        assert_eq!(&tail[2..6], &[0; 4]);
        assert_eq!(&tail[6..10], &1000u32.to_be_bytes());
        assert_eq!(&tail[10..12], &113u16.to_be_bytes());
        // The second: 42 bytes received, as the 60-byte frame the chip delivers.
        let r2 = &data[113..];
        assert_eq!(&r2[0..3], &[0, 2, CODE_RECEIVED]);
        assert_eq!(&r2[3..3 + 42], &rx[..]);
        assert_eq!(&r2[3 + 42..3 + 60], &[0; 18]);
        assert_eq!(&r2[63..65], &60u16.to_be_bytes());
        assert_eq!(&r2[69..73], &2000u32.to_be_bytes());
        assert_eq!(&r2[73..75], &75u16.to_be_bytes());
        assert_eq!(r2.len(), 75);
        assert!(!t.running());
    }

    /// The CISC system's record: the frame between the sequence and a 10-byte trailer whose
    /// clock is a halfword of tenths of a second.
    #[test]
    fn the_cisc_record_ends_in_the_frames_length_a_tenths_clock_and_its_own_length() {
        let mut t = CommTrace::default();
        t.set_form(RecordForm::Cisc);
        let blk = start_block(0x1234, DIR_BOTH, 0, 100, 0);
        t.start(&fake_command(START, &blk, &[], MAC_DATA), &mut Notes::default());
        let f = ipv4(HOST, OURS, [10, 94, 0, 2], [10, 94, 0, 1], 1, 84);
        // 1.5 s of the bus's clock, then 6553.7 s: the halfword has wrapped
        t.sent(&f, BUS_RATE.value() * 3 / 2);
        let rx = ipv4(OURS, HOST, [10, 94, 0, 1], [10, 94, 0, 2], 1, 28);
        t.received(&rx, BUS_RATE.value() * 65537 / 10);
        t.flush(WHY_STOPPED, 0);
        let (block, data) = records_of(&t.take_up(0)[0]);
        assert_eq!(u16::from_be_bytes([block[4], block[5]]) as usize, data.len());
        assert_eq!(&data[0..3], &[0, 1, CODE_SENT]);
        assert_eq!(&data[3..101], &f[..]);
        assert_eq!(&data[101..111], &[0, 98, 0, 0, 0, 0, 0, 15, 0, 111]);
        let r2 = &data[111..];
        assert_eq!(&r2[0..3], &[0, 2, CODE_RECEIVED]);
        assert_eq!(&r2[3..3 + 42], &rx[..]);
        assert_eq!(&r2[63..], &[0, 60, 0, 0, 0, 0, 0, 1, 0, 73]);
        assert_eq!(60 + CISC_RECORD_OVERHEAD, 73);
    }

    /// The CISC record's buffer holds records of its own size: four 73-byte records fill
    /// 0x124 bytes, where three of the RISC system's 75 would leave a fourth over.
    #[test]
    fn a_cisc_buffer_fills_by_the_cisc_records_size() {
        let mut t = CommTrace::default();
        t.set_form(RecordForm::Cisc);
        let blk = start_block(0x1234, DIR_BOTH, 0x124, 60, 0);
        t.start(&fake_command(START, &blk, &[], MAC_DATA), &mut Notes::default());
        let rx = ipv4(OURS, HOST, [10, 94, 0, 1], [10, 94, 0, 2], 1, 28);
        for i in 0..5 {
            t.received(&rx, i);
        }
        let up = t.take_up(10);
        assert_eq!(up.len(), 1, "four records filled the buffer; the fifth started the next");
        assert_eq!(records_of(&up[0]).1.len(), 4 * 73);
    }

    /// The record's form is the machine's: a snapshot does not carry it, and a trace restored
    /// makes the RISC system's record until the machine says otherwise.
    #[test]
    fn the_record_form_is_not_saved() {
        let mut t = started(DIR_BOTH, 0, 100);
        t.set_form(RecordForm::Cisc);
        let mut w = StWriter::new();
        t.put(&mut w);
        let bytes = w.into_bytes();
        let mut r = solstice_formats::state::Reader::new(&bytes, "test");
        let back = CommTrace::get(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(back.form(), RecordForm::Risc);
        assert!(back.running());
    }

    #[test]
    fn a_frame_longer_than_the_limit_keeps_its_first_bytes_and_says_its_length() {
        let mut t = started(DIR_BOTH, 0, 100);
        let f = ipv4(HOST, OURS, [10, 94, 0, 2], [10, 94, 0, 1], 1, 1428);
        t.sent(&f, 0);
        t.flush(WHY_STOPPED, 0);
        let (_, data) = records_of(&t.take_up(0)[0]);
        assert_eq!(data.len(), 100 + RECORD_OVERHEAD);
        assert_eq!(&data[3..103], &f[..100]);
        assert_eq!(&data[103..105], &1442u16.to_be_bytes());
    }

    #[test]
    fn a_full_buffer_goes_up_before_the_record_that_does_not_fit() {
        // 0x100 bytes (0xfe rounded up): three 75-byte records fit, the fourth does not.
        let mut t = started(DIR_BOTH, 0xfe, 60);
        let rx = ipv4(OURS, HOST, [10, 94, 0, 1], [10, 94, 0, 2], 1, 28);
        for i in 0..4 {
            t.received(&rx, i);
        }
        let up = t.take_up(10);
        assert_eq!(up.len(), 1, "three records filled the buffer; the fourth started the next");
        let (block, data) = records_of(&up[0]);
        assert_eq!(&block[0x0e..0x10], &WHY_FULL.to_be_bytes());
        assert_eq!(data.len(), 3 * 75);
        assert_eq!(&data[150..153], &[0, 3, CODE_RECEIVED]);
    }

    #[test]
    fn a_piece_of_the_largest_size_composes_to_a_message_short_of_a_page() {
        use crate::control::AUTOSEND_HEADER_LEN;
        let data_record = (UP_BYTES_MAX.value() + 4 + 7) & !7;
        assert_eq!(AUTOSEND_HEADER_LEN + ((TRACE_DATA_LEN + 4 + 7) & !7) + data_record, UP_MESSAGE_MAX);
        // One more byte of records rounds up to a message of the whole page.
        let over = (UP_BYTES_MAX.value() + 5 + 7) & !7;
        assert_eq!(UP_MESSAGE_MAX - data_record + over, solstice_bus::iommu::PAGE_LEN);
    }

    /// The frames of the Ethernet smoke check's trace step, as the port sees them after
    /// STRCMNTRC: echo requests received and their replies sent (98 bytes), the system's
    /// broadcasts sent as Ethernet II and SNAP (92/100, 249/257, 237/245 bytes).  The 37th
    /// does not fit; the 36 before it are 4040 bytes of records, more than one upward message
    /// may carry.
    const SMOKE_FRAMES: [(bool, usize); 38] = [
        (false, 98), (true, 98), (false, 98), (true, 98), (true, 249), (true, 257), (true, 92), (true, 100),
        (true, 92), (true, 100), (false, 98), (true, 98), (false, 98), (true, 98), (true, 92), (true, 100),
        (true, 92), (true, 100), (false, 98), (true, 98), (true, 92), (true, 100), (true, 92), (true, 100),
        (false, 98), (true, 98), (true, 92), (true, 100), (true, 237), (true, 245), (false, 98), (true, 98),
        (true, 92), (true, 100), (true, 92), (true, 100), (true, 92), (true, 100),
    ];

    #[test]
    fn the_smoke_checks_trace_goes_up_in_messages_short_of_a_page() {
        // STRCMNTRC on the Ethernet line: both directions, a 0x102c-byte buffer, 100 bytes of
        // a frame.
        let mut t = started(DIR_BOTH, 0x102c, 100);
        let mut up = Vec::new();
        for (i, &(sent, len)) in SMOKE_FRAMES.iter().enumerate() {
            let step = i as u64 * 1_000;
            let (to, from) = if sent { (HOST, OURS) } else { (OURS, HOST) };
            let f = ipv4(to, from, [10, 82, 0, 2], [10, 82, 0, 1], 1, len - 14);
            assert_eq!(f.len(), len);
            if sent {
                t.sent(&f, step);
            } else {
                t.received(&f, step);
            }
            up.extend(t.take_up(step));
        }
        let blk = stop_block(0x1234);
        t.stop_answer(&fake_command(STOP, &blk, &[], MAC_DATA)).expect("stops");
        up.extend(t.take_up(u64::MAX));
        assert!(up.len() >= 2, "a full buffer went up before the stop: {}", up.len());
        let mut seq = 1u16;
        for r in &up {
            assert!(
                r.buffer.len() <= UP_MESSAGE_MAX,
                "a 0x4101 of {:#x} bytes: the system takes no message of the whole page",
                r.buffer.len()
            );
            assert_eq!(u16::from_be_bytes([r.msgdata[1], r.msgdata[2]]) as usize, r.buffer.len());
            // Whole records, in sequence, each ending in its own length.
            let (_, data) = records_of(r);
            let mut at = 0;
            while at < data.len() {
                assert_eq!(u16::from_be_bytes([data[at], data[at + 1]]), seq);
                let need = SMOKE_FRAMES[seq as usize - 1].1.clamp(FRAME_MIN.value(), 100) + RECORD_OVERHEAD;
                assert_eq!(u16::from_be_bytes([data[at + need - 2], data[at + need - 1]]) as usize, need);
                at += need;
                seq += 1;
            }
            assert_eq!(at, data.len());
        }
        assert_eq!(seq as usize, SMOKE_FRAMES.len() + 1, "every frame recorded once");
    }

    #[test]
    fn the_direction_keeps_one_side() {
        let mut t = started(DIR_RECEIVED, 0, 0);
        let f = ipv4(HOST, OURS, [10, 94, 0, 2], [10, 94, 0, 1], 1, 28);
        t.sent(&f, 0);
        assert_eq!(t.records, 0, "a trace of frames received keeps no frame sent");
        t.received(&f, 0);
        assert_eq!(t.records, 1);
        let mut t = started(DIR_SENT, 0, 0);
        t.received(&f, 0);
        t.sent(&f, 0);
        assert_eq!(t.records, 1);
    }

    #[test]
    fn the_filters_look_at_the_far_end() {
        let out = ipv4(HOST, OURS, [10, 94, 0, 2], [10, 94, 0, 1], 6, 40);
        let inb = ipv4(OURS, HOST, [10, 94, 0, 1], [10, 94, 0, 2], 17, 40);
        assert!(Filter::Mac(HOST).takes(&out, true) && Filter::Mac(HOST).takes(&inb, false));
        assert!(!Filter::Mac(OURS).takes(&out, true));
        let ip = Filter::Ip { addr: 0x0a5e_0001, mask: 0xffff_ffff };
        assert!(ip.takes(&out, true) && ip.takes(&inb, false));
        assert!(!ip.takes(&inb, true), "a datagram sent is kept for its destination");
        assert!(Filter::Protocol(6).takes(&out, true) && !Filter::Protocol(6).takes(&inb, false));
        // 802.3: a TEST from the host's SAP 04 to the port's SAP 04.
        let mut llc = OURS.to_vec();
        llc.extend_from_slice(&HOST);
        llc.extend_from_slice(&[0x00, 0x03, 0x04, 0x05, 0xf3]);
        let ctl = Filter::Controller { mac: HOST, remote_sap: 0x04, local_sap: 0x04 };
        assert!(ctl.takes(&llc, false));
        assert!(Filter::RemoteSap(0x04).takes(&llc, false), "the SSAP of a frame received, its response bit off");
        assert!(!Filter::LocalSap(0x04).takes(&inb, false), "an Ethernet-II frame has no SAPs");
        assert_eq!(
            Filter::parse(&[0, 8, 0, 6, 10, 94, 0, 0, 255, 255, 0, 0]),
            Ok(Filter::Ip { addr: 0x0a5e_0000, mask: 0xffff_0000 })
        );
        assert!(Filter::parse(&[0, 1, 0, 7, 0]).is_err());
    }

    #[test]
    fn a_filtered_start_reads_its_filter_from_data_out() {
        let mut t = CommTrace::default();
        let blk = start_block(1, DIR_BOTH, 0, 0, 10);
        let filter = [0, 6, 0, 2, 2, 0, 0x0a, 0x5e, 0, 1];
        let out = t.start(&fake_command(START, &blk, &filter, MAC_DATA), &mut Notes::default());
        assert!(matches!(out, Outcome::CompleteWith { .. }), "{out:?}");
        t.sent(&ipv4(OURS, HOST, [0; 4], [0; 4], 1, 28), 0);
        assert_eq!(t.records, 0);
        t.sent(&ipv4(HOST, OURS, [0; 4], [0; 4], 1, 28), 0);
        assert_eq!(t.records, 1);
    }

    /// The refusal `r`'s status and blob token.
    fn refused(r: Refusal, code: u16) -> (u32, u16) {
        let Reply::Blob(b) = r.reply else { panic!("{r:?}") };
        assert_eq!(&b[..8], &response_blob(code, [0, 0, 0])[..8], "{r:?}");
        assert_eq!(&b[0x0a..], &[0; 6], "{r:?}");
        (r.status, u16::from_be_bytes([b[8], b[9]]))
    }

    #[test]
    fn what_the_mac_layer_refuses_is_answered_with_its_status_and_the_token() {
        let mut t = started(DIR_BOTH, 0, 0);
        let notes = &mut Notes::default();
        // A second start: 0x33001464, the second start's token; the first trace runs on.
        let again = start_block(2, DIR_BOTH, 0, 0, 0);
        let r = t.try_start(&fake_command(START, &again, &[], MAC_DATA), notes).unwrap_err();
        assert_eq!(refused(r, START), (REFUSED_RUNNING, 2));
        assert!(t.running());
        // A stop naming another token: 0x33001450, that token; the trace runs on, nothing up.
        let other = stop_block(0x9999);
        let r = t.stop_answer(&fake_command(STOP, &other, &[], MAC_DATA)).unwrap_err();
        assert_eq!(refused(r, STOP), (REFUSED_NOT_RUNNING, 0x9999));
        assert!(t.running() && t.unsent() == 0);
        // The start's other refusals, each with its token and no trace started.
        let mut t = CommTrace::default();
        let small = start_block(3, DIR_BOTH, 0x40, 0x80, 0);
        let mut plus8 = start_block(4, DIR_BOTH, 0, 0, 0);
        plus8[8] = 1;
        let mut plus6 = start_block(5, DIR_BOTH, 0, 0, 0);
        plus6[7] = 2;
        let long = start_block(6, DIR_BOTH, 0, 0, 0x10);
        let filtered = start_block(7, DIR_BOTH, 0, 0, 5);
        let cases: [(&[u8], &[u8], u32, u16); 8] = [
            (&small, &[], REFUSED_LIMIT, 3),
            (&plus8, &[], REFUSED_BLOCK, 4),
            (&plus6, &[], REFUSED_BLOCK, 5),
            (&long, &[0; 0x10], REFUSED_FILTER_LONG, 6),
            (&filtered, &[0, 1, 0, 9, 0], REFUSED_FILTER_KIND, 7),
            (&filtered, &[0, 2, 0, 3, 0], REFUSED_FILTER_SHORT, 7),
            (&filtered, &[0, 1, 0, 2, 0], REFUSED_FILTER_LENGTH, 7),
            (&small[..0x16], &[], REFUSED_LENGTH, 3),
        ];
        for (blk, data, status, token) in cases {
            let r = t.try_start(&fake_command(START, blk, data, MAC_DATA), notes).unwrap_err();
            assert_eq!(refused(r, START), (status, token), "{blk:02x?} {data:02x?}");
            assert!(!t.running());
        }
        // A stop with no trace running.
        let r = t.stop_answer(&fake_command(STOP, &stop_block(3), &[], MAC_DATA)).unwrap_err();
        assert_eq!(refused(r, STOP), (REFUSED_NOT_RUNNING, 3));
    }

    #[test]
    fn a_trace_on_a_connection_that_closes_ends() {
        let mut t = started(DIR_BOTH, 0, 0);
        t.connection_closed(2, &mut Notes::default());
        assert!(!t.running());
    }
}
