//! Statistics (`0x0442`) and the task layers' MIBs: get and get-next (`0x0730`/`0x0731`) and
//! set (`0x0732`).

use super::*;

/// `0x0442`: read (and optionally reset) statistics, on a layer's data connection.  Block,
/// exactly [`STATS_BLOCK_LEN`] bytes: `+6 u16 type, +8 u32 handle or value, +0x0c u16 a
/// token the answer echoes, +0x0e u8 reset (0/1: zero the counters once copied)`.
///
/// On the LLC layer's connection:
/// * type 5, the port (`+8` 0): one [`STATS_PORT_RECORD_LEN`] record `00000000 0000 000e
///   00000000 <u16 frames discarded> <u16 frames for a SAP not open> 00000000` (see
///   [`counters::PortStats`]);
/// * type 4, one SAP (`+8` its handle) and type 7, every open SAP: a
///   [`STATS_SAP_RECORD_LEN`] record each, `<u32 handle> <SAP> 00 0016`, then five u32
///   counters -- `+8` frames received, `+0x0c` frames sent, `+0x10` bytes received,
///   `+0x14` bytes sent (less the LLC header), `+0x18` frames discarded (see
///   [`counters::SapStats`]);
/// * type 2, one link station (`+8` its handle), and type 6, every open station: a
///   [`stations::STATS_STATION_RECORD_LEN`] record each ([`stations::statistics_record`],
///   [`counters::StationStats`]);
/// * 0x1000 / 0x1001, set the u16 threshold (the word's low halfword) / the u32 threshold the
///   records' counters start over at ([`counters::Thresholds`]), no data.
///
/// On the MAC layer's connection only type 5: [`STATS_MAC_LEN`] bytes, `00000000 0000 0052`
/// and the 0x52 bytes of the MAC statistics area
/// ([`counters::MacStats`]).
///
/// The reset flag zeroes the counters read once copied.  It completes with status 0 and the
/// reply blob of the response block `{status, 0, 0, 0xc442, u16 DATA-IN bytes, u16 token, u16
/// wrap count}` -- by the same mapping as `0x0c0d`'s ([`response_blob`]), `00000000 0000 c442
/// <bytes> <token> <wrap> 0000`: the wrap count the times the record's counters reached their
/// threshold and started over -- a single record's (types 5, 4, 2), then zeroed; 0 for every
/// SAP's or station's (theirs zeroed unreported); the MAC area's, never zeroed.  The system
/// reads neither the blob nor the wrap count: it hands the DATA-IN to performance collection
/// as it is (types 6 and 7 on the LLC layer's function connection and type 5 on the MAC
/// layer's, every collection interval, reset flag 0).
/// A threshold completes the same way with 0 bytes.  A form the port refuses ends with its
/// status and the blob `00000000 0000 c442 0000 <token> 0000 0000` ([`LanIoa::refuse`]): on
/// the LLC layer [`STATS_REFUSED_PORT_VALUE`] (type 5 naming a value), [`SAP_NOT_OPEN`] (type
/// 4, no SAP's handle), [`STATS_REFUSED_NO_STATION`] (type 2, no station's),
/// [`STATS_REFUSED_TYPE`] (a type it does not decode), [`STATS_REFUSED_FLAG`] (the reset flag
/// not 0 or 1); on the MAC layer [`STATS_REFUSED_MAC_TYPE`] (a type not 5) and
/// [`STATS_REFUSED_MAC_FLAG`] (the flag).  A block of another length the port halts on.
///
/// An answer larger than the DATA-IN the host offers halts too: the status for it is not
/// known (the system's own requests always offer room enough), so the port stops rather
/// than guess one.
pub const STATISTICS: u16 = 0x0442;
pub const STATS_BLOCK_LEN: usize = 0x0f;
pub const STATS_PORT: u16 = 5;
pub const STATS_SAP: u16 = 4;
pub const STATS_ALL_SAPS: u16 = 7;
pub const STATS_STATION: u16 = 2;
pub const STATS_ALL_STATIONS: u16 = 6;
pub const STATS_THRESHOLD_U16: u16 = 0x1000;
pub const STATS_THRESHOLD_U32: u16 = 0x1001;
pub const STATS_PORT_RECORD_LEN: Declared<usize> = Declared::new(
    0x14,
    "required — the LLC layer's port statistics record (0x0442 type 5) is 0x14 bytes, 0x000e at +6 and the discards at +0x0c",
);
pub const STATS_PORT_RECORD_TAG: Declared<u16> = Declared::new(
    0x000e,
    "required — the halfword at +6 of the port statistics record (0x0442 type 5 on the LLC layer); not decoded",
);
pub const STATS_SAP_RECORD_LEN: Declared<usize> = Declared::new(
    0x1c,
    "required — the SAP statistics record (0x0442 types 4 and 7) is 0x1c bytes: handle, SAP, 0, 0x0016, five u32 counters",
);
pub const STATS_SAP_RECORD_TAG: Declared<u16> = Declared::new(
    0x0016,
    "required — the halfword at +6 of the SAP statistics record (0x0442 types 4 and 7); not decoded",
);
pub const STATS_MAC_LEN: Declared<usize> = Declared::new(
    0x5a,
    "required — the MAC layer's 0x0442 answer is 0x5a bytes: an 8-byte header and the 0x52-byte MAC statistics area",
);
/// The length the MAC layer's statistics header gives at `+6`: the statistics area's.
pub const STATS_MAC_AREA_LEN: Declared<usize> = Declared::new(
    0x52,
    "required — +6 of the MAC layer's 0x0442 answer is the statistics area's length, 0x52, not the whole answer's",
);

