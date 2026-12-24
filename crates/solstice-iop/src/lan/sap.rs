//! The service access points: `0x0c0d` opens them, `0x0c0f` (de)registers a connection for a
//! SAP's events, `0x0c0e` closes them; unit data (`0x0d11`) goes out on them and comes up on
//! them (`0x4d11`).

use super::*;

/// `0x0c0d`: open the line's service access points, all at once.  Block
/// `+4 u16` the DATA-OUT length, `+6 u16` the entry count; DATA-OUT is that many
/// [`SAP_ENTRY_LEN`]-byte entries `{+0 SAP, +1 type, +2 u16 flags, +4 u32 the
/// system's correlator}` (the system names 04/03, 12/01, AA/01, C8/01 -- the line's
/// SSAP list -- and 00, the Ethernet-II type user).
///
/// The LLC layer ends it with a response block `{+0 status, +4 u32 0, +8 u16 0, +0x0a
/// u16 0xcc0d, +0x0c u16 0, +0x0e u16 the record count}`, and the host sees that block's
/// `+4..+0x10` as the op-end's reply blob `+0..+0x0c` ([`response_blob`]).  The system
/// reads the SAP handles out of the DATA-IN records only through that blob: it takes as many
/// records as the u16 at blob `+0x0a` (the count) and each record's `+8` as the handle it
/// quotes in `0x0c0f` and `0x0d11`.  So the port completes with status 0 and the blob
/// `00000000 0000 cc0d 0000 <count> 00000000`.
pub const OPEN_SAPS: u16 = 0x0c0d;

/// A SAP command's completion: status 0 and the blob naming `count` result records.  With
/// it the system stores the handles from the records and quotes them in `0x0c0f` and
/// `0x0d11`.  `0x0c0f` and `0x0c0e` take the same shape (their records are the same; the
/// system goes on as it does after `0x0c0d`).
fn sap_completion(command: u16, count: usize) -> Outcome {
    Outcome::CompleteWith {
        status: STATUS_PORT_CLEAN.value(),
        reply: Reply::Blob(response_blob(command, [0, count as u16, 0])),
    }
}
pub const SAP_ENTRY_LEN: usize = 0x14;
/// The most entries one `0x0c0d` opens; the host offers DATA-IN for this many
/// result records (0x12c bytes).
pub const SAP_BATCH_MAX: Declared<usize> = Declared::new(
    25,
    "declared — the most SAPs one 0x0c0d or 0x0c0f names; the host offers 0x12c bytes of DATA-IN, 25 result records",
);
/// One result record per entry, in DATA-IN: `{+0 u32 status (0 = open), +4 u32
/// the entry's correlator, +8 u32 the SAP's handle}`.
pub const SAP_RESULT_LEN: usize = 0x0c;
/// A SAP's handle: EBCDIC "SAP" and the SAP byte.
pub const SAP_HANDLE_PREFIX: Declared<u32> = Declared::new(
    0xE2C1_D700,
    "declared — a SAP's handle is EBCDIC \"SAP\" and the SAP byte; the system quotes it back and never reads into it",
);

/// One open service access point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sap {
    pub sap: u8,
    pub kind: u8,
    pub flags: u16,
    /// The system's name for it: what a frame received on it is reported under.
    pub correlator: u32,
    /// The connection that opened it: frames received on it go up there.
    pub conn: u32,
    /// Its statistics (`0x0442`), since it opened or they were last reset.
    pub stats: SapStats,
}

/// `0x0c0f`: modify SAPs -- (de)register the issuing connection for a SAP's events.
/// Block `+4 u16` DATA-OUT length, `+6 u16` entry count; entries of
/// [`SAP_ENTRY_LEN`] bytes: `+0 flags (0x80 = change registrations), +3 registration
/// (0x80 register, 0x40 station events, 0x20 unit data), +4 u32 the SAP's handle`.
/// Answered like `0x0c0d`: a result record per entry in DATA-IN, status 0, and the reply
/// blob with reply code `0xcc0f` and the entry count (the blob's shape as
/// `0x0c0d`'s, see [`sap_completion`]).
///
/// STRTCP sends two entries `0x80 .. .. 0xa0` (register for unit data) naming SAPs AA and 00
/// by their handles (`E2C1D7ss`, from `0x0c0d`'s records), and ENDTCP the same two with
/// `0x20`.  A handle that names no open SAP gets [`SAP_NOT_OPEN`] in its record, as `0x0c0e`
/// gives it.
pub const MODIFY_SAPS: u16 = 0x0c0f;

/// `0x0c0e`: close service access points.  An 8-byte block, `+4 u16` DATA-OUT length,
/// `+6 u16` count: that many u32 SAP handles in DATA-OUT, or [`CLOSE_ALL_SAPS`] and no
/// DATA-OUT for every open SAP.  Answered like `0x0c0d`: a result record per SAP closed
/// (per handle named) in DATA-IN, status 0, and the reply blob with reply code `0xcc0e`
/// and that record count (as `0x0c0d`'s, see [`sap_completion`]); a handle naming no open SAP gets
/// [`SAP_NOT_OPEN`] in its record.  Varying the line off sends the close-all form.
pub const CLOSE_SAPS: u16 = 0x0c0e;
pub const CLOSE_SAPS_BLOCK_LEN: usize = 8;
/// The count that closes every open SAP.
pub const CLOSE_ALL_SAPS: u16 = 0xffff;
/// A close result record's status for a handle that names no open SAP.
pub const SAP_NOT_OPEN: Declared<u32> = Declared::new(
    0x3300_2aa9,
    "declared — the status for a handle that names no open SAP: in a 0x0c0e or 0x0c0f result record, and as the refusal of 0x0442 type 4; the system names the handles of its open SAPs, so the status is never answered",
);

