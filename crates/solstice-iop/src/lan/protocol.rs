//! What the port's layers and the host share on every connection: the `0x4d1a` status and
//! its codes, the op-end's reply blob ([`response_blob`]) and how a refusal is answered
//! ([`LanIoa::refuse`]), the records the port sends up ([`up_record`], [`up_request`]), the
//! task layers' protocol and layer numbers, and [`declarations`], every value the port asserts.

use super::*;

/// The IOP's status to the host, on a task layer's connections:
/// `+0 len, +2 0x4d1a, +6 u16 type, +8 u32 tag, +0x0c u32 code, +0x10 u32 extra,
/// +0x14 flag`.
pub const STATUS_COMMAND: Declared<u16> = Declared::new(
    0x4d1a,
    "required — the command halfword of the IOP's status to the host on a task layer's connections",
);
pub const STATUS_BLOCK_LEN: Declared<u16> = Declared::new(
    0x18,
    "required — the MAC layer's 0x4d1a status block is 0x18 bytes, its first halfword",
);
/// The LLC layer's status block is longer: `+0x14 u16 flag, +0x16 6-byte address`
/// (always zero from the LLC layer).
pub const LLC_STATUS_BLOCK_LEN: Declared<u16> = Declared::new(
    0x1c,
    "required — the LLC layer's 0x4d1a status block is 0x1c bytes; +0x14 flag and +0x16 address are zero",
);
/// Type 5: the port's state.  The system's LAN data link reads the code at
/// `+0x0c` against the values its line expects (0 among them).
pub const PORT_STATUS_TYPE: Declared<u16> = Declared::new(
    5,
    "required — status type 5, the port's state; the system's LAN data link reads the code at +0x0c",
);
/// The code that says the port is operational, on the LLC layer's data
/// connection.  The system answers it by opening the MAC layer's data connection.
pub const PORT_STATUS_OPERATIONAL: Declared<u32> = Declared::new(
    0x1200_2000,
    "required — the port-operational code the system accepts on the LLC layer's connections; it answers by opening the MAC layer's data connection",
);
/// The code that says the MAC layer is operational, on the MAC layer's data
/// connection -- the one the system accepts there (0x12002000/0x12002001 are the
/// LLC connection's).
pub const MAC_STATUS_OPERATIONAL: Declared<u32> = Declared::new(
    0x1200_1000,
    "required — the MAC-operational code, the one the system accepts on the MAC layer's connections",
);
/// The other code the system accepts on the LLC layer's data connection (its
/// meaning is not known).  The port does not send it.
pub const PORT_STATUS_OTHER: Declared<u32> = Declared::new(
    0x1200_2001,
    "declared — the other code the system accepts on the LLC layer's data connection; meaning not known, not sent",
);
/// How long after the data connection opens the port reports it operational,
/// in guest steps: after the open's own op-end.
pub const PORT_UP_DELAY: Declared<u64> = Declared::new(
    50_000,
    "declared — guest steps from a layer's connection opening to its operational status; after the open's own op-end",
);

/// The bits a response block sets over its command at `+0x0a` (`0xcc0d` for `0x0c0d`,
/// `0xc442` for `0x0442`).
pub const RESPONSE_CODE_BITS: Declared<u16> = Declared::new(
    0xc000,
    "required — a response block names its command with 0xc000 set at +0x0a (0xcc0d for 0x0c0d, 0xc442 for 0x0442); the system drops an answer without it",
);

/// The head of a trace line that says the port lost, dropped or refused something (a frame, a
/// datagram, an ARP entry, a SAP it was named, the trace's data): the run's log volume
/// (the chassis's `[log] lan_trace`) prints every such line whatever its level, and holds
/// back only the per-event lines of what went as it should.  A halt is not a trace line.
pub const FAILED: &str = "LAN| ! ";

/// The halt for a command whose answer the host offered too little DATA-IN for: the port
/// answers whole or not at all (a record cut short is a wrong answer), and changes nothing.
pub fn short_data_in(what: &str, room: usize, need: usize, cmd: &Command<'_>) -> Outcome {
    Outcome::Halt(format!(
        "LAN| {what}: the host offers {room:#x} bytes of DATA-IN for the {need:#x}-byte answer: {}",
        cmd.dump()
    ))
}