/// The refusals of a `0x0442` form the port does not take (see [`STATISTICS`]).  The system's
/// performance collection sends only types 5, 6 and 7 with the reset flag 0.
pub const STATS_REFUSED_PORT_VALUE: Declared<u32> = Declared::new(
    0x3300_2a44,
    "declared — the port refuses 0x0442 type 5 whose +8 is not 0 with 0x33002a44; the system sends +8 = 0, so the status is never answered",
);
pub const STATS_REFUSED_NO_STATION: Declared<u32> = Declared::new(
    0x3300_2a4d,
    "declared — the port refuses 0x0442 type 2 naming no open link station with 0x33002a4d, the status for an unknown station handle; the system's performance collection sends types 5, 6 and 7, never type 2",
);
pub const STATS_REFUSED_TYPE: Declared<u32> = Declared::new(
    0x3300_2440,
    "declared — the port refuses a 0x0442 type the LLC layer does not decode with 0x33002440; the system sends only types the port decodes, so the status is never answered",
);
pub const STATS_REFUSED_FLAG: Declared<u32> = Declared::new(
    0x3300_2448,
    "declared — the port refuses a 0x0442 reset flag not 0 or 1 on the LLC layer with 0x33002448; the system sends 0, so the status is never answered",
);
pub const STATS_REFUSED_MAC_TYPE: Declared<u32> = Declared::new(
    0x3300_2aa4,
    "declared — the port refuses a 0x0442 type other than 5 on the MAC layer, and a block not 0x0f bytes, with 0x33002aa4; the system sends type 5 in a 0x0f-byte block, so the status is never answered",
);
pub const STATS_REFUSED_MAC_FLAG: Declared<u32> = Declared::new(
    0x3300_1448,
    "declared — the port refuses a 0x0442 reset flag not 0 or 1 on the MAC layer with 0x33001448; the system sends 0, so the status is never answered",
);

/// `0x0730` / `0x0731`: get / get-next values of a task layer's MIB.  Block `+4 u16`
/// DATA-OUT length, `+6 u16` count.  DATA-OUT: a 4-byte header, then `count` variables
/// `{u16 tree, u16 OID length, u16 correlator, OID (u32 sub-identifiers under mib-2)}`.
/// DATA-IN: the header echoed, then per variable the variable echoed, `u32 status`, and
/// `{u16 length, u8 flag, u8 type, value}` -- or 4 zero bytes when the status is not 0.
/// The LLC layer serves tree 1 (interface, IP, ICMP, TCP and UDP counters), the MAC
/// layer tree 0x12 (dot3 statistics).  The values are the port's counters
/// ([`counters::LlcMib`], [`counters::MacStats`]); the ones nothing on a virtual wire can
/// cause are 0.  ENDTCP reads 21 of them.  This port's get-next finds no successor; the
/// CISC 2617's walks its ARP cache's tables ([`mib_get_next_answer`]).  An answer longer
/// than the DATA-IN the host offers halts rather than being cut short: the status for it is
/// not known (the system's own requests offer room enough), so the port does not guess.
pub const MIB_GET: u16 = 0x0730;
pub const MIB_GET_NEXT: u16 = 0x0731;
/// A variable the MIB does not have.
pub const MIB_NO_SUCH_NAME: Declared<u32> = Declared::new(
    0x3300_5002,
    "declared — the status of a variable the layer's MIB does not have, followed by 4 zero bytes; the system skips such a variable",
);