/// A SAP entry's (`0x0c0d`) and a registration's (`0x0c0f`) flag bits, the entry's `+3`
/// byte: the connection takes the SAP's unit data (it becomes the SAP's owner) and its
/// link-station events.  Unit data for a SAP with no owner is dropped; the system's C8
/// `0220` owns its unit data from the open, 12, AA and 00 none until STRTCP's `0x0c0f`
/// claims AA and 00.
pub const SAP_OWNS_UNIT_DATA: u16 = 0x0020;
pub const SAP_OWNS_STATIONS: u16 = 0x0040;

/// The SAP byte of the Ethernet-II type user (class 3, the SAP-00 slot): every
/// Ethernet-II frame goes up under its correlator.
pub const SAP_TYPE_USER: u8 = 0x00;

/// `0x0d11`: send frames (connectionless, LLC unit data or Ethernet II).  The block is
/// entries of [`UNIT_DATA_ENTRY_LEN`] bytes back to back, the frames' data back to back
/// in DATA-OUT in the same order.  Entry: `+0 u16 0x001a, +2 u16 0x0d11, +4 u16 the
/// Ethernet-II byte count (type + payload), +8 u32 the SAP's handle, +0x0c 6 bytes
/// destination, +0x12 DSAP, +0x16 u16 routing-information length (0 on Ethernet), +0x18
/// u16 the data length`.
pub const UNIT_DATA_SEND: u16 = 0x0d11;
pub const UNIT_DATA_ENTRY_LEN: usize = 0x1a;

/// `0x4d11`: a frame received on a SAP, IOP-originated on the SAP's connection, with the
/// frame's data (from the Ethernet-II type field, or after the LLC header) as its data.
/// Block: `+0 u16 0x001c, +2 u16 0x4d11, +4 u16 total length, +8 u32 the SAP's
/// correlator, +0x10 6 bytes source, +0x16 SSAP (0 for Ethernet II), +0x18 u16
/// routing-information length, +0x1a u16 data length`.
pub const UNIT_DATA_RECEIVED: Declared<u16> = Declared::new(
    0x4d11,
    "required — the command halfword of a frame received on a SAP, IOP-originated on the SAP's connection",
);
pub const UNIT_DATA_RECEIVED_LEN: Declared<usize> = Declared::new(
    0x1c,
    "required — the 0x4d11 block is 0x1c bytes, its first halfword",
);

/// A `0x4d11` block for `data_len` bytes of data from `src` on a SAP.
pub fn unit_data_received(correlator: u32, src: &[u8], ssap: u8, data_len: usize) -> Vec<u8> {
    let mut b = vec![0u8; UNIT_DATA_RECEIVED_LEN.value()];
    b[0x00..0x02].copy_from_slice(&(UNIT_DATA_RECEIVED_LEN.value() as u16).to_be_bytes());
    b[0x02..0x04].copy_from_slice(&UNIT_DATA_RECEIVED.value().to_be_bytes());
    b[0x04..0x06].copy_from_slice(&(data_len as u16).to_be_bytes());
    b[0x08..0x0c].copy_from_slice(&correlator.to_be_bytes());
    b[0x10..0x16].copy_from_slice(&src[..6]);
    b[0x16] = ssap & 0xfe;
    b[0x1a..0x1c].copy_from_slice(&(data_len as u16).to_be_bytes());
    b
}

/// Why a frame the wire delivered went up on no SAP (see [`LanIoa::receive`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RxMiss {
    /// Not addressed to the adapter.
    NotOurs,
    /// Its 802.2 header does not hold together, or is not unit data.
    Malformed,
    /// For an individual SAP that is not open.
    SapNotOpen,
    /// Nothing takes its type or its group SAP.
    NoTaker,
}

impl LanIoa {
    /// `0x0d11`: build each entry's frame and put it on the wire.  Every entry is checked
    /// before any frame goes: a command the port halts on sends nothing.
    pub(super) fn send_unit_data(&mut self, cmd: &Command<'_>) -> Outcome {
        let len = cmd.block.len();
        if len == 0 || len % UNIT_DATA_ENTRY_LEN != 0 {
            return Outcome::Halt(format!("LAN| unit-data block of {len:#x} bytes is not whole entries: {}", cmd.dump()));
        }
        let mut data = cmd.data_out;
        let mut frames: Vec<(Vec<u8>, u8, usize, String)> = Vec::new();
        for e in cmd.block.chunks(UNIT_DATA_ENTRY_LEN) {
            let be16 = |o: usize| u16::from_be_bytes([e[o], e[o + 1]]) as usize;
            if be16(0) != UNIT_DATA_ENTRY_LEN || be16(2) != UNIT_DATA_SEND as usize {
                return Outcome::Halt(format!("LAN| unit-data entry not as decoded: {}", cmd.dump()));
            }
            let handle = u32::from_be_bytes([e[8], e[9], e[10], e[11]]);
            // The system quotes the handles 0x0c0d's records gave it.  Handle 0 and a handle
            // of no open SAP: what the LLC layer answers them with is not known, so halt.
            let Some(sap) = self.sap_of(handle).map(|s| s.sap) else {
                return Outcome::Halt(format!(
                    "LAN| unit-data entry names handle {handle:#010x}, {}; how the LLC layer answers that is not known: {}",
                    if handle == 0 { "handle 0 (no SAP's)" } else { "which is no open SAP's" },
                    cmd.dump()
                ));
            };
            let dst = &e[0x0c..0x12];
            let dsap = e[0x12];
            // The Ethernet-II type user's entry counts its type and payload at +4; an LLC
            // SAP's, the routing information and the data.
            let n = if sap == SAP_TYPE_USER { be16(4) } else { be16(0x16) + be16(0x18) };
            if data.len() < n {
                return Outcome::Halt(format!(
                    "LAN| unit-data entry for SAP {sap:02x} asks {n:#x} bytes of {:#x} left: {}",
                    data.len(),
                    cmd.dump()
                ));
            }
            if sap == SAP_TYPE_USER && n < 2 {
                return Outcome::Halt(format!(
                    "LAN| unit-data entry for the Ethernet-II type user carries {n:#x} bytes, less than its type field: {}",
                    cmd.dump()
                ));
            }
            let (body, rest) = data.split_at(n);
            data = rest;
            let mut frame = Vec::with_capacity(MIN_FRAME.max(14 + n + 3));
            frame.extend_from_slice(dst);
            frame.extend_from_slice(&self.address());
            let what = if sap == SAP_TYPE_USER {
                // Ethernet II: the system's data starts with the type field.
                frame.extend_from_slice(body);
                format!("SAP {sap:02x} type {}", hex(&body[..2]))
            } else {
                // 802.3 with an LLC UI header; SNAP's OUI and type come in the data.
                frame.extend_from_slice(&((n + 3) as u16).to_be_bytes());
                frame.extend_from_slice(&[dsap, sap, 0x03]);
                frame.extend_from_slice(body);
                format!("SAP {sap:02x} to DSAP {dsap:02x}")
            };
            frames.push((frame, sap, n, what));
        }
        for (frame, sap, n, what) in frames {
            if self.transmit(&frame, cmd.step, &what) {
                self.sap_count(sap, SapCounter::FramesSent, 1);
                self.sap_count(sap, SapCounter::BytesSent, n as u32);
            }
        }
        Outcome::Complete { status: STATUS_PORT_CLEAN.value() }
    }