/// The op-end's reply blob for a port command the IOP answers with a response
/// block `{+0 u32 status, +4 u32 0, +8 u16 0, +0x0a u16 command | 0xc000, +0x0c u16 a,
/// +0x0e u16 b, +0x10 u16 c}`: the host sees the block's `+4` onward as the blob's `+0`
/// (the status goes as the op-end's status), so the blob is `{+0 u32 0, +4 u16 0, +6 u16
/// the reply code, +8 a, +0x0a b, +0x0c c, +0x0e 0}`.  The system reads the SAP count at
/// blob `+0x0a`, the block's `+0x0e`; the block's `+0x10` riding at `+0x0c` extends the
/// mapping by one halfword, and is only ever 0 here.
pub fn response_blob(command: u16, fields: [u16; 3]) -> [u8; REPLY_BLOB_LEN] {
    let mut b = [0u8; REPLY_BLOB_LEN];
    b[0x06..0x08].copy_from_slice(&(command | RESPONSE_CODE_BITS.value()).to_be_bytes());
    for (i, f) in fields.iter().enumerate() {
        b[0x08 + 2 * i..0x0a + 2 * i].copy_from_slice(&f.to_be_bytes());
    }
    b
}

/// The op-end status of an answered port command: the clean completion, 0 (as a
/// storage command's).
pub const STATUS_PORT_CLEAN: Declared<u32> = Declared::new(
    0,
    "required — an answered port command completes with 0, as a storage command does; any other status fails the line",
);

pub(super) fn fmt_ip(a: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3])
}