/// A `0x0730` / `0x0731`'s answer: the DATA-OUT's header, then each variable's descriptor
/// echoed with its result -- status 0 and the value record `{u16 4, flag, type, u32 value}`
/// when `value` (given the tree and the OID under mib-2) has one, else
/// [`MIB_NO_SUCH_NAME`] and 4 zero bytes; a get-next answers no variable.  And the number of
/// variables; why not, for a list that does not hold together.  The RISC LAN IOP's and the
/// CISC 2617's MIB get both answer with it.
pub fn mib_get_answer(cmd: &Command<'_>, value: &dyn Fn(u16, &[u32]) -> Option<counters::MibValue>) -> Result<(Vec<u8>, usize), String> {
    let len = cmd.u16_at(4).unwrap_or(0) as usize;
    let count = cmd.u16_at(6).unwrap_or(0) as usize;
    if count == 0 || len < 4 || cmd.data_out.len() < len {
        return Err("MIB get block not as decoded".into());
    }
    let d = &cmd.data_out[..len];
    let mut out = d[..4].to_vec();
    let mut at = 4;
    for _ in 0..count {
        if at + 6 > d.len() {
            return Err("MIB get list runs short".into());
        }
        let tree = u16::from_be_bytes([d[at], d[at + 1]]);
        let ol = u16::from_be_bytes([d[at + 2], d[at + 3]]) as usize;
        if at + 6 + ol > d.len() || ol % 4 != 0 {
            return Err("MIB get variable runs short".into());
        }
        let oid: Vec<u32> = d[at + 6..at + 6 + ol].chunks(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect();
        out.extend_from_slice(&d[at..at + 6 + ol]);
        at += 6 + ol;
        // (flag, type, value): a Counter (1, 1) or an Integer (0, 2).
        match if cmd.code == MIB_GET_NEXT { None } else { value(tree, &oid) } {
            Some((flag, ty, v)) => {
                out.extend_from_slice(&0u32.to_be_bytes());
                out.extend_from_slice(&[0, 4, flag, ty]);
                out.extend_from_slice(&v.to_be_bytes());
            }
            None => {
                out.extend_from_slice(&MIB_NO_SUCH_NAME.value().to_be_bytes());
                out.extend_from_slice(&[0; 4]);
            }
        }
    }
    Ok((out, count))
}

/// A variable a get-next found: its OID (under mib-2), and its value as `(flag, type, bytes)`
/// -- `flag` 1 for an application type (Counter 1, Gauge 2, TimeTicks 3, IpAddress 0), 0 for
/// a universal one (Integer 2, OctetString 4), with `type` the ASN.1 tag number.
pub type MibNext = (Vec<u32>, (u8, u8, Vec<u8>));

/// A `0x0731`'s answer when the layer has successors to give: the DATA-OUT's header, then for
/// each variable the successor `next` finds (given the tree and the OID asked) -- the
/// descriptor with the successor's OID in place of the one asked (tree and correlator kept),
/// status 0 and `{u16 length, flag, type, value}` -- or, with none, the descriptor echoed,
/// [`MIB_NO_SUCH_NAME`] and 4 zero bytes, as [`mib_get_answer`] answers.  And the number of
/// variables.
pub fn mib_get_next_answer(cmd: &Command<'_>, next: &dyn Fn(u16, &[u32]) -> Option<MibNext>) -> Result<(Vec<u8>, usize), String> {
    let len = cmd.u16_at(4).unwrap_or(0) as usize;
    let count = cmd.u16_at(6).unwrap_or(0) as usize;
    if cmd.code != MIB_GET_NEXT || count == 0 || len < 4 || cmd.data_out.len() < len {
        return Err("MIB get-next block not as decoded".into());
    }
    let d = &cmd.data_out[..len];
    let mut out = d[..4].to_vec();
    let mut at = 4;
    for _ in 0..count {
        if at + 6 > d.len() {
            return Err("MIB get-next list runs short".into());
        }
        let tree = u16::from_be_bytes([d[at], d[at + 1]]);
        let ol = u16::from_be_bytes([d[at + 2], d[at + 3]]) as usize;
        if at + 6 + ol > d.len() || ol % 4 != 0 {
            return Err("MIB get-next variable runs short".into());
        }
        let oid: Vec<u32> = d[at + 6..at + 6 + ol].chunks(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect();
        match next(tree, &oid) {
            Some((found, (flag, ty, v))) => {
                out.extend_from_slice(&tree.to_be_bytes());
                out.extend_from_slice(&((found.len() * 4) as u16).to_be_bytes());
                out.extend_from_slice(&d[at + 4..at + 6]);
                for s in &found {
                    out.extend_from_slice(&s.to_be_bytes());
                }
                out.extend_from_slice(&0u32.to_be_bytes());
                out.extend_from_slice(&(v.len() as u16).to_be_bytes());
                out.extend_from_slice(&[flag, ty]);
                out.extend_from_slice(&v);
            }
            None => {
                out.extend_from_slice(&d[at..at + 6 + ol]);
                out.extend_from_slice(&MIB_NO_SUCH_NAME.value().to_be_bytes());
                out.extend_from_slice(&[0; 4]);
            }
        }
        at += 6 + ol;
    }
    Ok((out, count))
}

/// `0x0732`: set a value of a task layer's MIB (the LLC layer's SNMP variables, the MAC
/// layer's dot3 MIB).  STRTCP sends two on each layer's data connection: the
/// control variables of tree 0xffff, 8.8.8.0 = 2, then 7.7.7.1 = a number and 8.8.8.0 = 2.
/// Block `+4 u16` DATA-OUT length, `+6 u16` count.  DATA-OUT: a 4-byte header, then `count`
/// variables `{u16 tree, u16 OID length, u16 correlator, OID, u32 status, value record
/// {u16 length, u8 flag, u8 type, value}}`.  The port keeps no settable variables: the request
/// is echoed -- the header, each variable with status 0 and its value record -- as DATA-IN, with
/// the blob `{0xc732, the DATA-IN bytes, the variables done, 0}` both layers send.
pub const MIB_SET: u16 = 0x0732;

/// A `0x0732`'s answer ([`MIB_SET`]): the DATA-OUT's header, then each variable with status 0
/// and its value record, and the number of variables; why not, for a list that does not hold
/// together.  The RISC LAN IOP's and the CISC 2617's MIB set both answer with it.
pub fn mib_set_echo(cmd: &Command<'_>) -> Result<(Vec<u8>, usize), String> {
    let len = cmd.u16_at(4).unwrap_or(0) as usize;
    let count = cmd.u16_at(6).unwrap_or(0) as usize;
    if cmd.block_len() != Some(8) || count == 0 || len < 4 || cmd.data_out.len() < len {
        return Err("MIB set block not as decoded".into());
    }
    let d = &cmd.data_out[..len];
    let be16 = |o: usize| u16::from_be_bytes([d[o], d[o + 1]]) as usize;
    let mut out = d[..4].to_vec();
    let mut at = 4;
    for _ in 0..count {
        if at + 6 > d.len() {
            return Err("MIB set list runs short".into());
        }
        let ol = be16(at + 2);
        let status = at + 6 + ol;
        if ol % 4 != 0 || status + 8 > d.len() || status + 8 + be16(status + 4) > d.len() {
            return Err("MIB set variable runs short".into());
        }
        let end = status + 8 + be16(status + 4);
        out.extend_from_slice(&d[at..status]);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&d[status + 4..end]);
        at = end;
    }
    if at != d.len() {
        return Err(format!("MIB set: {:#x} bytes follow its {count} variables", d.len() - at));
    }
    Ok((out, count))
}

impl LanIoa {
    /// `0x0730` / `0x0731`.
    pub(super) fn mib_get(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>, layer: u8) -> Outcome {
        let (mac_stats, mib) = (&self.mac_stats, &self.mib);
        let value = |tree: u16, oid: &[u32]| -> Option<counters::MibValue> {
            if layer == LAYER_MAC && tree == 0x12 && oid.len() == 4 && oid[0] == 2 && oid[1] == 1 {
                mac_stats.dot3(oid[2], oid[3])
            } else if layer == LAYER_LLC && tree == 1 {
                mib.value(oid)
            } else {
                None
            }
        };
        let (out, count) = match mib_get_answer(cmd, &value) {
            Ok(x) => x,
            Err(why) => return Outcome::Halt(format!("LAN| {why}: {}", cmd.dump())),
        };
        // The status for a MIB get there is no room for is not known (the system offers room
        // enough), so the port halts rather than guess a refusal.
        if data_in.capacity() < out.len() {
            return Outcome::Halt(format!(
                "LAN| MIB {} answer is {:#x} bytes and the host offers {:#x} of DATA-IN: {}",
                if cmd.code == MIB_GET { "get" } else { "get-next" },
                out.len(),
                data_in.capacity(),
                cmd.dump()
            ));
        }
        data_in.put(&out);
        self.notes.push(format!("LAN| step {} MIB {} of {count} variables", cmd.step, if cmd.code == MIB_GET { "get" } else { "get-next" }));
        // The system takes the values only from a completion whose blob names 0xC730 (0xC731),
        // the DATA-IN bytes and the variables answered; with no blob it drops the answer and
        // ENDTCP, which waits on this get, times the interface out (TCP1B65 reason 0003).
        Outcome::CompleteWith {
            status: STATUS_PORT_CLEAN.value(),
            reply: Reply::Blob(response_blob(cmd.code, [out.len() as u16, count as u16, 0])),
        }
    }

    /// `0x0732`: nothing is kept; the variables are echoed with status 0 (see [`MIB_SET`]).
    /// A list that does not hold together, or DATA-IN too small for the echo, halts.
    pub(super) fn mib_set(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        let (out, count) = match mib_set_echo(cmd) {
            Ok(x) => x,
            Err(why) => return Outcome::Halt(format!("LAN| {why}: {}", cmd.dump())),
        };
        if data_in.capacity() < out.len() {
            return short_data_in("MIB set", data_in.capacity(), out.len(), cmd);
        }
        data_in.put(&out);
        self.notes.push(format!("LAN| step {} MIB set of {count} variables (not kept): {}", cmd.step, cmd.dump()));
        Outcome::CompleteWith {
            status: STATUS_PORT_CLEAN.value(),
            reply: Reply::Blob(response_blob(MIB_SET, [out.len() as u16, count as u16, 0])),
        }
    }

    /// `0x0442`, on a connection of `layer` (on the LLC layer's function connection, type 6,
    /// as performance collection starts).
    pub(super) fn statistics(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>, layer: u8) -> Outcome {
        if cmd.block.len() < STATS_BLOCK_LEN || cmd.block_len() != Some(STATS_BLOCK_LEN as u16) {
            return Outcome::Halt(format!(
                "LAN| statistics block is not {STATS_BLOCK_LEN:#x} bytes (the refusal would be {:#010x}): {}",
                STATS_REFUSED_MAC_TYPE.value(),
                cmd.dump()
            ));
        }
        let kind = cmd.u16_at(6).unwrap_or(0);
        let value = cmd.u32_at(8).unwrap_or(0);
        let token = cmd.u16_at(0x0c).unwrap_or(0);
        let reset = cmd.block[0x0e];
        // A refusal's blob: no bytes, the token (both layers).
        let refused = Reply::Blob(response_blob(STATISTICS, [0, token, 0]));
        // The MAC layer checks the type before the flag.
        if layer == LAYER_MAC && kind != STATS_PORT {
            let why = format!("statistics type {kind:#06x} on the MAC layer, which answers type 5 only");
            return self.refuse(cmd, STATS_REFUSED_MAC_TYPE.value(), refused, why);
        }
        if reset > 1 {
            let status = if layer == LAYER_MAC { STATS_REFUSED_MAC_FLAG.value() } else { STATS_REFUSED_FLAG.value() };
            return self.refuse(cmd, status, refused, format!("statistics reset flag {reset:#04x} is not 0 or 1"));
        }
        let mut out = Vec::new();
        let what;
        // The answer's wrap count: a single record's (type 5, 4, 2); 0 for every SAP's or every
        // station's, whose wrap counts start over unreported.
        let mut wraps = 0u16;
        match (layer, kind) {
            (LAYER_MAC, STATS_PORT) => {
                // The MAC layer's answer: `00000000 0000 0052` (the counter area's length), then the
                // area; the wrap count goes back in the answer and is not reset by it.
                out = vec![0u8; 8];
                out[6..8].copy_from_slice(&(STATS_MAC_AREA_LEN.value() as u16).to_be_bytes());
                out.extend_from_slice(&self.mac_stats.area(self.link_mode()));
                if reset == 1 {
                    self.mac_stats.clear();
                }
                wraps = self.mac_stats.wraps;
                what = format!(
                    "the MAC layer's ({} frames sent, {} received, {} discarded)",
                    self.mac_stats.tx_frames, self.mac_stats.rx_frames, self.mac_stats.rx_discarded
                );
            }
            (_, STATS_PORT) => {
                if value != 0 {
                    return self.refuse(cmd, STATS_REFUSED_PORT_VALUE.value(), refused, format!("statistics type 5 names {value:#010x}, not 0"));
                }
                let [discarded, no_sap] = self.port_stats.record();
                out = vec![0u8; STATS_PORT_RECORD_LEN.value()];
                out[6..8].copy_from_slice(&STATS_PORT_RECORD_TAG.value().to_be_bytes());
                out[0x0c..0x0e].copy_from_slice(&discarded.to_be_bytes());
                out[0x0e..0x10].copy_from_slice(&no_sap.to_be_bytes());
                if reset == 1 {
                    self.port_stats.clear();
                }
                // The wrap count goes back in the answer, and starts over.
                wraps = std::mem::take(&mut self.port_stats.wraps);
                what = format!("the port's ({discarded} frames discarded, {no_sap} for a SAP not open)");
            }
            (_, STATS_SAP | STATS_ALL_SAPS) => {
                let which: Vec<u8> = if kind == STATS_SAP {
                    match self.sap_of(value) {
                        Some(s) => vec![s.sap],
                        None => {
                            let why = format!("statistics type 4 names {value:#010x}, no open SAP's handle");
                            return self.refuse(cmd, SAP_NOT_OPEN.value(), refused, why);
                        }
                    }
                } else {
                    self.saps.iter().map(|s| s.sap).collect()
                };
                for s in self.saps.iter_mut().filter(|s| which.contains(&s.sap)) {
                    let mut r = vec![0u8; STATS_SAP_RECORD_LEN.value()];
                    r[0..4].copy_from_slice(&(SAP_HANDLE_PREFIX.value() | s.sap as u32).to_be_bytes());
                    r[4] = s.sap;
                    r[6..8].copy_from_slice(&STATS_SAP_RECORD_TAG.value().to_be_bytes());
                    for (i, v) in s.stats.record().iter().enumerate() {
                        r[8 + 4 * i..0x0c + 4 * i].copy_from_slice(&v.to_be_bytes());
                    }
                    out.extend_from_slice(&r);
                    if reset == 1 {
                        s.stats.clear();
                    }
                    let w = std::mem::take(&mut s.stats.wraps);
                    if kind == STATS_SAP {
                        wraps = w;
                    }
                }
                what = format!("{} SAPs'", which.len());
            }
            // One link station's (type 2, `+8` its handle) or every open station's (type 6,
            // in slot order; performance collection asks this on the LLC layer's function
            // connection).
            (_, STATS_STATION | STATS_ALL_STATIONS) => {
                let mut handles: Vec<u32> = if kind == STATS_STATION {
                    match self.stations.list.iter().find(|s| s.handle == value) {
                        Some(s) => vec![s.handle],
                        None => {
                            let why = format!("statistics type 2 names {value:#010x}, no open link station");
                            return self.refuse(cmd, STATS_REFUSED_NO_STATION.value(), refused, why);
                        }
                    }
                } else {
                    self.stations.list.iter().map(|s| s.handle).collect()
                };
                handles.sort_unstable();
                for h in &handles {
                    let s = self.stations.list.iter_mut().find(|s| s.handle == *h).expect("listed above");
                    out.extend_from_slice(&stations::statistics_record(s));
                    if reset == 1 {
                        s.stats.clear();
                    }
                    let w = std::mem::take(&mut s.stats.wraps);
                    if kind == STATS_STATION {
                        wraps = w;
                    }
                }
                what = format!("{} link stations'", handles.len());
            }
            // The u16 threshold is the word's low halfword (the LLC layer stores it as a
            // halfword), the u32 one the word.
            (_, STATS_THRESHOLD_U16) => {
                self.thresholds.u16 = value as u16;
                what = format!("threshold (u16) set to {:#06x} from {value:#010x};", value as u16);
            }
            (_, STATS_THRESHOLD_U32) => {
                self.thresholds.u32 = value;
                what = format!("threshold (u32) set to {value:#010x};");
            }
            _ => {
                let why = format!("statistics type {kind:#06x} is not one the LLC layer decodes");
                return self.refuse(cmd, STATS_REFUSED_TYPE.value(), refused, why);
            }
        }
        // The status for statistics there is no room for is not known (the system offers room
        // enough), so the port halts rather than guess a refusal.
        if data_in.capacity() < out.len() {
            return Outcome::Halt(format!(
                "LAN| statistics answer is {:#x} bytes and the host offers {:#x} of DATA-IN: {}",
                out.len(),
                data_in.capacity(),
                cmd.dump()
            ));
        }
        data_in.put(&out);
        self.notes.push(format!(
            "LAN| step {} statistics: {what} {:#x} bytes, token {token:#06x}{}",
            cmd.step,
            out.len(),
            if reset == 1 { ", reset" } else { "" }
        ));
        Outcome::CompleteWith {
            status: STATUS_PORT_CLEAN.value(),
            reply: Reply::Blob(response_blob(STATISTICS, [out.len() as u16, token, wraps])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::tests::*;

    /// ENDTCP on the CISC 2617 reads 18 MIB-II counters of tree 1 (the interface's instance 2,
    /// the IP, ICMP, TCP and UDP error counters): every one is answered, a Counter, from the
    /// counters kept or 0.
    #[test]
    fn endtcps_read_of_18_counters_answers_every_one() {
        let block = [0x00, 0x08, 0x07, 0x30, 0x01, 0x70, 0x00, 0x12];
        let d = crate::testing::block_of(&[
            "01000a010001001400010000000200000002000000010000000a00000002000100140002000000020000000200000001",
            "0000000d000000020001001400030000000200000002000000010000000e000000020001001400040000000200000002",
            "00000001000000100000000200010014000500000002000000020000000100000011000000020001000c000600000004",
            "00000004000000000001000c00070000000400000005000000000001000c00080000000400000008000000000001000c",
            "0009000000040000000b000000000001000c000a000000040000000e000000000001000c000b000000040000000f0000",
            "00000001000c000c0000000400000010000000000001000c000d0000000400000011000000000001000c000e00000004",
            "00000012000000000001000c000f0000000400000013000000000001000c00100000000500000002000000000001000c",
            "0011000000060000000e000000000001000c0012000000070000000300000000",
        ]
        .concat());
        assert_eq!(d.len(), 0x170);
        let cmd = Command { code: MIB_GET, block: &block, data_out: &d, conn: 5, selector: ServiceSelector::new(0x80, 0x80), activation: 0, request_id: 1, step: 0 };
        let mut mib = counters::LlcMib::default();
        mib.interface.received(1234, &[0x02, 0, 0, 0, 0, 1]);
        let value = |tree: u16, oid: &[u32]| if tree == 1 { mib.value(oid) } else { None };
        let (out, count) = mib_get_answer(&cmd, &value).unwrap();
        assert_eq!((count, out.len()), (18, 0x248));
        assert_eq!(&out[..4], &d[..4], "the header echoed");
        // each variable: its descriptor echoed, status 0, then {0004, Counter, value}
        let (mut at, mut i, mut values) = (4, 4, Vec::new());
        for _ in 0..18 {
            let ol = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
            assert_eq!(&out[at..at + 6 + ol], &d[i..i + 6 + ol]);
            at += 6 + ol;
            i += 6 + ol;
            assert_eq!(&out[at..at + 8], &[0, 0, 0, 0, 0, 4, 1, 1]);
            values.push(u32::from_be_bytes([out[at + 8], out[at + 9], out[at + 10], out[at + 11]]));
            at += 12;
        }
        assert_eq!(values[0], 1234, "ifInOctets");
        assert!(values[1..].iter().all(|&v| v == 0));
    }

    /// The CISC 2617's STRTCP sends the RISC record: one variable of tree 0xffff, 8.8.8.0 = 2.
    /// The echo is the header and the variable with status 0 and its value record.
    #[test]
    fn the_cisc_systems_mib_set_is_echoed_as_the_risc_ones() {
        let block = [0x00, 0x08, 0x07, 0x32, 0x00, 0x26, 0x00, 0x01];
        let d = crate::testing::block_of("01000702ffff0010000100000008000000080000000800000000000000000004000200000002");
        let cmd = Command { code: MIB_SET, block: &block, data_out: &d, conn: 5, selector: ServiceSelector::new(0x80, 0x80), activation: 0, request_id: 1, step: 0 };
        let (out, count) = mib_set_echo(&cmd).unwrap();
        assert_eq!(count, 1);
        assert_eq!(out, d, "status 0 already: the echo is the list itself");
        let mut bad = d.clone();
        bad.truncate(0x20);
        let short = Command { block: &[0x00, 0x08, 0x07, 0x32, 0x00, 0x20, 0x00, 0x01], data_out: &bad, ..cmd };
        assert!(mib_set_echo(&short).is_err());
    }

    #[test]
    fn a_mib_get_answers_each_variable_counter_zero_or_no_such_name() {
        let (mut b, c) = bench();
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(PROTOCOL_ETHERNET, LAYER_LLC), &[]).completed();
        let data = b.open_to(ServiceSelector::new(0x20, 0x20), crate::control::FIRST_ACTIVATION_ID, 0x0001_c00a);
        let var = |corr: u16, oid: &[u32]| {
            let mut v = vec![0, 1];
            v.extend_from_slice(&((oid.len() * 4) as u16).to_be_bytes());
            v.extend_from_slice(&corr.to_be_bytes());
            for s in oid {
                v.extend_from_slice(&s.to_be_bytes());
            }
            v
        };
        let mut out = vec![0x02, 0x00, 0x12, 0x01];
        out.extend(var(1, &[2, 2, 1, 10, 2]));
        out.extend(var(2, &[1, 1, 0]));
        let mut blk = vec![0u8; 8];
        blk[0..2].copy_from_slice(&8u16.to_be_bytes());
        blk[2..4].copy_from_slice(&MIB_GET.to_be_bytes());
        blk[4..6].copy_from_slice(&(out.len() as u16).to_be_bytes());
        blk[6..8].copy_from_slice(&2u16.to_be_bytes());
        let a = b.ring(data, &blk, &out, &[(crate::testing::IN[0].0, 0x1000)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        let got: Vec<u8> = b.sink.events.iter().rev().find_map(|e| match e {
            solstice_bus::sink::Event::Filled { code, head, .. } if *code == MIB_GET => Some(head.clone()),
            _ => None,
        }).unwrap();
        let v1 = 4 + 6 + 20;
        assert_eq!(&got[v1..v1 + 12], &[0, 0, 0, 0, 0, 4, 1, 1, 0, 0, 0, 0], "ifInOctets: Counter 0");
        let v2 = v1 + 12 + 6 + 12;
        assert_eq!(&got[v2..v2 + 8], &[0x33, 0, 0x50, 0x02, 0, 0, 0, 0], "sysDescr: no such name");
    }

    #[test]
    fn a_mib_get_next_finds_no_successor() {
        let (mut b, _, llc, _) = line_up();
        let mut out = vec![0x02, 0x00, 0x12, 0x01];
        out.extend(mib_var(1, 1, &[2, 2, 1, 10, 2]));
        let a = b.ring(llc, &counted_block(MIB_GET_NEXT, out.len(), 1), &out, &[(crate::testing::IN[0].0, 0x1000)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        let got = filled(&b, MIB_GET_NEXT);
        let v1 = 4 + 6 + 20;
        assert_eq!(&got[..v1], &out[..], "the header and the variable echoed");
        assert_eq!(&got[v1..v1 + 8], &[0x33, 0, 0x50, 0x02, 0, 0, 0, 0], "no such name");
    }

    #[test]
    fn a_mib_get_on_the_mac_connection_answers_dot3_statistics() {
        let (mut b, _, _, mac) = line_up();
        let mut out = vec![0x02, 0x00, 0x12, 0x01];
        out.extend(mib_var(0x12, 1, &[2, 1, 1, 7]));
        out.extend(mib_var(0x12, 2, &[2, 1, 2, 7]));
        out.extend(mib_var(1, 3, &[2, 2, 1, 10, 2]));
        let a = b.ring(mac, &counted_block(MIB_GET, out.len(), 3), &out, &[(crate::testing::IN[0].0, 0x1000)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        // 0xC730, the DATA-IN bytes (4 + 3 x 0x22) and the variables answered: without it the
        // system drops the answer, and ENDTCP times its interface out.
        assert_blob(a.record.as_ref().unwrap(), [0, 0, 0, 0, 0, 0, 0xc7, 0x30, 0, 0x6a, 0, 3, 0, 0, 0, 0]);
        let got = filled(&b, MIB_GET);
        let v1 = 4 + 6 + 16;
        assert_eq!(&got[v1..v1 + 12], &[0, 0, 0, 0, 0, 4, 0, 2, 0, 0, 0, 7], "dot3StatsIndex: the index, Integer");
        let v2 = v1 + 12 + 6 + 16;
        assert_eq!(&got[v2..v2 + 12], &[0, 0, 0, 0, 0, 4, 1, 1, 0, 0, 0, 0], "a dot3 counter: Counter 0");
        let v3 = v2 + 12 + 6 + 20;
        assert_eq!(&got[v3..v3 + 8], &[0x33, 0, 0x50, 0x02, 0, 0, 0, 0], "the LLC layer's tree is not the MAC's");
    }

    #[test]
    fn a_mib_answer_longer_than_the_data_in_offered_halts() {
        let (mut b, _, llc, _) = line_up();
        let mut out = vec![0x02, 0x00, 0x12, 0x01];
        out.extend(mib_var(1, 1, &[2, 2, 1, 10, 2]));
        let a = b.ring(llc, &counted_block(MIB_GET, out.len(), 1), &out, &[(crate::testing::IN[0].0, 0x10)]);
        assert!(a.halted().contains("the host offers 0x10 of DATA-IN"), "{}", a.halted());
    }

    #[test]
    fn strtcps_mib_sets_are_echoed_with_their_blob_on_both_data_connections_only() {
        use crate::testing::block_of;
        let (mut b, _, llc, mac) = line_up();
        for (i, (block, data)) in STRTCP_MIB_SETS.iter().enumerate() {
            let conn = if i < 2 { llc } else { mac };
            let out = block_of(data);
            let a = b.ring(conn, &block_of(block), &out, &[(crate::testing::IN[0].0, 0x100)]);
            assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
            let count = out.len() / 0x22;
            assert_blob(a.record.as_ref().unwrap(), response_blob(MIB_SET, [out.len() as u16, count as u16, 0]));
            // The status the system sends is 0: the echo is its DATA-OUT, byte for byte.
            assert_eq!(filled(&b, MIB_SET), out, "set {i}");
        }
        // A status the system left non-zero is answered 0; the value record follows it as sent.
        let mut out = block_of(STRTCP_MIB_SETS[1].1);
        out[4 + 6 + 16] = 0x33;
        let a = b.ring(llc, &block_of(STRTCP_MIB_SETS[1].0), &out, &[(crate::testing::IN[0].0, 0x48)]);
        assert_eq!(a.completed(), 0);
        let got = filled(&b, MIB_SET);
        assert_eq!(&got[4 + 6 + 16..4 + 6 + 16 + 12], &[0, 0, 0, 0, 0, 4, 1, 3, 0, 0, 3, 0xb7], "7.7.7.1 = 0x3b7");
        assert_eq!(got.len(), 0x48);
        let f = b.open_to(FUNCTION_PAIR, crate::control::FIRST_ACTIVATION_ID + 1, 0x0001_c010);
        let set = &STRTCP_MIB_SETS[0];
        assert!(b.ring(f, &block_of(set.0), &block_of(set.1), &[(crate::testing::IN[0].0, 0x100)]).halted().contains("function connection"));
    }

    #[test]
    fn a_mib_set_that_does_not_hold_together_or_finds_too_little_data_in_halts() {
        use crate::testing::block_of;
        let (mut b, _, llc, _) = line_up();
        let (block, data) = STRTCP_MIB_SETS[1];
        let room = |n: u16| [(crate::testing::IN[0].0, n)];
        // Too little DATA-IN for the 0x48-byte echo, or none.
        for n in [0x47u16, 0] {
            let r = if n == 0 { Vec::new() } else { room(n).to_vec() };
            let why = b.ring(llc, &block_of(block), &block_of(data), &r).halted().to_string();
            assert!(why.contains("MIB set") && why.contains("for the 0x48-byte answer"), "{why}");
        }
        // No variable; a count past the list; a value record running past the list; bytes
        // after the last variable; another block length.
        let mut none = block_of(block);
        none[6..8].copy_from_slice(&0u16.to_be_bytes());
        let mut three = block_of(block);
        three[6..8].copy_from_slice(&3u16.to_be_bytes());
        let mut long_value = block_of(data);
        long_value[4 + 6 + 16 + 4..4 + 6 + 16 + 6].copy_from_slice(&0x40u16.to_be_bytes());
        let mut one = block_of(block);
        one[6..8].copy_from_slice(&1u16.to_be_bytes());
        let mut twelve = block12(MIB_SET, 0, 0);
        twelve[4..6].copy_from_slice(&0x48u16.to_be_bytes());
        twelve[6..8].copy_from_slice(&2u16.to_be_bytes());
        for (blk, out, what) in [
            (none, block_of(data), "block not as decoded"),
            (three, block_of(data), "list runs short"),
            (block_of(block), long_value, "variable runs short"),
            (one, block_of(data), "0x22 bytes follow its 1 variables"),
            (twelve, block_of(data), "block not as decoded"),
        ] {
            let why = b.ring(llc, &blk, &out, &room(0x100)).halted().to_string();
            assert!(why.contains(what), "{what}: {why}");
        }
    }

    /// A `0x0442` block.
    fn stats_block(kind: u16, value: u32, token: u16, reset: u8) -> Vec<u8> {
        let mut blk = vec![0u8; STATS_BLOCK_LEN];
        blk[0..2].copy_from_slice(&(STATS_BLOCK_LEN as u16).to_be_bytes());
        blk[2..4].copy_from_slice(&STATISTICS.to_be_bytes());
        blk[6..8].copy_from_slice(&kind.to_be_bytes());
        blk[8..12].copy_from_slice(&value.to_be_bytes());
        blk[0x0c..0x0e].copy_from_slice(&token.to_be_bytes());
        blk[0x0e] = reset;
        blk
    }

    #[test]
    fn port_statistics_report_the_frames_discarded_and_reset_them() {
        let (mut b, port, llc, _) = line_up();
        port.borrow_mut().port_stats = counters::PortStats { discarded: 7, no_sap: 3, wraps: 1 };
        port.borrow_mut().frames_discarded = 100;
        port.borrow_mut().rx_undelivered = 9;
        let a = b.ring(llc, &stats_block(STATS_PORT, 0, 0x1234, 1), &[], &[(crate::testing::IN[0].0, 0x100)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), [0, 0, 0, 0, 0, 0, 0xc4, 0x42, 0, 0x14, 0x12, 0x34, 0, 1, 0, 0]);
        assert_eq!(&filled(&b, STATISTICS)[..0x14], &[0, 0, 0, 0, 0, 0, 0, 0x0e, 0, 0, 0, 0, 0, 7, 0, 3, 0, 0, 0, 0]);
        assert_eq!(port.borrow().port_stats, counters::PortStats::default(), "reset, the wrap count reported");
        assert_eq!(port.borrow().rx_undelivered, 9, "the run report's count runs on through a reset");
        let th = port.borrow().thresholds;
        port.borrow_mut().port_stats.discard(&th);
        port.borrow_mut().port_stats.discard(&th);
        b.ring(llc, &stats_block(STATS_PORT, 0, 1, 0), &[], &[(crate::testing::IN[0].0, 0x100)]).completed();
        assert_eq!(&filled(&b, STATISTICS)[0x0c..0x0e], &[0, 2], "counted from the reset");
        assert_eq!(port.borrow().port_stats.discarded, 2, "no reset asked: they run on");
        // Type 5 names nothing but 0: refused, the blob no bytes and the token.
        let a = b.ring(llc, &stats_block(STATS_PORT, 1, 0x55, 0), &[], &[(crate::testing::IN[0].0, 0x100)]);
        assert_eq!(refused_with(a), (0x3300_2a44, response_blob(STATISTICS, [0, 0x55, 0])));
    }

    #[test]
    fn sap_statistics_report_a_record_per_sap_and_reset_their_counters() {
        let (mut b, port, llc, _) = line_up();
        open_type_user(&mut b, llc);
        port.borrow_mut().saps[1].stats = SapStats { frames_sent: 2, bytes_sent: 100, frames_received: 3, bytes_received: 60, frames_discarded: 1, wraps: 2 };
        let a = b.ring(llc, &stats_block(STATS_SAP, SAP_HANDLE_PREFIX.value() | 0xaa, 9, 1), &[], &[(crate::testing::IN[0].0, 0x100)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), [0, 0, 0, 0, 0, 0, 0xc4, 0x42, 0, 0x1c, 0, 9, 0, 2, 0, 0]);
        assert_eq!(
            &filled(&b, STATISTICS)[..0x1c],
            &[
                0xe2, 0xc1, 0xd7, 0xaa, 0xaa, 0, 0, 0x16, 0, 0, 0, 3, 0, 0, 0, 2, 0, 0, 0, 60, 0, 0, 0, 100, 0, 0, 0, 1
            ]
        );
        assert_eq!(port.borrow().saps[1].stats, SapStats::default(), "reset once copied, its wrap count reported");
        // Every SAP: a record each.
        let a = b.ring(llc, &stats_block(STATS_ALL_SAPS, 0, 9, 0), &[], &[(crate::testing::IN[0].0, 0x100)]);
        assert_blob(a.record.as_ref().unwrap(), [0, 0, 0, 0, 0, 0, 0xc4, 0x42, 0, 0x38, 0, 9, 0, 0, 0, 0]);
        let got = filled(&b, STATISTICS);
        assert_eq!(&got[..8], &[0xe2, 0xc1, 0xd7, 0x00, 0x00, 0, 0, 0x16]);
        assert_eq!(&got[0x1c..0x24], &[0xe2, 0xc1, 0xd7, 0xaa, 0xaa, 0, 0, 0x16]);
        // A handle that names no open SAP, no link station, an unknown type and a bad reset
        // flag are refused: the status, the blob no bytes and the token.
        for (blk, want) in [
            (stats_block(STATS_SAP, SAP_HANDLE_PREFIX.value() | 0x12, 7, 0), 0x3300_2aa9),
            (stats_block(STATS_STATION, 0xd3e2_0001, 7, 0), 0x3300_2a4d),
            (stats_block(3, 0, 7, 0), 0x3300_2440),
            (stats_block(STATS_PORT, 0, 7, 2), 0x3300_2448),
        ] {
            let a = b.ring(llc, &blk, &[], &[(crate::testing::IN[0].0, 0x100)]);
            assert_eq!(refused_with(a), (want, response_blob(STATISTICS, [0, 7, 0])));
        }
        // A block of another length halts.
        let a = b.ring(llc, &stats_block(STATS_PORT, 0, 0, 0)[..0x0e], &[], &[(crate::testing::IN[0].0, 0x100)]);
        assert!(a.halted().contains("0x33002aa4"), "{}", a.halted());
    }

    #[test]
    fn performance_collection_asks_every_link_stations_statistics_on_the_function_connection() {
        let (mut b, _, _, _) = line_up();
        let func = b.open_to(ServiceSelector::new(0x01, 0x01), crate::control::FIRST_ACTIVATION_ID + 1, 0x0001_c010);
        // Performance collection's first request: 000f0442 00000006 00000000 000000.
        let blk = [0x00, 0x0f, 0x04, 0x42, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0];
        let a = b.ring(func, &blk, &[], &[(crate::testing::IN[0].0, 0x100)]);
        assert_blob(a.record.as_ref().unwrap(), [0, 0, 0, 0, 0, 0, 0xc4, 0x42, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn a_statistics_threshold_is_set_and_completes_with_no_data() {
        let (mut b, port, llc, _) = line_up();
        assert_eq!(port.borrow().thresholds, counters::Thresholds { u32: 0x7fff_0000, u16: 0x7ff0 }, "the default thresholds");
        let a = b.ring(llc, &stats_block(STATS_THRESHOLD_U32, 500, 4, 0), &[], &[]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), [0, 0, 0, 0, 0, 0, 0xc4, 0x42, 0, 0, 0, 4, 0, 0, 0, 0]);
        assert_eq!(port.borrow().thresholds.u32, 500);
        b.ring(llc, &stats_block(STATS_THRESHOLD_U16, 0x0010_0020, 4, 0), &[], &[]).completed();
        assert_eq!(port.borrow().thresholds.u16, 0x0020, "the word's low halfword");
    }

    #[test]
    fn mac_statistics_are_a_header_and_the_0x52_byte_counter_area() {
        let (mut b, port, _, mac) = line_up();
        port.borrow_mut().mac_stats = counters::MacStats { tx_frames: 5, rx_bytes: 640, wraps: 2, ..Default::default() };
        let a = b.ring(mac, &stats_block(STATS_PORT, 0, 0x77, 1), &[], &[(crate::testing::IN[0].0, 0x100)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), [0, 0, 0, 0, 0, 0, 0xc4, 0x42, 0, 0x5a, 0, 0x77, 0, 2, 0, 0]);
        let got = filled(&b, STATISTICS);
        assert_eq!(&got[..8], &[0, 0, 0, 0, 0, 0, 0, 0x52], "the header gives the area's length");
        assert_eq!(&got[8..0x0c], &[0, 0, 0, 5]);
        assert_eq!(&got[0x12..0x14], &[0, 1]);
        assert_eq!(&got[0x44..0x48], &[0, 0, 2, 0x80]);
        assert_eq!(&got[0x52..0x58], &[0, 10, 0, 6, 0, 1], "speed, the constant, full duplex");
        let p = port.borrow();
        assert_eq!((p.mac_stats.tx_frames, p.mac_stats.wraps), (0, 2), "reset; the wrap count is not");
        drop(p);
        // Another type the MAC layer refuses 0x33002aa4, a bad flag 0x33001448.
        let a = b.ring(mac, &stats_block(STATS_ALL_SAPS, 0, 3, 0), &[], &[(crate::testing::IN[0].0, 0x100)]);
        assert_eq!(refused_with(a), (0x3300_2aa4, response_blob(STATISTICS, [0, 3, 0])));
        let a = b.ring(mac, &stats_block(STATS_PORT, 0, 3, 2), &[], &[(crate::testing::IN[0].0, 0x100)]);
        assert_eq!(refused_with(a), (0x3300_1448, response_blob(STATISTICS, [0, 3, 0])));
    }
}