    /// A frame the wire delivered, as the record that carries it up -- or `None` when
    /// it is not for this adapter or no SAP takes it.  What it cannot deliver it counts: an
    /// 802.2 header that does not
    /// hold together or is no UI an in-error and a port discard; an individual DSAP that is not
    /// open the port's SAP-not-open count and an in-discard; another DSAP no SAP takes, or an
    /// Ethernet-II type with no type user, a port discard.
    pub(super) fn receive(&mut self, frame: &[u8]) -> Option<InboundRecord> {
        let th = self.thresholds;
        let r = self.receive_unit_data(frame);
        if let Err(miss) = &r {
            match miss {
                RxMiss::Malformed => {
                    self.mib.interface.in_error();
                    self.port_stats.discard(&th);
                }
                RxMiss::SapNotOpen => {
                    self.mib.interface.in_discard();
                    self.port_stats.sap_not_open(&th);
                }
                RxMiss::NoTaker => self.port_stats.discard(&th),
                RxMiss::NotOurs => {}
            }
        }
        r.ok()
    }

    fn receive_unit_data(&mut self, frame: &[u8]) -> Result<InboundRecord, RxMiss> {
        // Longer than the adapter takes: its data would not fit the record's page.
        if frame.len() < 14 || frame.len() > MAX_FRAME {
            return Err(RxMiss::Malformed);
        }
        let dst = &frame[0..6];
        let ours = self.for_adapter(dst);
        if !ours {
            return Err(RxMiss::NotOurs);
        }
        let src = &frame[6..12];
        let tl = u16::from_be_bytes([frame[12], frame[13]]) as usize;
        let (sap, ssap, data) = if tl >= 0x0600 {
            (SAP_TYPE_USER, 0u8, &frame[12..])
        } else {
            // 802.3 + LLC: only unnumbered information goes up here.
            if frame.len() < 17 || 14 + tl > frame.len() || tl < 3 || frame[16] & 0xef != 0x03 {
                return Err(RxMiss::Malformed);
            }
            (frame[14], frame[15], &frame[17..14 + tl])
        };
        let Some(s) = self.saps.iter().find(|s| s.sap == sap).copied() else {
            // An individual DSAP (neither of its low bits set) that is not open is counted
            // apart; the Ethernet-II type user's absence, a group DSAP, and a DSAP with its
            // second bit set are plain discards (the last an in-error too -- here with the
            // malformed).
            return Err(if tl >= 0x0600 || sap & 1 == 1 {
                RxMiss::NoTaker
            } else if sap & 3 == 0 {
                RxMiss::SapNotOpen
            } else {
                RxMiss::Malformed
            });
        };
        if s.flags & SAP_OWNS_UNIT_DATA == 0 {
            // No connection has claimed its unit data: it is dropped.
            return Err(RxMiss::NoTaker);
        }
        let n = data.len();
        self.sap_count(sap, SapCounter::FramesReceived, 1);
        self.sap_count(sap, SapCounter::BytesReceived, n as u32);
        let block = unit_data_received(s.correlator, src, ssap, n);
        Ok(up_record(&block, data, s.conn, format!("{n} bytes from {} for SAP {sap:02x}", fmt_mac(src))))
    }

    /// Add `v` to one of an open SAP's statistics (see [`SapStats::add`]).
    pub(super) fn sap_count(&mut self, sap: u8, which: SapCounter, v: u32) {
        let th = self.thresholds;
        if let Some(s) = self.saps.iter_mut().find(|s| s.sap == sap) {
            if s.stats.add(which, v, &th) {
                self.notes.push(format!(
                    "LAN| SAP {sap:02x}'s statistics reached their threshold and start over (wrap {}); the 0x0984 record the LLC layer sends then is not sent",
                    s.stats.wraps
                ));
            }
        }
    }

    /// The SAP a handle names: its low byte, when it is a SAP handle of an open SAP.
    pub(super) fn sap_of(&self, handle: u32) -> Option<Sap> {
        if handle & 0xffff_ff00 != SAP_HANDLE_PREFIX.value() {
            return None;
        }
        self.saps.iter().find(|s| s.sap == (handle & 0xff) as u8).copied()
    }