/// A MAC address as `02:00:35:27:23:01`.
pub(super) fn fmt_mac(m: &[u8]) -> String {
    m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// Bytes as unbroken lower-case hex.
pub(super) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Every value this controller asserts rather than derives, with its source.
pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    let mut d = vec![
        ("LAN_STATUS_COMMAND", format!("{:#06x}", STATUS_COMMAND.value()), STATUS_COMMAND.source),
        ("LAN_STATUS_BLOCK_LEN", format!("{:#06x}", STATUS_BLOCK_LEN.value()), STATUS_BLOCK_LEN.source),
        ("LAN_LLC_STATUS_BLOCK_LEN", format!("{:#06x}", LLC_STATUS_BLOCK_LEN.value()), LLC_STATUS_BLOCK_LEN.source),
        ("LAN_SAP_NOT_OPEN", format!("{:#010x}", SAP_NOT_OPEN.value()), SAP_NOT_OPEN.source),
        ("LAN_PORT_STATUS_TYPE", format!("{}", PORT_STATUS_TYPE.value()), PORT_STATUS_TYPE.source),
        (
            "LAN_PORT_STATUS_OPERATIONAL",
            format!("{:#010x}", PORT_STATUS_OPERATIONAL.value()),
            PORT_STATUS_OPERATIONAL.source,
        ),
        (
            "LAN_MAC_STATUS_OPERATIONAL",
            format!("{:#010x}", MAC_STATUS_OPERATIONAL.value()),
            MAC_STATUS_OPERATIONAL.source,
        ),
        ("LAN_PORT_STATUS_OTHER", format!("{:#010x}", PORT_STATUS_OTHER.value()), PORT_STATUS_OTHER.source),
        ("LAN_PORT_UP_DELAY", format!("{}", PORT_UP_DELAY.value()), PORT_UP_DELAY.source),
        ("LAN_STATUS_PORT_CLEAN", format!("{:#010x}", STATUS_PORT_CLEAN.value()), STATUS_PORT_CLEAN.source),
        ("LAN_SAP_BATCH_MAX", format!("{}", SAP_BATCH_MAX.value()), SAP_BATCH_MAX.source),
        ("LAN_SAP_HANDLE_PREFIX", format!("{:#010x}", SAP_HANDLE_PREFIX.value()), SAP_HANDLE_PREFIX.source),
        ("LAN_RESPONSE_CODE_BITS", format!("{:#06x}", RESPONSE_CODE_BITS.value()), RESPONSE_CODE_BITS.source),
        ("LAN_STATS_PORT_RECORD_LEN", format!("{:#x}", STATS_PORT_RECORD_LEN.value()), STATS_PORT_RECORD_LEN.source),
        ("LAN_STATS_PORT_RECORD_TAG", format!("{:#06x}", STATS_PORT_RECORD_TAG.value()), STATS_PORT_RECORD_TAG.source),
        ("LAN_STATS_SAP_RECORD_LEN", format!("{:#x}", STATS_SAP_RECORD_LEN.value()), STATS_SAP_RECORD_LEN.source),
        ("LAN_STATS_SAP_RECORD_TAG", format!("{:#06x}", STATS_SAP_RECORD_TAG.value()), STATS_SAP_RECORD_TAG.source),
        ("LAN_STATS_MAC_LEN", format!("{:#x}", STATS_MAC_LEN.value()), STATS_MAC_LEN.source),
        ("LAN_STATS_MAC_AREA_LEN", format!("{:#x}", STATS_MAC_AREA_LEN.value()), STATS_MAC_AREA_LEN.source),
        ("LAN_MAC_CONFIG_LEN", format!("{:#x}", MAC_CONFIG_LEN.value()), MAC_CONFIG_LEN.source),
        ("LAN_MAC_CONFIG_TAIL", format!("{:#06x}", MAC_CONFIG_TAIL.value()), MAC_CONFIG_TAIL.source),
        ("LAN_DEFAULT_MAC", fmt_mac(&DEFAULT_MAC.value()), DEFAULT_MAC.source),
        ("LAN_INTERFACE_MAX", format!("{}", INTERFACE_MAX.value()), INTERFACE_MAX.source),
        ("LAN_IP_RECEIVED", format!("{:#06x}", IP_RECEIVED.value()), IP_RECEIVED.source),
        ("LAN_IP_RECEIVED_LEN", format!("{:#x}", IP_RECEIVED_LEN.value()), IP_RECEIVED_LEN.source),
        ("LAN_ARP_QUEUE_MAX", format!("{}", ARP_QUEUE_MAX.value()), ARP_QUEUE_MAX.source),
        ("LAN_ARP_CACHE_MAX", format!("{}", ARP_CACHE_MAX.value()), ARP_CACHE_MAX.source),
        ("LAN_ARP_TIMER_TICK", format!("{}", ARP_TIMER_TICK.value()), ARP_TIMER_TICK.source),
        ("LAN_ARP_IDLE_UNIT", format!("{}", ARP_IDLE_UNIT.value()), ARP_IDLE_UNIT.source),
        ("LAN_ARP_IDLE_DEFAULT", format!("{}", ARP_IDLE_DEFAULT.value()), ARP_IDLE_DEFAULT.source),
        ("LAN_ARP_DELETE_DEFAULT", format!("{}", ARP_DELETE_DEFAULT.value()), ARP_DELETE_DEFAULT.source),
        ("LAN_ARP_INTERVAL_DEFAULT", format!("{}", ARP_INTERVAL_DEFAULT.value()), ARP_INTERVAL_DEFAULT.source),
        ("LAN_ARP_RETRIES_DEFAULT", format!("{}", ARP_RETRIES_DEFAULT.value()), ARP_RETRIES_DEFAULT.source),
        (
            "LAN_ARP_CACHE_UNRESOLVED",
            format!("{:#010x}", ARP_CACHE_UNRESOLVED.value()),
            ARP_CACHE_UNRESOLVED.source,
        ),
        ("LAN_ARP_CACHE_NOT_OURS", format!("{:#010x}", ARP_CACHE_NOT_OURS.value()), ARP_CACHE_NOT_OURS.source),
        ("LAN_ARP_CACHE_ASSIST_OFF", format!("{:#010x}", ARP_CACHE_ASSIST_OFF.value()), ARP_CACHE_ASSIST_OFF.source),
        ("LAN_IP_ASSIST_OFF", format!("{:#010x}", IP_ASSIST_OFF.value()), IP_ASSIST_OFF.source),
        ("LAN_PARAM_UNKNOWN", format!("{:#010x}", PARAM_UNKNOWN.value()), PARAM_UNKNOWN.source),
        ("LAN_PARAM_NO_ROOM", format!("{:#010x}", PARAM_NO_ROOM.value()), PARAM_NO_ROOM.source),
        ("LAN_SNAP_HEADER", fmt_mac(&SNAP_HEADER.value()), SNAP_HEADER.source),
        ("LAN_ARP_HARDWARE_SNAP", format!("{}", ARP_HARDWARE_SNAP.value()), ARP_HARDWARE_SNAP.source),
        ("LAN_MIB_NO_SUCH_NAME", format!("{:#010x}", MIB_NO_SUCH_NAME.value()), MIB_NO_SUCH_NAME.source),
        ("LAN_PARAM_BAD_LENGTH", format!("{:#010x}", PARAM_BAD_LENGTH.value()), PARAM_BAD_LENGTH.source),
        ("LAN_PARAM_LIST_FULL", format!("{:#010x}", PARAM_LIST_FULL.value()), PARAM_LIST_FULL.source),
        ("LAN_PARAM_LISTED", format!("{:#010x}", PARAM_LISTED.value()), PARAM_LISTED.source),
        ("LAN_PARAM_NOT_LISTED", format!("{:#010x}", PARAM_NOT_LISTED.value()), PARAM_NOT_LISTED.source),
        ("LAN_PARAM_BAD_VALUE", format!("{:#010x}", PARAM_BAD_VALUE.value()), PARAM_BAD_VALUE.source),
        ("LAN_PARAM_NO_INTERFACE", format!("{:#010x}", PARAM_NO_INTERFACE.value()), PARAM_NO_INTERFACE.source),
        ("LAN_STATS_REFUSED_PORT_VALUE", format!("{:#010x}", STATS_REFUSED_PORT_VALUE.value()), STATS_REFUSED_PORT_VALUE.source),
        ("LAN_STATS_REFUSED_NO_STATION", format!("{:#010x}", STATS_REFUSED_NO_STATION.value()), STATS_REFUSED_NO_STATION.source),
        ("LAN_STATS_REFUSED_TYPE", format!("{:#010x}", STATS_REFUSED_TYPE.value()), STATS_REFUSED_TYPE.source),
        ("LAN_STATS_REFUSED_FLAG", format!("{:#010x}", STATS_REFUSED_FLAG.value()), STATS_REFUSED_FLAG.source),
        ("LAN_STATS_REFUSED_MAC_TYPE", format!("{:#010x}", STATS_REFUSED_MAC_TYPE.value()), STATS_REFUSED_MAC_TYPE.source),
        ("LAN_STATS_REFUSED_MAC_FLAG", format!("{:#010x}", STATS_REFUSED_MAC_FLAG.value()), STATS_REFUSED_MAC_FLAG.source),
        ("LAN_UNIT_DATA_RECEIVED", format!("{:#06x}", UNIT_DATA_RECEIVED.value()), UNIT_DATA_RECEIVED.source),
        (
            "LAN_UNIT_DATA_RECEIVED_LEN",
            format!("{:#x}", UNIT_DATA_RECEIVED_LEN.value()),
            UNIT_DATA_RECEIVED_LEN.source,
        ),
        ("LAN_REFERENCE_RATE", format!("{}", REFERENCE_RATE.value()), REFERENCE_RATE.source),
        ("LAN_WIRE_POLL", format!("{}", WIRE_POLL.value()), WIRE_POLL.source),
        ("LAN_WIRE_POLL_ACTIVE", format!("{}", WIRE_POLL_ACTIVE.value()), WIRE_POLL_ACTIVE.source),
        ("LAN_WIRE_ACTIVE_GRACE", format!("{}", WIRE_ACTIVE_GRACE.value()), WIRE_ACTIVE_GRACE.source),
        ("LAN_WIRE_BURST", format!("{}", WIRE_BURST.value()), WIRE_BURST.source),
        ("LAN_WIRE_BURST_DEEP", format!("{}", WIRE_BURST_DEEP.value()), WIRE_BURST_DEEP.source),
        ("LAN_WIRE_BACKLOG_MAX", format!("{}", WIRE_BACKLOG_MAX.value()), WIRE_BACKLOG_MAX.source),
        ("LAN_WIRE_QUEUE_MAX", format!("{}", WIRE_QUEUE_MAX.value()), WIRE_QUEUE_MAX.source),
        ("LAN_REPLY_AREA_DESC", format!("{:#06x}", REPLY_AREA_DESC.value()), REPLY_AREA_DESC.source),
    ];
    d.extend(trace::declarations());
    d.extend(ipx::declarations());
    d.extend(link::declarations());
    d.extend(stations::declarations());
    d.extend(config::declarations());
    d.extend(counters::declarations());
    d
}