    /// `0x0c0f`.
    pub(super) fn modify_saps(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        let count = cmd.u16_at(6).unwrap_or(0) as usize;
        if count == 0 || count > SAP_BATCH_MAX.value() || cmd.data_out.len() < count * SAP_ENTRY_LEN {
            return Outcome::Halt(format!("LAN| modify-SAPs block not as decoded: {}", cmd.dump()));
        }
        if data_in.capacity() < count * SAP_RESULT_LEN {
            return short_data_in("modify SAPs", data_in.capacity(), count * SAP_RESULT_LEN, cmd);
        }
        // Handle 0, as any handle of no open SAP, is answered with the record {0x33002aa9, 0,
        // the handle}.
        let entries = || cmd.data_out.chunks(SAP_ENTRY_LEN).take(count);
        // The command ends with the last entry's status.
        let mut last = STATUS_PORT_CLEAN.value();
        let mut results = vec![0u8; SAP_BATCH_MAX.value() * SAP_RESULT_LEN];
        for (i, e) in entries().enumerate() {
            let handle = u32::from_be_bytes([e[4], e[5], e[6], e[7]]);
            let sap = self.sap_of(handle);
            if let Some(s) = sap {
                // Change registrations (+0): +3 bit 0x80 registers the connection for what
                // the bits under it name, clear deregisters.
                if e[0] & 0x80 != 0 {
                    if let Some(x) = self.saps.iter_mut().find(|x| x.sap == s.sap) {
                        let bits = e[3] as u16 & (SAP_OWNS_UNIT_DATA | SAP_OWNS_STATIONS);
                        if e[3] & 0x80 != 0 {
                            x.flags |= bits;
                            x.conn = cmd.conn;
                        } else {
                            x.flags &= !bits;
                        }
                    }
                }
            }
            let r = &mut results[i * SAP_RESULT_LEN..(i + 1) * SAP_RESULT_LEN];
            r[4..8].copy_from_slice(&sap.map(|s| s.correlator).unwrap_or(0).to_be_bytes());
            r[8..12].copy_from_slice(&handle.to_be_bytes());
            // A handle that names no open SAP is answered as 0x0c0e answers one.
            let unknown = sap.is_none();
            if unknown {
                r[0..4].copy_from_slice(&SAP_NOT_OPEN.value().to_be_bytes());
            }
            last = if unknown { SAP_NOT_OPEN.value() } else { STATUS_PORT_CLEAN.value() };
            self.notes.push(format!(
                "{}step {} modify SAP {}: flags {:#04x} registration {:#04x}{}",
                if unknown { FAILED } else { "LAN| " },
                cmd.step,
                sap.map(|s| format!("{:02x}", s.sap)).unwrap_or_else(|| format!("handle {handle:#010x}")),
                e[0],
                e[3],
                if unknown { " (names no open SAP: answered not open)" } else { "" }
            ));
        }
        let room = data_in.capacity();
        data_in.put(&results[..room.min(results.len())]);
        if last != STATUS_PORT_CLEAN.value() {
            let blob = Reply::Blob(response_blob(MODIFY_SAPS, [0, count as u16, 0]));
            return self.refuse(cmd, last, blob, "modify-SAPs: its last entry names no open SAP");
        }
        sap_completion(MODIFY_SAPS, count)
    }

    /// `0x0c0e`.
    pub(super) fn close_saps(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        let len = cmd.u16_at(4).unwrap_or(0) as usize;
        let count = cmd.u16_at(6).unwrap_or(0);
        let all = count == CLOSE_ALL_SAPS;
        if cmd.block.len() != CLOSE_SAPS_BLOCK_LEN
            || (!all && (count as usize > SAP_BATCH_MAX.value() || len != count as usize * 4 || cmd.data_out.len() < len))
        {
            return Outcome::Halt(format!("LAN| close-SAPs block not as decoded: {}", cmd.dump()));
        }
        let named: Vec<u32> = if all {
            self.saps.iter().map(|s| SAP_HANDLE_PREFIX.value() | s.sap as u32).collect()
        } else {
            cmd.data_out[..len].chunks(4).map(|h| u32::from_be_bytes([h[0], h[1], h[2], h[3]])).collect()
        };
        if named.len() > SAP_BATCH_MAX.value() {
            return Outcome::Halt(format!(
                "LAN| close-SAPs closes {} SAPs, more result records than one command answers ({}): {}",
                named.len(),
                SAP_BATCH_MAX.value(),
                cmd.dump()
            ));
        }
        if data_in.capacity() < named.len() * SAP_RESULT_LEN {
            return short_data_in("close SAPs", data_in.capacity(), named.len() * SAP_RESULT_LEN, cmd);
        }
        let had = !self.saps.is_empty();
        let mut results = vec![0u8; SAP_BATCH_MAX.value() * SAP_RESULT_LEN];
        for (i, &handle) in named.iter().enumerate() {
            let r = &mut results[i * SAP_RESULT_LEN..(i + 1) * SAP_RESULT_LEN];
            r[8..12].copy_from_slice(&handle.to_be_bytes());
            match self.sap_of(handle) {
                Some(s) => {
                    self.saps.retain(|x| x.sap != s.sap);
                    self.sap_closed_stations(s.sap, cmd.step);
                    r[4..8].copy_from_slice(&s.correlator.to_be_bytes());
                    self.notes.push(format!("LAN| step {} SAP {:02x} closed", cmd.step, s.sap));
                }
                None => {
                    r[0..4].copy_from_slice(&SAP_NOT_OPEN.value().to_be_bytes());
                    self.notes.push(format!("{FAILED}step {} close SAP: handle {handle:#010x} names no open SAP", cmd.step));
                }
            }
        }
        if had && self.saps.is_empty() && !self.ip_kept_for_restart(&format!("step {}", cmd.step)) {
            self.end_ip_assist(&format!("step {}", cmd.step), "the last SAP closed");
        }
        let room = data_in.capacity();
        data_in.put(&results[..room.min(results.len())]);
        sap_completion(CLOSE_SAPS, named.len())
    }

    pub(super) fn open_saps(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.notes.push(format!(
            "LAN| step {} open SAPs: the host offers {:#x} bytes of DATA-IN in {:?}",
            cmd.step,
            data_in.capacity(),
            data_in.segment_lens()
        ));
        let len = cmd.u16_at(4).unwrap_or(0) as usize;
        let count = cmd.u16_at(6).unwrap_or(0) as usize;
        if len != cmd.data_out.len() || count * SAP_ENTRY_LEN != len || count > SAP_BATCH_MAX.value() {
            return Outcome::Halt(format!(
                "LAN| open-SAPs block names {count} entries in {len:#x} bytes and carries {:#x}: {}",
                cmd.data_out.len(),
                cmd.dump()
            ));
        }
        // Room for every result record before any SAP opens: a SAP opened and not answered
        // is one the system never learns the handle of.
        if data_in.capacity() < count * SAP_RESULT_LEN {
            return short_data_in("open SAPs", data_in.capacity(), count * SAP_RESULT_LEN, cmd);
        }
        let mut results = vec![0u8; SAP_BATCH_MAX.value() * SAP_RESULT_LEN];
        for (i, e) in cmd.data_out.chunks(SAP_ENTRY_LEN).enumerate() {
            let sap = Sap {
                sap: e[0],
                kind: e[1],
                flags: u16::from_be_bytes([e[2], e[3]]),
                correlator: u32::from_be_bytes([e[4], e[5], e[6], e[7]]),
                conn: cmd.conn,
                stats: SapStats::default(),
            };
            self.saps.retain(|s| s.sap != sap.sap);
            self.saps.push(sap);
            let r = &mut results[i * SAP_RESULT_LEN..(i + 1) * SAP_RESULT_LEN];
            r[4..8].copy_from_slice(&sap.correlator.to_be_bytes());
            r[8..12].copy_from_slice(&(SAP_HANDLE_PREFIX.value() | sap.sap as u32).to_be_bytes());
            self.notes.push(format!(
                "LAN| step {} SAP {:02x} open: type {:#04x} flags {:#06x} correlator {:#010x}",
                cmd.step, sap.sap, sap.kind, sap.flags, sap.correlator
            ));
        }
        let room = data_in.capacity();
        data_in.put(&results[..room.min(results.len())]);
        // The clean status and the blob that tells the system how many records to read
        // handles from (see OPEN_SAPS).
        sap_completion(OPEN_SAPS, count)
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Sap { sap, kind, flags, correlator, conn, stats });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::tests::*;