/// An IOP-originated record for the host on connection `conn`: `block` and `data` composed into
/// an auto-send buffer (`compose_autosend`), the message naming its length and type.  Every
/// record the port sends up is one: a frame (`0x4d11`), a datagram (`0x4720`), a status
/// (`0x4d1a`), trace data (`0x4101`).
pub fn up_record(block: &[u8], data: &[u8], conn: u32, why: String) -> InboundRecord {
    let buffer = compose_autosend(block, data);
    let mut m = vec![0u8; msgdata::LEN];
    m[msgdata::MLEN..msgdata::MLEN + 2].copy_from_slice(&(buffer.len() as u16).to_be_bytes());
    m[msgdata::TYPE] = RECORD_TYPE.value();
    InboundRecord { class: RECORD_CLASS.value(), mtype: RECORD_TYPE.value(), msgdata: m, buffer, spill: Vec::new(), conn, why, from_unit: None, answer: None }
}

/// A request for the host on `conn` that the system answers with data (the IOP's transport:
/// its buffer names where the answer goes): an [`up_record`] whose buffer ends with a
/// reply-area descriptor `{u16 0x4800, u16 reply_len, u32 0}`; the bus points the header and
/// the descriptor at storage for the answer ([`solstice_bus::ioa::Answer`]) and hands the
/// answer back through `Ioa::inbound_taken`.
pub fn up_request(block: &[u8], data: &[u8], conn: u32, why: String, reply_len: Option<u16>) -> InboundRecord {
    let mut r = up_record(block, data, conn, why);
    let Some(reply_len) = reply_len else {
        r.answer = Some(solstice_bus::ioa::Answer { reply_desc_at: None });
        return r;
    };
    let at = r.buffer.len();
    r.buffer.extend_from_slice(&REPLY_AREA_DESC.value().to_be_bytes());
    r.buffer.extend_from_slice(&reply_len.to_be_bytes());
    r.buffer.extend_from_slice(&[0; 4]);
    r.msgdata[msgdata::MLEN..msgdata::MLEN + 2].copy_from_slice(&(r.buffer.len() as u16).to_be_bytes());
    r.answer = Some(solstice_bus::ioa::Answer { reply_desc_at: Some(at) });
    r
}