    #[test]
    fn open_saps_answers_a_result_record_per_sap_in_data_in_and_the_count_in_its_blob() {
        let (mut b, c) = bench();
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(PROTOCOL_ETHERNET, LAYER_LLC), &[]).completed();
        let data = b.open_to(ServiceSelector::new(0x20, 0x20), crate::control::FIRST_ACTIVATION_ID, 0x0001_c00a);
        let mut blk = vec![0u8; 0x28];
        blk[0..2].copy_from_slice(&0x28u16.to_be_bytes());
        blk[2..4].copy_from_slice(&OPEN_SAPS.to_be_bytes());
        blk[4..6].copy_from_slice(&0x28u16.to_be_bytes());
        blk[6..8].copy_from_slice(&2u16.to_be_bytes());
        let mut out = vec![0u8; 0x28];
        out[0] = 0x04;
        out[1] = 0x03;
        out[4..8].copy_from_slice(&1u32.to_be_bytes());
        out[0x14] = 0xaa;
        out[0x15] = 0x01;
        out[0x18..0x1c].copy_from_slice(&3u32.to_be_bytes());
        let a = b.ring(data, &blk, &out, &[(crate::testing::IN[0].0, 0x12c)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        let rec = a.record.unwrap();
        assert_blob(&rec, [0, 0, 0, 0, 0, 0, 0xcc, 0x0d, 0, 0, 0, 2, 0, 0, 0, 0]);
        // What the bus wrote into DATA-IN (read from its record of the fill: the
        // page itself is reused for the status the port posts next).
        let got: Vec<u8> = b
            .sink
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                solstice_bus::sink::Event::Filled { code, head, .. } if *code == OPEN_SAPS => Some(head.clone()),
                _ => None,
            })
            .expect("DATA-IN was filled")[..0x18]
            .to_vec();
        assert_eq!(
            got,
            [0, 0, 0, 0, 0, 0, 0, 1, 0xe2, 0xc1, 0xd7, 0x04, 0, 0, 0, 0, 0, 0, 0, 3, 0xe2, 0xc1, 0xd7, 0xaa]
        );
    }

    #[test]
    fn an_ethernet_ii_send_goes_on_the_wire_from_the_adapters_address() {
        let (mut lan, wire) = port_with_wire();
        let block = unit_data_entry(0xE2C1_D700, [0xff; 6], 30, 30);
        let mut data = vec![0x08, 0x06];
        data.extend_from_slice(&[0x11; 28]);
        let cmd = crate::testing::fake_command(UNIT_DATA_SEND, &block, &data, ServiceSelector::new(0x20, 0x20));
        assert_eq!(lan.send_unit_data(&cmd), Outcome::Complete { status: STATUS_PORT_CLEAN.value() });
        let sent = wire.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(&sent[0][0..6], &[0xff; 6]);
        assert_eq!(&sent[0][6..12], &DEFAULT_MAC.value());
        assert_eq!(&sent[0][12..14], &[0x08, 0x06]);
        assert_eq!(sent[0].len(), 60, "padded to the minimum frame");
    }

    #[test]
    fn a_frame_for_the_adapter_goes_up_under_its_saps_correlator() {
        let (mut lan, wire) = port_with_wire();
        let mut frame = DEFAULT_MAC.value().to_vec();
        frame.extend_from_slice(&[2, 0, 0x0a, 0x63, 0, 1, 0x08, 0x06]);
        frame.extend_from_slice(&[0x22; 28]);
        wire.deliver(frame.clone());
        let mut other = vec![0x02, 0, 0, 0, 0, 9];
        other.extend_from_slice(&frame[6..]);
        wire.deliver(other);
        let out = lan.tick(1);
        assert_eq!(out.len(), 1, "the frame for another address is not taken");
        let b = &out[0].buffer[AUTOSEND_BLOCK_AT..AUTOSEND_BLOCK_AT + UNIT_DATA_RECEIVED_LEN.value()];
        assert_eq!(&b[0..4], &[0x00, 0x1c, 0x4d, 0x11]);
        assert_eq!(&b[8..12], &5u32.to_be_bytes());
        assert_eq!(&b[0x10..0x16], &[2, 0, 0x0a, 0x63, 0, 1]);
        assert_eq!(u16::from_be_bytes([b[0x1a], b[0x1b]]), 30);
        assert_eq!(out[0].conn, 8);
        assert_eq!(lan.frames_in, 1);
    }

    #[test]
    fn modify_saps_answers_a_result_record_per_entry_and_moves_a_registration() {
        let (mut b, port, llc, _) = line_up();
        // Open SAPs 04 and AA on the first data connection.
        let mut saps = vec![0u8; 2 * SAP_ENTRY_LEN];
        saps[0] = 0x04;
        saps[4..8].copy_from_slice(&1u32.to_be_bytes());
        saps[SAP_ENTRY_LEN] = 0xaa;
        saps[SAP_ENTRY_LEN + 4..SAP_ENTRY_LEN + 8].copy_from_slice(&3u32.to_be_bytes());
        let mut blk = counted_block(OPEN_SAPS, saps.len(), 2);
        blk[0..2].copy_from_slice(&0x28u16.to_be_bytes());
        blk.resize(0x28, 0);
        b.ring(llc, &blk, &saps, &[(crate::testing::IN[0].0, 0x12c)]).completed();
        // A second data connection registers for AA's unit data, and names 04 without the
        // register bit (registration 0x20, as ENDTCP's lines: nothing moves).
        let other = b.open_to(ServiceSelector::new(0x20, 0x20), crate::control::FIRST_ACTIVATION_ID + 1, 0x0001_c00e);
        let mut m = vec![0u8; 2 * SAP_ENTRY_LEN];
        m[0] = 0x80;
        m[3] = 0xa0;
        m[4..8].copy_from_slice(&(SAP_HANDLE_PREFIX.value() | 0xaa).to_be_bytes());
        m[SAP_ENTRY_LEN] = 0x80;
        m[SAP_ENTRY_LEN + 3] = 0x20;
        m[SAP_ENTRY_LEN + 4..SAP_ENTRY_LEN + 8].copy_from_slice(&(SAP_HANDLE_PREFIX.value() | 0x04).to_be_bytes());
        let a = b.ring(other, &counted_block(MODIFY_SAPS, m.len(), 2), &m, &[(crate::testing::IN[0].0, 0x12c)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), [0, 0, 0, 0, 0, 0, 0xcc, 0x0f, 0, 0, 0, 2, 0, 0, 0, 0]);
        let got = filled(&b, MODIFY_SAPS);
        assert_eq!(
            &got[..2 * SAP_RESULT_LEN],
            &[0, 0, 0, 0, 0, 0, 0, 3, 0xe2, 0xc1, 0xd7, 0xaa, 0, 0, 0, 0, 0, 0, 0, 1, 0xe2, 0xc1, 0xd7, 0x04]
        );
        let p = port.borrow();
        let conn_of = |sap: u8| p.saps.iter().find(|s| s.sap == sap).unwrap().conn;
        assert_eq!(conn_of(0xaa), other, "AA's frames now go up on the registering connection");
        assert_eq!(conn_of(0x04), llc, "04's stay where they were");
    }

    #[test]
    fn close_saps_by_handle_and_all_at_once_as_the_line_varies_off() {
        let (mut b, port, llc, _) = line_up();
        let mut saps = vec![0u8; 3 * SAP_ENTRY_LEN];
        for (i, (sap, corr)) in [(0x04u8, 1u32), (0xaa, 3), (0x00, 5)].iter().enumerate() {
            saps[i * SAP_ENTRY_LEN] = *sap;
            saps[i * SAP_ENTRY_LEN + 4..i * SAP_ENTRY_LEN + 8].copy_from_slice(&corr.to_be_bytes());
        }
        let mut blk = counted_block(OPEN_SAPS, saps.len(), 3);
        blk[0..2].copy_from_slice(&0x28u16.to_be_bytes());
        blk.resize(0x28, 0);
        b.ring(llc, &blk, &saps, &[(crate::testing::IN[0].0, 0x12c)]).completed();
        // By handle: AA's, and one that names no open SAP.
        let mut h = (SAP_HANDLE_PREFIX.value() | 0xaa).to_be_bytes().to_vec();
        h.extend_from_slice(&(SAP_HANDLE_PREFIX.value() | 0x12).to_be_bytes());
        let a = b.ring(llc, &counted_block(CLOSE_SAPS, 8, 2), &h, &[(crate::testing::IN[0].0, 0x12c)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), [0, 0, 0, 0, 0, 0, 0xcc, 0x0e, 0, 0, 0, 2, 0, 0, 0, 0]);
        let got = filled(&b, CLOSE_SAPS);
        assert_eq!(&got[..12], &[0, 0, 0, 0, 0, 0, 0, 3, 0xe2, 0xc1, 0xd7, 0xaa]);
        assert_eq!(&got[12..24], &[0x33, 0, 0x2a, 0xa9, 0, 0, 0, 0, 0xe2, 0xc1, 0xd7, 0x12]);
        assert_eq!(port.borrow().saps.len(), 2);
        // Vary off: count 0xffff, no DATA-OUT -- every open SAP closes.
        let a = b.ring(llc, &counted_block(CLOSE_SAPS, 0, CLOSE_ALL_SAPS), &[], &[(crate::testing::IN[0].0, 0x12c)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), [0, 0, 0, 0, 0, 0, 0xcc, 0x0e, 0, 0, 0, 2, 0, 0, 0, 0]);
        let got = filled(&b, CLOSE_SAPS);
        assert_eq!(&got[..12], &[0, 0, 0, 0, 0, 0, 0, 1, 0xe2, 0xc1, 0xd7, 0x04]);
        assert_eq!(&got[12..24], &[0, 0, 0, 0, 0, 0, 0, 5, 0xe2, 0xc1, 0xd7, 0x00]);
        assert!(port.borrow().saps.is_empty());
        // A count that disagrees with the DATA-OUT length is not decoded.
        let a = b.ring(llc, &counted_block(CLOSE_SAPS, 8, 1), &h, &[(crate::testing::IN[0].0, 0x12c)]);
        assert!(a.halted().contains("close-SAPs block not as decoded"));
    }

    #[test]
    fn an_ethernet_ii_send_shorter_than_its_type_field_halts() {
        let (mut lan, wire) = port_with_wire();
        let block = unit_data_entry(0xE2C1_D700, [0xff; 6], 1, 1);
        let cmd = crate::testing::fake_command(UNIT_DATA_SEND, &block, &[0x08], ServiceSelector::new(0x20, 0x20));
        match lan.send_unit_data(&cmd) {
            Outcome::Halt(why) => assert!(why.contains("less than its type field"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert!(wire.sent.borrow().is_empty());
    }

    #[test]
    fn modify_saps_answers_a_handle_that_names_no_sap_as_not_open() {
        let (mut b, _, llc, _) = line_up();
        let mut m = vec![0u8; SAP_ENTRY_LEN];
        m[0] = 0x80;
        m[3] = 0xa0;
        m[4..8].copy_from_slice(&(SAP_HANDLE_PREFIX.value() | 0x42).to_be_bytes());
        let a = b.ring(llc, &counted_block(MODIFY_SAPS, m.len(), 1), &m, &[(crate::testing::IN[0].0, 0x12c)]);
        assert_eq!(a.completed(), SAP_NOT_OPEN.value(), "the last entry's status");
        let got = filled(&b, MODIFY_SAPS);
        assert_eq!(&got[..SAP_RESULT_LEN], &[0x33, 0, 0x2a, 0xa9, 0, 0, 0, 0, 0xe2, 0xc1, 0xd7, 0x42]);
    }

    #[test]
    fn closing_all_saps_when_more_are_open_than_one_answer_holds_halts() {
        let (mut b, port, llc, _) = line_up();
        for sap in 0..(SAP_BATCH_MAX.value() as u8 + 1) {
            port.borrow_mut().saps.push(Sap { sap: sap * 2, kind: 1, flags: SAP_OWNS_UNIT_DATA, correlator: sap as u32, conn: llc, stats: SapStats::default() });
        }
        let a = b.ring(llc, &counted_block(CLOSE_SAPS, 0, CLOSE_ALL_SAPS), &[], &[(crate::testing::IN[0].0, 0x12c)]);
        assert!(a.halted().contains("more result records than one command answers"), "{}", a.halted());
    }

    #[test]
    fn a_unit_data_send_with_a_real_handle_goes_out_on_that_sap_and_is_counted() {
        let (mut lan, wire) = port_with_wire();
        let mut e = unit_data_entry(SAP_HANDLE_PREFIX.value() | 0xaa, [2, 0, 0, 0, 0, 7], 0, 10);
        e[0x12] = 0xaa;
        let data = [0x5a; 10];
        let cmd = crate::testing::fake_command(UNIT_DATA_SEND, &e, &data, ServiceSelector::new(0x20, 0x20));
        assert_eq!(lan.send_unit_data(&cmd), Outcome::Complete { status: STATUS_PORT_CLEAN.value() });
        let sent = wire.sent.borrow();
        assert_eq!(&sent[0][12..17], &[0, 13, 0xaa, 0xaa, 0x03], "802.3, LLC UI from SAP AA to AA");
        assert_eq!(&sent[0][17..27], &data);
        let aa = lan.saps.iter().find(|s| s.sap == 0xaa).unwrap().stats;
        assert_eq!((aa.frames_sent, aa.bytes_sent), (1, 10), "the bytes less the LLC header");
        let tu = lan.saps.iter().find(|s| s.sap == SAP_TYPE_USER).unwrap().stats;
        assert_eq!(tu.frames_sent, 0);
    }

    #[test]
    fn unit_data_on_a_handle_of_no_open_sap_or_handle_zero_halts_and_sends_nothing() {
        let (mut lan, wire) = port_with_wire();
        let good = unit_data_entry(SAP_HANDLE_PREFIX.value() | SAP_TYPE_USER as u32, [0xff; 6], 30, 30);
        let mut data = vec![0x08, 0x06];
        data.extend_from_slice(&[0x11; 28]);
        for (handle, why) in [
            (0u32, "handle 0 (no SAP's)"),
            (SAP_HANDLE_PREFIX.value() | 0x12, "which is no open SAP's"),
            (0x1234_5600, "which is no open SAP's"),
        ] {
            // A good entry first: nothing of a command the port halts on goes out.
            let mut block = good.clone();
            block.extend(unit_data_entry(handle, [0xff; 6], 30, 30));
            let two = [data.clone(), data.clone()].concat();
            let cmd = crate::testing::fake_command(UNIT_DATA_SEND, &block, &two, ServiceSelector::new(0x20, 0x20));
            match lan.send_unit_data(&cmd) {
                Outcome::Halt(w) => assert!(w.contains(why) && w.contains("not known"), "{handle:#x}: {w}"),
                other => panic!("{handle:#x}: {other:?}"),
            }
        }
        assert!(wire.sent.borrow().is_empty());
        assert_eq!(lan.frames_out, 0);
    }

    #[test]
    fn modify_saps_quoting_handle_zero_answers_it_not_open_and_ends_with_its_status() {
        let (mut b, port, llc, _) = line_up();
        open_type_user(&mut b, llc);
        let other = b.open_to(ServiceSelector::new(0x20, 0x20), crate::control::FIRST_ACTIVATION_ID + 1, 0x0001_c00e);
        let mut m = vec![0u8; 2 * SAP_ENTRY_LEN];
        m[0] = 0x80;
        m[3] = 0xa0;
        m[4..8].copy_from_slice(&(SAP_HANDLE_PREFIX.value() | 0xaa).to_be_bytes());
        m[SAP_ENTRY_LEN] = 0x80;
        m[SAP_ENTRY_LEN + 3] = 0xa0;
        // The entries are taken in order: AA's registration moves; handle 0 is
        // answered {0x33002aa9, 0, 0}, and the command ends with the last entry's status.
        let a = b.ring(other, &counted_block(MODIFY_SAPS, m.len(), 2), &m, &[(crate::testing::IN[0].0, 0x12c)]);
        assert_eq!(refused_with(a), (0x3300_2aa9, response_blob(MODIFY_SAPS, [0, 2, 0])));
        let got = filled(&b, MODIFY_SAPS);
        assert_eq!(&got[SAP_RESULT_LEN..2 * SAP_RESULT_LEN], &[0x33, 0, 0x2a, 0xa9, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(port.borrow().saps.iter().find(|s| s.sap == 0xaa).unwrap().conn, other, "AA's registration moved");
    }

    #[test]
    fn unit_data_that_is_not_as_decoded_halts_and_sends_nothing() {
        let (mut lan, wire) = port_with_wire();
        let good = unit_data_entry(SAP_HANDLE_PREFIX.value() | SAP_TYPE_USER as u32, [0xff; 6], 30, 30);
        let mut bad_entry = good.clone();
        bad_entry[1] = 0x1b;
        let data = [0x08u8; 30];
        for (block, data, why) in [
            (good[..UNIT_DATA_ENTRY_LEN - 1].to_vec(), &data[..], "is not whole entries"),
            (Vec::new(), &data[..], "is not whole entries"),
            (bad_entry, &data[..], "entry not as decoded"),
            (good.clone(), &data[..10], "asks 0x1e bytes of 0xa left"),
        ] {
            let cmd = crate::testing::fake_command(UNIT_DATA_SEND, &block, data, ServiceSelector::new(0x20, 0x20));
            match lan.send_unit_data(&cmd) {
                Outcome::Halt(w) => assert!(w.contains(why), "{why}: {w}"),
                other => panic!("{why}: {other:?}"),
            }
        }
        assert!(wire.sent.borrow().is_empty());
    }

    #[test]
    fn sap_commands_that_are_not_as_decoded_halt_and_change_nothing() {
        let (mut b, port, llc, _) = line_up();
        let room = [(crate::testing::IN[0].0, 0x12c)];
        // 0x0c0d: the length is not the DATA-OUT's, the count is not the length's, more than 25.
        let e = vec![0u8; SAP_ENTRY_LEN];
        for (len, count, out) in [
            (SAP_ENTRY_LEN, 1u16, vec![0u8; 2 * SAP_ENTRY_LEN]),
            (SAP_ENTRY_LEN, 2, e.clone()),
            (26 * SAP_ENTRY_LEN, 26, vec![0u8; 26 * SAP_ENTRY_LEN]),
        ] {
            let why = b.ring(llc, &counted_block(OPEN_SAPS, len, count), &out, &room).halted().to_string();
            assert!(why.contains("open-SAPs block names"), "{why}");
        }
        assert!(port.borrow().saps.is_empty());
        open_type_user(&mut b, llc);
        // 0x0c0f: no entry, more than 25, DATA-OUT shorter than the entries.
        for (count, out) in [(0u16, e.clone()), (26, vec![0u8; 26 * SAP_ENTRY_LEN]), (2, e.clone())] {
            let why = b.ring(llc, &counted_block(MODIFY_SAPS, out.len(), count), &out, &room).halted().to_string();
            assert!(why.contains("modify-SAPs block not as decoded"), "{why}");
        }
        // 0x0c0e: a block of another length, a count over 25.
        let mut long = counted_block(CLOSE_SAPS, 4, 1);
        long.push(0);
        let why = b.ring(llc, &long, &[0; 4], &room).halted().to_string();
        assert!(why.contains("close-SAPs block not as decoded"), "{why}");
        let why = b.ring(llc, &counted_block(CLOSE_SAPS, 26 * 4, 26), &[0; 26 * 4], &room).halted().to_string();
        assert!(why.contains("close-SAPs block not as decoded"), "{why}");
        assert_eq!(port.borrow().saps.len(), 2, "nothing opened, moved or closed");
    }
}