/// The descriptor type of a reply area in an IOP request's buffer.
pub const REPLY_AREA_DESC: Declared<u16> = Declared::new(
    0x4800,
    "required — an IOP-originated request names its reply area with a {0x4800, u16 length, u32 I/O address} descriptor, which the host fills",
);

/// The block an [`up_record`]'s buffer carries: its first halfword is its length.
pub fn up_block(r: &InboundRecord) -> &[u8] {
    let at = AUTOSEND_BLOCK_AT;
    let len = r.buffer.get(at..at + 2).map_or(0, |h| u16::from_be_bytes([h[0], h[1]]) as usize);
    r.buffer.get(at..at + len).unwrap_or(&[])
}

/// A `0x4d1a` status block of `len` bytes.
pub fn status_block(len: u16, kind: u16, code: u32) -> Vec<u8> {
    let mut b = vec![0u8; len as usize];
    b[0x00..0x02].copy_from_slice(&len.to_be_bytes());
    b[0x02..0x04].copy_from_slice(&STATUS_COMMAND.value().to_be_bytes());
    b[0x06..0x08].copy_from_slice(&kind.to_be_bytes());
    b[0x0c..0x10].copy_from_slice(&code.to_be_bytes());
    b
}

/// The protocol an Ethernet port's layers are activated for (Activate DATA-OUT
/// `+0x0c`, 9 on both layers).
pub const PROTOCOL_ETHERNET: u8 = 9;
/// The task layers (Activate DATA-OUT `+0x0d`).
pub const LAYER_MAC: u8 = 4;
pub const LAYER_LLC: u8 = 1;
/// The open pair of a layer's function connection (the same on both layers).
pub const FUNCTION_PAIR: ServiceSelector = ServiceSelector::new(0x0001, 0x0001);

impl LanIoa {
    /// A command the port refuses: a refused command ends with its response block
    /// `{status, 0, 0, code | 0xc000, ...}` as an answered one does, so the op-end carries
    /// `status` and `reply` -- the block's `+4` onward, whose fields each command's refusal
    /// sets (the callers say which).  Nothing else happens: a refusal changes nothing, or the
    /// caller has made the port's state match.  A trace line (a [`FAILED`] one) says what
    /// was refused and why.
    pub(crate) fn refuse(&mut self, cmd: &Command<'_>, status: u32, reply: Reply, why: impl std::fmt::Display) -> Outcome {
        self.notes.push(format!("{FAILED}step {} {:#06x} refused {status:#010x}: {why}", cmd.step, cmd.code));
        Outcome::CompleteWith { status, reply }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_response_blob_is_the_response_block_from_its_plus_4() {
        // Response {status, 0, 0, cc0d, 0, count}: +4..+0x10 is the blob's +0..+0x0c, so
        // the count lands at blob +0x0a, where the system reads it.
        assert_eq!(response_blob(OPEN_SAPS, [0, 5, 0]), [0, 0, 0, 0, 0, 0, 0xcc, 0x0d, 0, 0, 0, 5, 0, 0, 0, 0]);
        assert_eq!(
            response_blob(STATISTICS, [0x14, 0xbeef, 0]),
            [0, 0, 0, 0, 0, 0, 0xc4, 0x42, 0, 0x14, 0xbe, 0xef, 0, 0, 0, 0]
        );
    }

    #[test]
    fn every_declaration_carries_a_source() {
        let d = declarations();
        assert!(d.len() >= 24);
        for (name, value, source) in d {
            assert!(!value.is_empty(), "{name} renders no value");
            assert!(
                source.starts_with("declared") || source.starts_with("required") || source.starts_with("unjustified"),
                "{name}'s source does not say what kind of claim it is: {source}"
            );
        }
    }
}
