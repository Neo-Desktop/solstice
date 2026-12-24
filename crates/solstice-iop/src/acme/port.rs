//! The 2617 port at the system's boundary: what the CISC system asks the LAN IOP over IPCF when
//! a line is varied on, and what the IOP's LLC and MAC layers ask it back.
//!
//! The whole network stack of the IOP is replaced here, so no `0x039x` record ever reaches the
//! system: the link ([`AcmeLink`]) is driven by calls.  The system's side of the
//! exchange, in order:
//!
//! 1. `0x0aa3` Activate on the IOP's control connection names the LLC program `a1000040`
//!    (block `+0x18`, again at `+0x24`) and the activation's name (20 bytes, DATA-OUT).  It is answered completed
//!    (`0x01000000`) with the activation id at reply-blob `+0` ([`AcmePort::activate`]).
//! 2. The LLC asks for its configuration: GetConfig `0x0aa2` naming the activation
//!    ([`get_config`]).  The answer's `+0x1e` names the layer below it in the same 16-byte
//!    form.  The IOP asks the system to activate that layer: `0x0aa1` naming it, on the
//!    control connection ([`activate_request`]).  The system activates it with its own
//!    `0x0aa3` (answered with the MAC's activation id), and the MAC asks for its configuration
//!    ([`AcmePort::config_answered`]).  The MAC configuration's `+0x00` is the line's adapter
//!    address (zero: the adapter's own).
//! 3. The system opens a connection to the activation (open pair `0001/0001`, the activation
//!    id at open `+0x0e`): the LLC connection.  The link comes up as the LAP initializes
//!    (`Ready`), and the port tells the system it is operational on that connection
//!    ([`port_status`]: the IOP status `0x4d1a`, type 5, code `0x12002000`).
//! 4. A command on the LLC connection whose record is not decoded yet halts with its bytes and
//!    the link's state ([`AcmePort::command`]) -- never handed to the Bali port's decoder.
//! 5. `0x0aa4` Deactivate ends it ([`AcmePort::deactivate`]).

use solstice_bus::declared::Declared;

use crate::lan::stations::{is_station_command, StationPort, StationSap, Stations};
use solstice_bus::ioa::{Command, Outcome, Reply};
use solstice_bus::rrcb::DataIn;
use solstice_devices::ethernet::MAX_FRAME;

use super::link::AcmeLink;
use super::ip::{self, AcmeIp, Taken};
use crate::lan as ip_assist;

/// The Activate's completion: byte 0 = 1, a completed activation.
pub const ACTIVATED: Declared<u32> = Declared::new(0x0100_0000, "required — the system takes an Activate as done only with status byte 0 = 1; with 0 it opens nothing to the activation");
/// The activation id the port gives its LLC's activation.
pub const ACTIVATION_ID: Declared<u32> = Declared::new(0x0001_0001, "declared — the 2617's activation id; any nonzero id works, the system names the activation by it in its open (+0x0e)");
/// GetConfig: the IOP layer's request for its configuration, on the IOP control connection.
pub const GET_CONFIG: Declared<u16> = Declared::new(0x0aa2, "required — the IOP layer's request for its configuration; the system answers it with the line description's configuration for the layer named");
/// How many configuration bytes a layer lends room for.
pub const CONFIG_ASKED: Declared<u16> = Declared::new(0x100, "declared — the DATA-IN a 2617 layer lends its GetConfig; the system writes 0x42 bytes for the LLC, 0x76 for the MAC");
/// The IOP status the port sends on the LLC connection once it is up.
pub const STATUS_COMMAND: Declared<u16> = Declared::new(0x4d1a, "required — the IOP's status to the system on a layer's connection");
pub const STATUS_LEN: Declared<u16> = Declared::new(0x1c, "required — the LLC's status block is 0x1c bytes");
pub const STATUS_TYPE: Declared<u16> = Declared::new(5, "required — status type 5, the port's state");
pub const PORT_OPERATIONAL: Declared<u32> = Declared::new(0x1200_2000, "required — the port-operational code the system accepts on the LLC connection (it answers with a positive response); 0x12001000 there makes it close the connection");
/// The status of an adapter whose link went down, on the MAC's data connection (or the LLC's):
/// any code but the few the system knows as the port's state fails the line, as the RISC port's
/// failed adapter does.
pub const LINK_FAILED: Declared<u32> = Declared::new(
    0x5300_1a80,
    "declared — the RISC port's failed-adapter code (0x53001a80); on the MAC's data connection or the LLC's the system fails the line (recovery pending, an inquiry to the operator) and closes the port's connections; 0x12001000, 0x12002001, 0x12002a00, 0x12002bf0 on the LLC connection change nothing",
);
/// The status of an LLC open while the link is down, in place of [`PORT_OPERATIONAL`].
pub const PORT_FAILED: Declared<u32> = Declared::new(
    0x5300_2ac0,
    "declared — the RISC port's failed-bring-up code (0x53002ac0), in place of 0x12002000 when the line is varied on while the link is down",
);
/// The IOP's request that the system activate a layer by its name.
pub const ACTIVATE_REQUEST: Declared<u16> = Declared::new(0x0aa1, "required — the IOP's request on its control connection that the system activate the layer it names (+6 the name's length, 16; +8 the name); the system's 0x0aa3 for that layer follows");
pub const ACTIVATE_REQUEST_LEN: Declared<u16> = Declared::new(0x18, "required — the 0x0aa1 record is 0x18 bytes");
/// The system's completion of a `0x0aa1` it took: status `0x01010000`, the reply page's `+0` the
/// activation id it gave the layer (the system's own `0x0aa3` for it comes first).
pub const ACTIVATE_REQUEST_DONE: Declared<u32> = Declared::new(0x0101_0000, "observed — the status the system completes an accepted 0x0aa1 with (form 02), its reply page +0 the layer's activation id");
/// The activation id the port gives the MAC's activation.
pub const MAC_ACTIVATION_ID: Declared<u32> = Declared::new(0x0001_0002, "declared — the 2617's id for the MAC layer's activation; any nonzero id other than the LLC's");
/// The MAC's operational status, and the connection it goes on.
pub const MAC_OPERATIONAL: Declared<u32> = Declared::new(0x1200_1000, "required — the MAC-operational code: once per MAC activation, on the MAC's data connection after its open; never on its 1/1 connection (refused there, 0x03010000), the LLC's or the control connection");
pub const MAC_DATA_PAIR: Declared<u16> = Declared::new(0x0003, "observed — the open pair of the MAC's data connection (0003/0003), the open the system makes after the LLC's data connection (0080/0080) is up");
/// Steps after the open's op-end the status follows.
pub const STATUS_AFTER: Declared<u64> = Declared::new(300, "declared — guest steps from the LLC connection's op-end to the port's status");

/// `0x0c0d` on the LLC's connection: open the line's service access points, all at once.  The
/// system's record is the RISC port's: block `+4 u16` the DATA-OUT length, `+6 u16` the entry
/// count; DATA-OUT that many 0x14-byte entries `{+0 SAP, +1 type, +2 u16 flags, +4 u32 the
/// system's correlator}`.  Answered as the RISC port answers it: a 0x0c-byte result record per
/// entry in DATA-IN `{+0 u32 0 (open), +4 the correlator, +8 the SAP's handle}`, status 0, and
/// the reply blob `00000000 0000 cc0d 0000 <count> 00000000`.
pub const OPEN_SAPS: u16 = 0x0c0d;
pub const SAP_ENTRY_LEN: usize = 0x14;
pub const SAP_RESULT_LEN: usize = 0x0c;
/// A SAP's handle: EBCDIC "SAP" and the SAP byte, as the RISC port gives it.
pub const SAP_HANDLE_PREFIX: Declared<u32> = Declared::new(0xE2C1_D700, "declared — a SAP's handle is EBCDIC \"SAP\" and the SAP byte (the RISC port's); the system quotes it back");

/// `0x0c31`: read the MAC's configuration.  The system's record is the RISC port's (block 0x0c
/// bytes, `+4 u16` the length asked, 0xb8) and so is the answer: 0xb8 bytes of DATA-IN -- `+0`
/// the burned-in address, `+6` the address in use, from `+0x42` the line's MAC configuration
/// as the system answered the MAC's GetConfig, `+0xa4`/`+0xa5` the duplex and speed the link
/// runs at, `+0xb6` 0x001e -- status 0, the blob `00000000 0000 cc31 0000 0000 00000000`.
pub const READ_MAC_CONFIG: u16 = 0x0c31;
pub const MAC_CONFIG_LEN: usize = 0xb8;
pub const MAC_CONFIG_CONFIGURED_AT: usize = 0x42;
/// The 2617 runs 10 Mbps, half duplex: `+0xa4` 0, `+0xa5` 0.
pub const LINK_MODE: Declared<(u8, u8)> = Declared::new((0, 0), "declared — the 2617 is a 10 Mbps adapter: half duplex (0), 10 Mbps (0) in the MAC configuration's in-use bytes");

/// One open service access point: the SAP, its type, flags and the system's correlator, and the
/// connection that opened it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcmeSap {
    pub sap: u8,
    pub kind: u8,
    pub flags: u16,
    pub correlator: u32,
    pub conn: u32,
    /// What a connection registered for with `0x0c0f`: 0x20 unit data, 0x40 station events;
    /// and the connection.
    pub registered: u8,
    pub reg_conn: u32,
}

/// The `0x0c0d` record's SAPs, or why it is not one the port takes.
pub fn sap_entries(block: &[u8], data_out: &[u8], conn: u32) -> Result<Vec<AcmeSap>, String> {
    let (len, count) = match block.get(4..8) {
        Some(b) => (u16::from_be_bytes([b[0], b[1]]) as usize, u16::from_be_bytes([b[2], b[3]]) as usize),
        None => return Err("a short block".into()),
    };
    if len != count * SAP_ENTRY_LEN || data_out.len() < len {
        return Err(format!("{count} entries in {len:#x} bytes, DATA-OUT {:#x}", data_out.len()));
    }
    Ok(data_out[..len]
        .chunks(SAP_ENTRY_LEN)
        .map(|e| AcmeSap { sap: e[0], kind: e[1], flags: u16::from_be_bytes([e[2], e[3]]), correlator: u32::from_be_bytes([e[4], e[5], e[6], e[7]]), conn, registered: 0, reg_conn: 0 })
        .collect())
}

/// `0x0c0e`: close SAPs.  The RISC port's record (an 8-byte block, `+4 u16` DATA-OUT length,
/// `+6 u16` count: that many u32 handles in DATA-OUT, or `0xffff` and none for every open SAP --
/// the vary-off's form) and answer (a result record per SAP closed, status 0, the blob with
/// `0xcc0e` and the count).  A handle naming no open SAP gets [`SAP_NOT_OPEN`] in its record.
pub const CLOSE_SAPS: u16 = 0x0c0e;
pub const CLOSE_ALL_SAPS: u16 = 0xffff;
pub const SAP_NOT_OPEN: Declared<u32> = Declared::new(0x3300_2aa9, "declared — the RISC port's status for a handle that names no open SAP; the system names only open ones");

/// The handles a `0x0c0e` closes (every open SAP's for the close-all form), or why not.
pub fn close_handles(block: &[u8], data_out: &[u8], open: &[AcmeSap]) -> Result<Vec<u32>, String> {
    if block.len() != 8 {
        return Err(format!("a {:#x}-byte block", block.len()));
    }
    let (len, count) = (u16::from_be_bytes([block[4], block[5]]) as usize, u16::from_be_bytes([block[6], block[7]]));
    if count == CLOSE_ALL_SAPS {
        return Ok(open.iter().map(|s| SAP_HANDLE_PREFIX.value() | s.sap as u32).collect());
    }
    if len != count as usize * 4 || data_out.len() < len {
        return Err(format!("{count} handles in {len:#x} bytes, DATA-OUT {:#x}", data_out.len()));
    }
    Ok(data_out[..len].chunks(4).map(|h| u32::from_be_bytes([h[0], h[1], h[2], h[3]])).collect())
}

/// `0x0c0f`: (de)register the issuing connection for a SAP's events.  The RISC port's record:
/// block `0008 0c0f <DATA-OUT length> <count>`; 0x14-byte entries `{+0 flags (0x80 change
/// registrations), +3 registration (0x80 register, else deregister; 0x40 station events, 0x20
/// unit data), +4 u32 the SAP's handle}`.  STRTCP registers SAPs AA and 00 for unit data
/// (`80 .. .. a0`), ENDTCP deregisters them (`80 .. .. 20`).  Answered as `0x0c0d`: a result
/// record per entry (status 0, the SAP's correlator, the handle), status 0, the blob with
/// `0xcc0f` and the count; a handle naming no open SAP gets [`SAP_NOT_OPEN`] and ends the command
/// with that status.
///
/// The CISC system's record (V3R2 STRTCP): the block is 0x28 bytes, zero past `+8`, and the
/// length field is the whole DATA-OUT, room for five entries (0x64), the count saying how many
/// are used (2); the room past the used entries is zero.  Both shapes are taken; anything else
/// is refused.
pub const MODIFY_SAPS: u16 = 0x0c0f;
pub const REGISTRATION_BITS: u8 = 0x60;

/// Apply a `0x0c0f`'s entries to `open` for connection `conn`: the result records and the
/// status the command ends with (its last entry's).
pub fn modify_saps(block: &[u8], data_out: &[u8], open: &mut [AcmeSap], conn: u32) -> Result<(Vec<u8>, u32, usize), String> {
    let (len, count) = match block.get(4..8) {
        Some(b) => (u16::from_be_bytes([b[0], b[1]]) as usize, u16::from_be_bytes([b[2], b[3]]) as usize),
        None => return Err("a short block".into()),
    };
    let used = count * SAP_ENTRY_LEN;
    let padded = |b: &[u8]| b.iter().all(|&x| x == 0);
    let shape = block.len() >= 8
        && padded(&block[8..])
        && count != 0
        && len >= used
        && len % SAP_ENTRY_LEN == 0
        && data_out.len() >= len
        && padded(&data_out[used..len]);
    if !shape {
        return Err(format!("{count} entries in {len:#x} bytes, block {:#x}, DATA-OUT {:#x}", block.len(), data_out.len()));
    }
    let len = used;
    let mut r = vec![0u8; count * SAP_RESULT_LEN];
    let mut last = 0;
    for (i, e) in data_out[..len].chunks(SAP_ENTRY_LEN).enumerate() {
        let handle = u32::from_be_bytes([e[4], e[5], e[6], e[7]]);
        let out = &mut r[i * SAP_RESULT_LEN..(i + 1) * SAP_RESULT_LEN];
        out[8..12].copy_from_slice(&handle.to_be_bytes());
        match open.iter_mut().find(|s| SAP_HANDLE_PREFIX.value() | s.sap as u32 == handle) {
            Some(s) => {
                if e[0] & 0x80 != 0 {
                    let bits = e[3] & REGISTRATION_BITS;
                    if e[3] & 0x80 != 0 {
                        s.registered |= bits;
                        s.reg_conn = conn;
                    } else {
                        s.registered &= !bits;
                    }
                }
                out[4..8].copy_from_slice(&s.correlator.to_be_bytes());
                last = 0;
            }
            None => {
                out[0..4].copy_from_slice(&SAP_NOT_OPEN.value().to_be_bytes());
                last = SAP_NOT_OPEN.value();
            }
        }
    }
    Ok((r, last, count))
}

/// `0x0d11`: send frames on SAPs.  The RISC port's record: the block is 0x1a-byte entries back
/// to back, the frames' data back to back in DATA-OUT in the same order.  Entry `{+0 u16 0x001a,
/// +2 u16 0x0d11, +4 u16 the Ethernet-II byte count (type and payload), +8 u32 the SAP's handle,
/// +0x0c 6 bytes destination, +0x12 DSAP, +0x16 u16 routing-information length, +0x18 u16 the
/// data length}`.  The Ethernet-II type user's (SAP 00) frame is its data after the addresses;
/// another SAP's is 802.3 with an LLC UI header `{DSAP, the SAP, 0x03}`.  Completed with status 0.
pub const UNIT_DATA_SEND: u16 = 0x0d11;
pub const UNIT_DATA_ENTRY_LEN: usize = 0x1a;
/// The Ethernet-II type user's SAP.
pub const SAP_TYPE_USER: u8 = 0x00;
/// The SNAP SAP.
pub const SNAP_SAP: u8 = 0xaa;

/// The frames a `0x0d11` sends from station `mac` for connection `conn`, each with a line for the
/// trace; or why the record is not one the port takes.  SAP AA's IPX packet behind the SNAP
/// header from a connection holding the type user's unit data and not SAP AA's -- an `*ETHNTW`
/// circuit's -- goes out as raw 802.3 ([`super::ipx::RAW_8023`]).
///
/// A 2625's entries name handle 0 (OS/400 V2 learns no handle): the SAP the sending connection
/// holds unit data for, which must be one (an `*ETHV2` line's SAP 00): with more than one the
/// record is not taken.
pub fn unit_data_frames(block: &[u8], data_out: &[u8], open: &[AcmeSap], mac: &[u8; 6], conn: u32, card: super::LanCard) -> Result<Vec<(Vec<u8>, String)>, String> {
    let holds = |sap: u8| open.iter().any(|s| s.sap == sap && s.registered & 0x20 != 0 && s.reg_conn == conn);
    let raw_sender = holds(SAP_TYPE_USER) && !holds(SNAP_SAP);
    if block.is_empty() || block.len() % UNIT_DATA_ENTRY_LEN != 0 {
        return Err(format!("a {:#x}-byte block is not whole entries", block.len()));
    }
    let mut data = data_out;
    let mut frames = Vec::new();
    for e in block.chunks(UNIT_DATA_ENTRY_LEN) {
        let be16 = |o: usize| u16::from_be_bytes([e[o], e[o + 1]]) as usize;
        if be16(0) != UNIT_DATA_ENTRY_LEN || be16(2) != UNIT_DATA_SEND as usize {
            return Err(format!("an entry {} not as decoded", hex(e)));
        }
        let handle = u32::from_be_bytes([e[8], e[9], e[10], e[11]]);
        let by_handle = open.iter().find(|s| SAP_HANDLE_PREFIX.value() | s.sap as u32 == handle).map(|s| s.sap);
        let sap = match by_handle {
            Some(sap) => sap,
            None if handle == 0 && card == super::LanCard::C2625 => {
                // the SAP the connection holds unit data on: one, or the entry is not one the
                // port can place (the framing and the length field are the SAP's)
                let held: Vec<u8> = open.iter().filter(|s| s.registered & 0x20 != 0 && s.reg_conn == conn).map(|s| s.sap).collect();
                match held[..] {
                    [sap] => sap,
                    [] => return Err(format!("an entry names handle 0, and connection {conn} holds unit data on no SAP")),
                    _ => return Err(format!("an entry names handle 0, and connection {conn} holds unit data on SAPs {}: which one it means is not decoded", held.iter().map(|s| format!("{s:02x}")).collect::<Vec<_>>().join(" and "))),
                }
            }
            None => return Err(format!("an entry names handle {handle:#010x}, no open SAP's")),
        };
        let n = if sap == SAP_TYPE_USER { be16(4) } else { be16(0x16) + be16(0x18) };
        if data.len() < n || (sap == SAP_TYPE_USER && n < 2) {
            return Err(format!("an entry for SAP {sap:02x} asks {n:#x} bytes of {:#x}", data.len()));
        }
        let (body, rest) = data.split_at(n);
        data = rest;
        if raw_sender && sap == SNAP_SAP && e[0x12] == SNAP_SAP {
            if let Some(f) = super::ipx::raw_out(&e[0x0c..0x12], mac, body) {
                frames.push((f, "SAP aa as raw 802.3".to_string()));
                continue;
            }
        }
        let mut f = Vec::with_capacity(14 + n + 3);
        f.extend_from_slice(&e[0x0c..0x12]);
        f.extend_from_slice(mac);
        let what = if sap == SAP_TYPE_USER {
            f.extend_from_slice(body);
            format!("SAP 00 type {}", hex(&body[..2]))
        } else {
            f.extend_from_slice(&((n + 3) as u16).to_be_bytes());
            f.extend_from_slice(&[e[0x12], sap, 0x03]);
            f.extend_from_slice(body);
            format!("SAP {sap:02x} to DSAP {:02x}", e[0x12])
        };
        frames.push((f, what));
    }
    Ok(frames)
}

/// `0x4d11`: a frame received on a SAP, IOP-originated on the connection that owns the SAP's
/// unit data, the frame's data (from the Ethernet-II type field, or after the LLC header) its
/// data.  The RISC port's block: `+0 u16 0x001c, +2 u16 0x4d11, +4 u16 the data length, +8 u32
/// the SAP's correlator, +0x10 6 bytes source, +0x16 SSAP (0 for Ethernet II), +0x18 u16
/// routing-information length, +0x1a u16 the data length`.
pub const UNIT_DATA_RECEIVED: u16 = 0x4d11;
pub const UNIT_DATA_RECEIVED_LEN: usize = 0x1c;

/// What a frame the wire delivered goes up as: the `0x4d11` block, its data and the IOP's id of
/// the connection that takes it -- or why it goes up on none.
pub fn received(frame: &[u8], open: &[AcmeSap], mac: &[u8; 6]) -> Result<(Vec<u8>, Vec<u8>, u32), &'static str> {
    if frame.len() < 14 || frame.len() > 1514 {
        return Err("not a frame the adapter takes");
    }
    if &frame[0..6] != mac && frame[0] & 1 == 0 {
        return Err("not for this adapter");
    }
    let tl = u16::from_be_bytes([frame[12], frame[13]]) as usize;
    let (sap, ssap, data) = if tl >= 0x0600 {
        (SAP_TYPE_USER, 0u8, &frame[12..])
    } else {
        if frame.len() < 17 || 14 + tl > frame.len() || tl < 3 || frame[16] & 0xef != 0x03 {
            return Err("an 802.2 header that is no UI");
        }
        (frame[14], frame[15], &frame[17..14 + tl])
    };
    let Some(s) = open.iter().find(|s| s.sap == sap) else { return Err("no open SAP takes it") };
    let conn = if s.registered & 0x20 != 0 {
        s.reg_conn
    } else if s.flags & 0x0020 != 0 {
        s.conn
    } else {
        return Err("no connection owns the SAP's unit data");
    };
    let n = data.len();
    let mut b = vec![0u8; UNIT_DATA_RECEIVED_LEN];
    b[0..2].copy_from_slice(&(UNIT_DATA_RECEIVED_LEN as u16).to_be_bytes());
    b[2..4].copy_from_slice(&UNIT_DATA_RECEIVED.to_be_bytes());
    b[4..6].copy_from_slice(&(n as u16).to_be_bytes());
    b[8..12].copy_from_slice(&s.correlator.to_be_bytes());
    b[0x10..0x16].copy_from_slice(&frame[6..12]);
    b[0x16] = ssap & 0xfe;
    b[0x1a..0x1c].copy_from_slice(&(n as u16).to_be_bytes());
    Ok((b, data.to_vec(), conn))
}

/// The result records for `saps`, and the reply blob naming how many.
pub fn sap_results(saps: &[AcmeSap]) -> (Vec<u8>, [u8; 16]) {
    let mut r = vec![0u8; saps.len() * SAP_RESULT_LEN];
    for (i, s) in saps.iter().enumerate() {
        let e = &mut r[i * SAP_RESULT_LEN..(i + 1) * SAP_RESULT_LEN];
        e[4..8].copy_from_slice(&s.correlator.to_be_bytes());
        e[8..12].copy_from_slice(&(SAP_HANDLE_PREFIX.value() | s.sap as u32).to_be_bytes());
    }
    let mut blob = [0u8; 16];
    blob[6..8].copy_from_slice(&(OPEN_SAPS | 0xc000).to_be_bytes());
    blob[10..12].copy_from_slice(&(saps.len() as u16).to_be_bytes());
    (r, blob)
}

/// The Activate block's `+0x18`: the logical program activated.
pub const ACTIVATE_PROGRAM_AT: usize = 0x18;
/// The LLC configuration's `+0x1e`: the length of the lower layer's name at `+0x20`.
pub const LOWER_NAME_LEN_AT: usize = 0x1e;
pub const LOWER_NAME_AT: usize = 0x20;
/// The MAC configuration's `+0x00`: the line's adapter address (zero: the adapter's own).
pub const MAC_ADDRESS_AT: usize = 0x00;
/// The MAC configuration's group addresses (`GRPADR`): `+0x09` how many, `+0x0a` the first, 6
/// bytes each, in the order they go on the wire -- the RISC port's layout
/// ([`crate::lan::config::off`]).  V3R2 sends `+0x06..+0x08` as `01 01 01`, the RISC system
/// `+0x08` 0; neither is read.  At most [`crate::lan::config::GROUPS_MAX`] are taken.
pub const MAC_GROUP_COUNT_AT: usize = crate::lan::config::off::GROUP_COUNT;
pub const MAC_GROUPS_AT: usize = crate::lan::config::off::GROUPS;

/// Whether `a` cannot be the station's address: a group address (bit 0x01 of its first byte,
/// the wire's order), bit 0x80 set, or all ones -- what the RISC port refuses
/// ([`crate::lan::config::ADDRESS_REFUSED`]); the system's line description lets none through.
pub fn address_unusable(a: &[u8; 6]) -> bool {
    a[0] & (crate::lan::config::GROUP_BIT | 0x80) != 0 || *a == [0xff; 6]
}

/// The group addresses a MAC configuration names, as many as it counts up to
/// [`crate::lan::config::GROUPS_MAX`]; and those of them that are not group addresses (all
/// ones, or the group bit clear), which the adapter does not join.
pub fn config_groups(config: &[u8]) -> (Vec<[u8; 6]>, Vec<[u8; 6]>) {
    let n = config.get(MAC_GROUP_COUNT_AT).map_or(0, |&n| n as usize).min(crate::lan::config::GROUPS_MAX.value());
    let all = (0..n).filter_map(|i| config.get(MAC_GROUPS_AT + 6 * i..MAC_GROUPS_AT + 6 * i + 6)).map(|b| [b[0], b[1], b[2], b[3], b[4], b[5]]);
    all.partition(|g| g[0] & crate::lan::config::GROUP_BIT != 0 && *g != [0xff; 6])
}

/// A GetConfig block naming `name` (up to 16 bytes from `+8`), asking for `asked` bytes.
pub fn get_config(name: &[u8], asked: u16) -> Vec<u8> {
    let mut b = vec![0u8; 0x1c];
    b[0..2].copy_from_slice(&0x1cu16.to_be_bytes());
    b[2..4].copy_from_slice(&GET_CONFIG.value().to_be_bytes());
    // +4 bit 0x80: the flag the system requires of a GetConfig
    b[4] = 0x80;
    b[6..8].copy_from_slice(&16u16.to_be_bytes());
    let n = name.len().min(16);
    b[8..8 + n].copy_from_slice(&name[..n]);
    b[0x18..0x1c].copy_from_slice(&(asked as u32).to_be_bytes());
    b
}

/// The `0x0aa1` block asking the system to activate the layer the LLC's configuration names:
/// at `+8` that configuration's 16-byte identifier of it (its `+0x20`), verbatim.  It is a
/// token, not a name to pad: its bytes 0-7 are the layer's name, byte 14 a one-based selector
/// of an entry in the system's table, bytes 8-13 compared with that entry's own (byte 15 kept,
/// not compared).  An identifier that does not match its entry -- the name blank-padded, say --
/// is refused with status `0x03150000`.
pub fn activate_request(name: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; ACTIVATE_REQUEST_LEN.value() as usize];
    b[0..2].copy_from_slice(&ACTIVATE_REQUEST_LEN.value().to_be_bytes());
    b[2..4].copy_from_slice(&ACTIVATE_REQUEST.value().to_be_bytes());
    b[6..8].copy_from_slice(&16u16.to_be_bytes());
    let n = name.len().min(16);
    b[8..8 + n].copy_from_slice(&name[..n]);
    b
}

/// The MAC's status block: 0x18 bytes (the LLC's is 0x1c), type 5, `code` at `+0x0c`.
pub const MAC_STATUS_LEN: Declared<u16> = Declared::new(0x18, "required — the MAC layer's 0x4d1a status block is 0x18 bytes, as the RISC port's MAC sends it");
pub fn mac_status(code: u32) -> Vec<u8> {
    let mut b = port_status(code);
    b.truncate(MAC_STATUS_LEN.value() as usize);
    b[0..2].copy_from_slice(&MAC_STATUS_LEN.value().to_be_bytes());
    b
}

/// The port's status block: `+0` length, `+2` command, `+6` type, `+0x0c` code.
pub fn port_status(code: u32) -> Vec<u8> {
    let mut b = vec![0u8; STATUS_LEN.value() as usize];
    b[0..2].copy_from_slice(&STATUS_LEN.value().to_be_bytes());
    b[2..4].copy_from_slice(&STATUS_COMMAND.value().to_be_bytes());
    b[6..8].copy_from_slice(&STATUS_TYPE.value().to_be_bytes());
    b[0x0c..0x10].copy_from_slice(&code.to_be_bytes());
    b
}

/// Which connection a request up goes on: the IOP's control connection, or the LLC connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpOn {
    Control,
    /// The LLC connection, by the system's own id of it (its open's `+4`).
    Llc(u32),
    /// The MAC's data connection, by the system's own id of it.
    Mac(u32),
    /// A connection by the IOP's own id of it (the system's id is looked up when it goes).
    Conn(u32),
}

/// What a request up is, so its answer is taken to the right place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpKind {
    LlcConfig,
    /// The `0x0aa1` asking the system to activate the layer below the LLC.
    ActivateLower,
    LowerConfig,
    PortStatus,
    /// The MAC's status on its data connection.
    MacStatus,
    /// A frame received on a SAP (`0x4d11`).
    UnitData,
    /// A datagram the IP assist received for the system (`0x4720`).
    Datagram,
    /// A communications-trace buffer (`0x4101`, the records in the machine's form).
    TraceData,
    /// A link station's record (`0x4d10`, `0x4d01`, `0x4c20`, `0x4d00`, ...), on the IOP's
    /// connection `.0`: the system's answer to a request goes back to the stations.
    Station(u32),
}

/// A request the port sends the system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpCall {
    pub on: UpOn,
    pub kind: UpKind,
    pub block: Vec<u8>,
    /// The data it carries to the system (a received frame's), if any.
    pub data: Vec<u8>,
    /// The DATA-IN it lends room for.
    pub data_in: u16,
    /// Steps after it is handed over that it is announced.
    pub after: u64,
}

/// The system's completion of a request the port sent: the bus transport's response message
/// (`+3` the form, `+4` the request id, `+8` the status word), the reply page as the system
/// left it, and the DATA-IN the request lent.  The forms are the RISC bus's names, not a proved
/// byte identity: `02`/`42` a completed response, `C2` an error completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiscCompletion {
    pub wire: [u8; 12],
    pub reply: Vec<u8>,
    pub data_in: Vec<u8>,
}

impl CiscCompletion {
    pub fn form(&self) -> u8 {
        self.wire[3]
    }
    pub fn request(&self) -> u32 {
        u32::from_be_bytes([self.wire[4], self.wire[5], self.wire[6], self.wire[7]])
    }
    pub fn status(&self) -> u32 {
        u32::from_be_bytes([self.wire[8], self.wire[9], self.wire[10], self.wire[11]])
    }
    /// The error completion form.
    pub fn error(&self) -> bool {
        self.form() == 0xc2
    }
    /// A completed response with status 0: the only completion the port takes as success.
    pub fn ok(&self) -> bool {
        matches!(self.form(), 0x02 | 0x42) && self.status() == 0
    }
    /// The reply page's nonzero byte ranges, `off..end` each.
    pub fn reply_nonzero(&self) -> Vec<(usize, usize)> {
        let mut v: Vec<(usize, usize)> = Vec::new();
        for (i, b) in self.reply.iter().enumerate() {
            if *b != 0 {
                match v.last_mut() {
                    Some(r) if r.1 == i => r.1 = i + 1,
                    _ => v.push((i, i + 1)),
                }
            }
        }
        v
    }
}

impl std::fmt::Display for CiscCompletion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let class = if self.error() { "ERROR completion" } else if self.ok() { "completed, status 0" } else { "completed with a NONZERO status" };
        let ranges = self.reply_nonzero().iter().map(|(a, b)| format!("{a:#04x}..{b:#04x}")).collect::<Vec<_>>().join(" ");
        write!(
            f,
            "form {:02x} request {} status {:08x} ({class}); message {}; reply page {} (nonzero: {}); DATA-IN {} bytes {}",
            self.form(),
            self.request(),
            self.status(),
            hex(&self.wire),
            hex(&self.reply),
            if ranges.is_empty() { "none".to_string() } else { ranges },
            self.data_in.len(),
            hex(&self.data_in[..self.data_in.len().min(0x80)])
        )
    }
}

/// The 2617 port: its activation, the configurations it fetched, its LLC connection, and the
/// link behind them.
/// What the port counted, for the end-of-run report and the panel's meters: the RISC port's
/// counters, by the same names ([`AcmePort::report`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcmeCounts {
    /// Frames the wire delivered.
    pub frames_in: u64,
    /// Frames the wire took.
    pub frames_out: u64,
    /// Frames the port could not send or take, as the RISC port's `frames_dropped` counts them:
    /// what the system sent that went nowhere (no wire, or the wire refused it), and what the
    /// wire delivered that the adapter takes no part of (no whole header, or longer than 1514
    /// bytes).
    pub frames_dropped: u64,
    /// Frames for another station.
    pub frames_ignored: u64,
    /// Frames for this station that no SAP, connection or the IP assist took.
    pub frames_discarded: u64,
    /// Of those, the frames discarded while a line was varied on (the port statistics' discards).
    pub rx_undelivered: u64,
    /// Looks at the wire, and those that found frames.
    pub looks: u64,
    pub looks_active: u64,
}

#[derive(Clone, Debug)]
pub struct AcmePort {
    pub link: AcmeLink,
    /// The adapter's own address (the burned-in one).
    pub adapter_mac: [u8; 6],
    /// The LLC's activation: its id and its name, while active.
    pub activation: Option<(u32, Vec<u8>)>,
    /// The layer below the LLC, as the LLC's configuration names it (16 bytes).
    pub lower_name: Option<Vec<u8>>,
    /// The MAC's activation: its id and its name, while active.
    pub mac_activation: Option<(u32, Vec<u8>)>,
    /// The IOP's id of a connection the system opened to the MAC's activation, and the system's.
    pub mac_conn: Option<(u32, u32)>,
    /// The MAC's status was sent for its present activation: at most once each, and never again
    /// after a completion that is not a success.
    pub mac_status_sent: bool,
    /// The open service access points (`0x0c0d`).
    pub saps: Vec<AcmeSap>,
    /// The IP assist (`0x0700`, `0x0710`, `0x0720`, `0x4720`).
    pub ip: AcmeIp,
    /// Frames the system sent (`0x0d11`), for the wire to take.
    pub tx: Vec<Vec<u8>>,
    pub llc_config: Option<Vec<u8>>,
    pub mac_config: Option<Vec<u8>>,
    /// The IOP's id of the LLC connection, and the system's.
    pub llc_conn: Option<(u32, u32)>,
    /// Requests up, for the envelope to deliver.
    pub up: Vec<UpCall>,
    /// The system completed the port's status with success (`None`: no status answered yet).
    pub status_taken: Option<bool>,
    /// Requests the system ended with an error or a nonzero status: what, and the completion.
    pub failed: Vec<(UpKind, CiscCompletion)>,
    pub notes: Vec<String>,
    /// The MIB-II counters a `0x0730` reads (tree 1): the frames the adapter took and was
    /// handed.
    pub mib: crate::lan::LlcMib,
    pub counts: AcmeCounts,
    /// The communications trace (`STRCMNTRC`), the RISC port's own; its records are the RISC
    /// system's unless the machine sets the CISC system's ([`crate::lan::trace::RecordForm`]).
    pub trace: crate::lan::trace::CommTrace,
    /// The link stations (SNA over LLC type 2), the RISC port's own ([`StationPort`]).
    pub stations: Stations,
    /// The IPX frames it carried and dropped ([`super::ipx`]).
    pub ipx: super::ipx::AcmeIpx,
    /// The wire's link is down (the host's machine watches it: [`AcmePort::link_changed`]).
    pub link_down: bool,
    /// The adapter failed with its LLC activated: the system restarts the line by closing and
    /// opening its SAPs and connections, until an open finds the link up.
    pub restarting: bool,
    /// The card the port stands in for: the records the system sends it are that card's.
    pub card: super::LanCard,
}

impl AcmePort {
    pub fn new(adapter_mac: [u8; 6], media: u8) -> AcmePort {
        AcmePort { link: AcmeLink::new(adapter_mac, media), adapter_mac, activation: None, lower_name: None, mac_activation: None, mac_conn: None, mac_status_sent: false, saps: Vec::new(), ip: AcmeIp::default(), tx: Vec::new(), llc_config: None, mac_config: None, llc_conn: None, up: Vec::new(), status_taken: None, failed: Vec::new(), notes: Vec::new(), mib: crate::lan::LlcMib::default(), counts: AcmeCounts::default(), trace: crate::lan::trace::CommTrace::default(), stations: Stations::default(), ipx: super::ipx::AcmeIpx::default(), link_down: false, restarting: false, card: super::LanCard::C2617 }
    }

    /// `0x0aa3` Activate on the control connection: the LLC program named at block `+0x18`, the
    /// activation's name in the DATA-OUT.  Completed with the activation id; the LLC then asks
    /// for its configuration.
    pub fn activate(&mut self, cmd: &Command<'_>) -> Outcome {
        let mut program = cmd.u32_at(ACTIVATE_PROGRAM_AT).unwrap_or(0);
        if self.card == super::LanCard::C2625 && program == super::v2::ETH_PROGRAM {
            // the 2625's one program, activated for each layer: the layer by the activation's name
            program = super::v2::activated_program(cmd.data_out);
            self.notes.push(format!("ACME| step {} Activate of the 2625's program {:08x}: the {}", cmd.step, super::v2::ETH_PROGRAM, if program == super::ETHERNET_MAC_PROGRAM { "MAC" } else { "LLC" }));
        }
        if program == super::ETHERNET_MAC_PROGRAM || (program != super::LLC_PROGRAM && self.lower_name.is_some()) {
            // the MAC: the layer the IOP asked for (the CISC system activates it on the LLC's
            // request), or one the system activates by its program before the LLC (the RISC
            // system activates both); it then asks for its configuration
            let name = cmd.data_out.to_vec();
            let id = MAC_ACTIVATION_ID.value();
            self.notes.push(format!(
                "ACME| step {} Activate of program {program:#010x}, name {} ({}): the MAC's activation {id:#010x}; the MAC asks for its configuration; block {}",
                cmd.step,
                hex(&name),
                ebcdic_text(&name[..name.len().min(8)]),
                hex(cmd.block)
            ));
            if self.llc_config.is_none() {
                // activated before the LLC is configured: the system's own, which the LLC's
                // activation keeps
                self.lower_name = None;
            }
            self.mac_activation = Some((id, name.clone()));
            self.mac_status_sent = false;
            self.mac_conn = None;
            self.mac_config = None;
            self.up.push(UpCall { on: UpOn::Control, kind: UpKind::LowerConfig, block: get_config(&name, CONFIG_ASKED.value()), data: Vec::new(), data_in: CONFIG_ASKED.value(), after: 0 });
            let mut blob = [0u8; 16];
            blob[..4].copy_from_slice(&id.to_be_bytes());
            return Outcome::CompleteWith { status: ACTIVATED.value(), reply: Reply::Blob(blob) };
        }
        if program != super::LLC_PROGRAM {
            self.notes.push(format!("ACME| step {} Activate of program {program:#010x}: the {} runs only the LLC a1000040 on the system's word -- answered completed, no layer started: {}", cmd.step, self.card.name(), hex(cmd.block)));
            return Outcome::Complete { status: ACTIVATED.value() };
        }
        let name = cmd.data_out.to_vec();
        let id = ACTIVATION_ID.value();
        self.notes.push(format!("ACME| step {} Activate of the LLC a1000040, name {} ({}): activation {id:#010x}; the LLC asks for its configuration", cmd.step, hex(&name), ebcdic_text(&name[..name.len().min(8)])));
        self.activation = Some((id, name.clone()));
        // a MAC the LLC asked for before (a layer below named) is asked for again; one the
        // system activated before this LLC (the RISC system activates both) stays
        if self.lower_name.is_some() {
            self.mac_activation = None;
            self.mac_config = None;
        }
        self.lower_name = None;
        self.llc_config = None;
        self.up.push(UpCall { on: UpOn::Control, kind: UpKind::LlcConfig, block: get_config(&name, CONFIG_ASKED.value()), data: Vec::new(), data_in: CONFIG_ASKED.value(), after: 0 });
        let mut blob = [0u8; 16];
        blob[..4].copy_from_slice(&id.to_be_bytes());
        Outcome::CompleteWith { status: ACTIVATED.value(), reply: Reply::Blob(blob) }
    }

    /// The system answered a request up: a configuration is kept (the LLC's names the layer
    /// below, which asks for its own; the MAC's names the line's address), a status is noted.
    pub fn config_answered(&mut self, kind: UpKind, c: &CiscCompletion, step: u64) {
        let accepted = kind == UpKind::ActivateLower && !c.error() && c.status() == ACTIVATE_REQUEST_DONE.value();
        if !c.ok() && !accepted {
            // an error or a nonzero status: nothing taken from it, the request failed
            self.notes.push(format!("ACME| ! step {step} the system did NOT complete the port's {kind:?} with success: {c}"));
            if kind == UpKind::PortStatus {
                self.status_taken = Some(false);
            }
            self.failed.push((kind, c.clone()));
            return;
        }
        let data = &c.data_in[..];
        match kind {
            UpKind::LlcConfig => {
                let n = data.get(LOWER_NAME_LEN_AT..LOWER_NAME_LEN_AT + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]) as usize);
                let lower = data.get(LOWER_NAME_AT..LOWER_NAME_AT + n).map(<[u8]>::to_vec);
                self.notes.push(format!(
                    "ACME| step {step} the LLC's configuration ({} bytes): {}; the layer below: {}",
                    data.len(),
                    hex(&data[..data.len().min(0x42)]),
                    lower.as_deref().map_or("none named".to_string(), |l| format!("{} ({})", hex(l), ebcdic_text(&l[..l.len().min(8)])))
                ));
                self.llc_config = Some(data.to_vec());
                if let Some(l) = lower.filter(|l| !l.is_empty()) {
                    // the IOP asks the system to activate the layer below, unless the system has
                    // activated it already
                    if self.mac_activation.is_none() {
                        self.up.push(UpCall { on: UpOn::Control, kind: UpKind::ActivateLower, block: activate_request(&l), data: Vec::new(), data_in: 0, after: 0 });
                    }
                    self.lower_name = Some(l);
                }
            }
            UpKind::ActivateLower => {
                self.notes.push(format!("ACME| step {step} the system took the request to activate the layer below: {c}"));
            }
            UpKind::LowerConfig => {
                let named: Option<[u8; 6]> = data.get(MAC_ADDRESS_AT..MAC_ADDRESS_AT + 6).map(|b| [b[0], b[1], b[2], b[3], b[4], b[5]]).filter(|a| *a != [0; 6]);
                // an address the adapter cannot take is not used: it keeps its own
                let configured = named.filter(|a| !address_unusable(a));
                if let Some(a) = named.filter(address_unusable) {
                    self.notes.push(format!("ACME| ! step {step} the MAC's configuration names {}, a group or reserved address: not taken, the adapter's own kept", mac_text(&a)));
                }
                let (groups, refused) = config_groups(data);
                if !refused.is_empty() {
                    self.notes.push(format!(
                        "ACME| ! step {step} the MAC's configuration names {} as group addresses, which they are not: not joined",
                        refused.iter().map(mac_text).collect::<Vec<_>>().join(" ")
                    ));
                }
                self.link.mac = configured.unwrap_or(self.adapter_mac);
                self.notes.push(format!(
                    "ACME| step {step} the MAC's configuration ({} bytes): {}; the station address {} ({}); groups [{}]",
                    data.len(),
                    hex(&data[..data.len().min(0x7a)]),
                    mac_text(&self.link.mac),
                    if configured.is_some() { "the line's" } else { "the adapter's own" },
                    groups.iter().map(mac_text).collect::<Vec<_>>().join(" ")
                ));
                self.mac_config = Some(data.to_vec());
            }
            UpKind::UnitData => {
                self.notes.push(format!("ACME| step {step} the system took a received frame: {c}"));
            }
            UpKind::Datagram => {
                self.notes.push(format!("ACME| step {step} the system took a received datagram: {c}"));
            }
            UpKind::TraceData => {
                self.notes.push(format!("ACME| step {step} the system took a trace buffer: {c}"));
            }
            UpKind::Station(_) => {
                self.notes.push(format!("ACME| step {step} the system took a link station's record: {c}"));
            }
            UpKind::MacStatus => {
                self.notes.push(format!("ACME| step {step} the system completed the MAC's status with success: {c}"));
            }
            UpKind::PortStatus => {
                self.status_taken = Some(true);
                self.notes.push(format!("ACME| step {step} the system completed the port's status with success: {c}"));
            }
        }
    }

    /// The system opened a connection to the LLC's activation: the IOP's id `conn`, the system's
    /// `local`.  The link comes up (its LAP initialized); the port says it is
    /// operational on the connection `after` steps later (after the open's own op-end).
    pub fn connection_opened(&mut self, conn: u32, local: u32, activation: u32, pair: u16, step: u64, after: u64) -> Result<(), String> {
        if self.mac_activation.as_ref().is_some_and(|(id, _)| *id == activation) {
            // a connection to the MAC's activation: on its data connection, once per activation,
            // the MAC says it is operational
            let what = format!("ACME| step {step} the system opened connection {conn} (its {local:#010x}, pair {pair:04x}) to the MAC's activation {activation:#010x}");
            if pair != MAC_DATA_PAIR.value() {
                self.notes.push(format!("{what}: not its data connection, no status on it"));
                return Ok(());
            }
            self.mac_conn = Some((conn, local));
            if self.mac_status_sent {
                self.notes.push(format!("{what}: its data connection again; its status went once already, not again"));
                return Ok(());
            }
            // while the link is down the MAC is not operational: it fails again, and its status
            // is owed on the next data connection
            let code = if self.link_down { LINK_FAILED.value() } else { MAC_OPERATIONAL.value() };
            self.mac_status_sent = !self.link_down;
            self.notes.push(format!("{what}: its data connection; the MAC's status ({code:#010x}) follows on it"));
            self.up.push(UpCall { on: UpOn::Mac(local), kind: UpKind::MacStatus, block: mac_status(code), data: Vec::new(), data_in: 0, after: after + STATUS_AFTER.value() });
            return Ok(());
        }
        match &self.activation {
            Some((id, _)) if *id == activation => {}
            _ => return Err(format!("an open to activation {activation:#010x}, which the 2617 did not give")),
        }
        // a further connection to the LLC's activation while the link is up (V3R2 opens
        // 0001/0001, then 0080/0080 for its SAPs) joins it: the link stays as it is
        let joined = self.llc_conn.is_some() && self.link.state == super::LinkState::Ready;
        self.llc_conn = Some((conn, local));
        if joined {
            self.notes.push(format!("ACME| step {step} the system opened connection {conn} (its {local:#010x}, pair {pair:04x}) to the LLC's activation as well: the link stays Ready"));
        } else {
            self.link.connected(step, local);
        }
        let code = if self.link_down { PORT_FAILED.value() } else { PORT_OPERATIONAL.value() };
        // an open that finds the link up ends the restart
        self.restarting &= self.link_down;
        self.up.push(UpCall { on: UpOn::Llc(local), kind: UpKind::PortStatus, block: port_status(code), data: Vec::new(), data_in: 0, after: after + STATUS_AFTER.value() });
        Ok(())
    }

    /// The link went down (`down`) or came back.  Down, while the line is varied on, the adapter
    /// fails: [`LINK_FAILED`] goes up on the MAC's data connection (the LLC's, before the MAC has
    /// one) and the system fails the line, its recovery closing the port's connections.  Back
    /// up, the port says nothing: the system's recovery varies the line on again, and the opens
    /// are answered operational -- or [`PORT_FAILED`] (the LLC's) and [`LINK_FAILED`] (the
    /// MAC's) while the link is still down.
    pub fn link_changed(&mut self, down: bool, step: u64) {
        self.link_down = down;
        if !down {
            return;
        }
        let Some((_, llc)) = self.llc_conn else {
            self.notes.push(format!("ACME| step {step} the link is down: no line is varied on, nothing to tell"));
            return;
        };
        self.link.link_lost(step);
        self.restarting = true;
        let code = LINK_FAILED.value();
        let (on, kind, block, which) = match self.mac_conn {
            Some((_, mac)) => (UpOn::Mac(mac), UpKind::MacStatus, mac_status(code), "the MAC's data connection"),
            None => (UpOn::Llc(llc), UpKind::PortStatus, port_status(code), "the LLC connection"),
        };
        self.notes.push(format!("ACME| ! step {step} the link is down: the adapter fails, {code:#010x} up on {which}"));
        self.up.push(UpCall { on, kind, block, data: Vec::new(), data_in: 0, after: 0 });
        // the system's recovery opens the MAC's data connection again without activating the
        // MAC again: the MAC's operational status is owed on it
        self.mac_status_sent = false;
    }

    /// A command on a connection to the port's activations: `0x0c0d` opens SAPs; any other is
    /// not decoded yet, so the run halts with it and the link's state, for the record to be
    /// learnt from.
    pub fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        if is_station_command(cmd.code) {
            // the link stations, the RISC port's own: the CISC system sends their records
            let o = self.with_stations(|st, p| st.station_command(p, cmd, data_in));
            self.trace_up(cmd.step);
            return o;
        }
        if self.card == super::LanCard::C2625 {
            if let Some(o) = self.v2_command(cmd, data_in) {
                return o;
            }
        }
        if cmd.code == OPEN_SAPS {
            let saps = match sap_entries(cmd.block, cmd.data_out, cmd.conn) {
                Ok(s) => s,
                Err(why) => return Outcome::Halt(format!("the {}'s 0x0c0d is not one it takes ({why}): block {} DATA-OUT {}", self.card.name(), hex(cmd.block), hex(cmd.data_out))),
            };
            let (results, blob) = sap_results(&saps);
            if data_in.capacity() < results.len() {
                return Outcome::Halt(format!("the {}'s 0x0c0d: {} result bytes, DATA-IN {:#x}", self.card.name(), results.len(), data_in.capacity()));
            }
            data_in.put(&results);
            for s in &saps {
                self.notes.push(format!("ACME| step {} SAP {:02x} open on connection {}: type {:#04x} flags {:#06x} correlator {:#010x}", cmd.step, s.sap, s.conn, s.kind, s.flags, s.correlator));
                self.saps.retain(|o| o.sap != s.sap);
                self.saps.push(*s);
            }
            return Outcome::CompleteWith { status: 0, reply: Reply::Blob(blob) };
        }
        if cmd.code == CLOSE_SAPS {
            let handles = match close_handles(cmd.block, cmd.data_out, &self.saps) {
                Ok(h) => h,
                Err(why) => return Outcome::Halt(format!("the {}'s 0x0c0e is not one it takes ({why}): block {} DATA-OUT {}", self.card.name(), hex(cmd.block), hex(cmd.data_out))),
            };
            if data_in.capacity() < handles.len() * SAP_RESULT_LEN {
                return Outcome::Halt(format!("the {}'s 0x0c0e: {} result records, DATA-IN {:#x}", self.card.name(), handles.len(), data_in.capacity()));
            }
            let mut r = vec![0u8; handles.len() * SAP_RESULT_LEN];
            for (i, &h) in handles.iter().enumerate() {
                let e = &mut r[i * SAP_RESULT_LEN..(i + 1) * SAP_RESULT_LEN];
                e[8..12].copy_from_slice(&h.to_be_bytes());
                match self.saps.iter().position(|s| SAP_HANDLE_PREFIX.value() | s.sap as u32 == h) {
                    Some(k) => {
                        let s = self.saps.remove(k);
                        e[4..8].copy_from_slice(&s.correlator.to_be_bytes());
                        self.notes.push(format!("ACME| step {} SAP {:02x} closed", cmd.step, s.sap));
                    }
                    None => {
                        e[0..4].copy_from_slice(&SAP_NOT_OPEN.value().to_be_bytes());
                        self.notes.push(format!("ACME| ! step {} close SAP: handle {h:#010x} names no open SAP", cmd.step));
                    }
                }
            }
            data_in.put(&r);
            self.saps_closed(cmd.step);
            let mut blob = [0u8; 16];
            blob[6..8].copy_from_slice(&(CLOSE_SAPS | 0xc000).to_be_bytes());
            blob[10..12].copy_from_slice(&(handles.len() as u16).to_be_bytes());
            return Outcome::CompleteWith { status: 0, reply: Reply::Blob(blob) };
        }
        if cmd.code == UNIT_DATA_SEND {
            let frames = match unit_data_frames(cmd.block, cmd.data_out, &self.saps, &self.link.mac, cmd.conn, self.card) {
                Ok(f) => f,
                Err(why) => return Outcome::Halt(format!("the {}'s 0x0d11 is not one it takes ({why}): block {} DATA-OUT {}", self.card.name(), hex(cmd.block), hex(&cmd.data_out[..cmd.data_out.len().min(0x80)]))),
            };
            for (f, what) in frames {
                self.notes.push(format!("ACME| step {} frame out, {} bytes, {what}: {}", cmd.step, f.len(), hex(&f[..f.len().min(0x40)])));
                self.ipx.sent(&f);
                self.tx.push(f);
            }
            return Outcome::Complete { status: 0 };
        }
        if cmd.code == MODIFY_SAPS {
            let (r, last, count) = match modify_saps(cmd.block, cmd.data_out, &mut self.saps, cmd.conn) {
                Ok(x) => x,
                Err(why) => return Outcome::Halt(format!("the {}'s 0x0c0f is not one it takes ({why}): block {} DATA-OUT {}", self.card.name(), hex(cmd.block), hex(cmd.data_out))),
            };
            if data_in.capacity() < r.len() {
                return Outcome::Halt(format!("the {}'s 0x0c0f: {} result bytes, DATA-IN {:#x}", self.card.name(), r.len(), data_in.capacity()));
            }
            data_in.put(&r);
            for s in &self.saps {
                self.notes.push(format!("ACME| step {} SAP {:02x}: registered {:#04x} (connection {})", cmd.step, s.sap, s.registered, s.reg_conn));
            }
            let mut blob = [0u8; 16];
            blob[6..8].copy_from_slice(&(MODIFY_SAPS | 0xc000).to_be_bytes());
            blob[10..12].copy_from_slice(&(count as u16).to_be_bytes());
            return Outcome::CompleteWith { status: last, reply: Reply::Blob(blob) };
        }
        if cmd.code == READ_MAC_CONFIG && cmd.block.len() == 0x0c && cmd.block[4..6] == (MAC_CONFIG_LEN as u16).to_be_bytes() {
            if data_in.capacity() < MAC_CONFIG_LEN {
                return Outcome::Halt(format!("the {}'s 0x0c31: DATA-IN {:#x} for the 0xb8-byte configuration", self.card.name(), data_in.capacity()));
            }
            let c = self.mac_config_record();
            data_in.put(&c);
            self.notes.push(format!("ACME| step {} the MAC's configuration read on connection {}: address {}", cmd.step, cmd.conn, mac_text(&self.link.mac)));
            let mut blob = [0u8; 16];
            blob[6..8].copy_from_slice(&(READ_MAC_CONFIG | 0xc000).to_be_bytes());
            return Outcome::CompleteWith { status: 0, reply: Reply::Blob(blob) };
        }
        if cmd.code == crate::lan::MIB_GET || cmd.code == crate::lan::MIB_GET_NEXT {
            // the interface's MIB-II variables (tree 1) and the MAC's dot3 ones (tree 0x12),
            // the RISC LAN IOP's records: ENDTCP's get, and the SNMP agent's get and get-next.
            // Each variable a get names is answered from the port's counters, or no such name;
            // a get-next walks the ARP cache's tables (`at`, `ipNetToMediaTable`) and finds no
            // successor elsewhere
            let mib = self.mib;
            let on_mac = self.mac_conn.is_some_and(|(c, _)| c == cmd.conn);
            let value = |tree: u16, oid: &[u32]| match (tree, oid) {
                (1, _) => mib.value(oid),
                // the MAC's dot3 statistics (tree 0x12) on its data connection, as the RISC
                // port's MAC layer answers them: no collision or error on the virtual wire
                (0x12, &[2, 1, column, instance]) if on_mac => crate::lan::counters::MacStats::default().dot3(column, instance),
                _ => None,
            };
            let next = |tree: u16, oid: &[u32]| if tree == 1 { self.ip.arp_mib_next(oid) } else { None };
            let answer = if cmd.code == crate::lan::MIB_GET { crate::lan::mib_get_answer(cmd, &value) } else { crate::lan::mib_get_next_answer(cmd, &next) };
            let (out, count) = match answer {
                Ok(x) => x,
                Err(why) => return Outcome::Halt(format!("the {}'s {:#06x} is not one it takes ({why}): block {} DATA-OUT {}", self.card.name(), cmd.code, hex(cmd.block), hex(cmd.data_out))),
            };
            if data_in.capacity() < out.len() {
                return Outcome::Halt(format!("the {}'s {:#06x}: a {:#x}-byte answer, DATA-IN {:#x}", self.card.name(), cmd.code, out.len(), data_in.capacity()));
            }
            data_in.put(&out);
            let what = if cmd.code == crate::lan::MIB_GET { "get" } else { "get-next" };
            self.notes.push(format!("ACME| step {} MIB {what} of {count} variable(s) on connection {}: {}", cmd.step, cmd.conn, mib_answer_text(&out, count)));
            return Outcome::CompleteWith { status: 0, reply: Reply::Blob(crate::lan::response_blob(cmd.code, [out.len() as u16, count as u16, 0])) };
        }
        if cmd.code == crate::lan::MIB_SET {
            // the MIB set STRTCP sends on the IP assist's connection, the RISC LAN IOP's record:
            // nothing is kept, the variables are echoed with status 0
            let (out, count) = match crate::lan::mib_set_echo(cmd) {
                Ok(x) => x,
                Err(why) => return Outcome::Halt(format!("the {}'s 0x0732 is not one it takes ({why}): block {} DATA-OUT {}", self.card.name(), hex(cmd.block), hex(cmd.data_out))),
            };
            if data_in.capacity() < out.len() {
                return Outcome::Halt(format!("the {}'s 0x0732: {:#x} echo bytes, DATA-IN {:#x}", self.card.name(), out.len(), data_in.capacity()));
            }
            data_in.put(&out);
            self.notes.push(format!("ACME| step {} MIB set of {count} variable(s) on connection {} (not kept)", cmd.step, cmd.conn));
            return Outcome::CompleteWith { status: 0, reply: Reply::Blob(crate::lan::response_blob(crate::lan::MIB_SET, [out.len() as u16, count as u16, 0])) };
        }
        if cmd.code == crate::lan::trace::START || cmd.code == crate::lan::trace::STOP {
            // the communications trace, the RISC port's: its start and stop blocks and its 0x4101
            // buffers are the same, its records in the machine's form; the buffers go up in the
            // CISC envelope
            let mut notes = solstice_bus::ioa::Notes::default();
            let o = if cmd.code == crate::lan::trace::START {
                Ok(self.trace.start(cmd, &mut notes))
            } else if data_in.capacity() == 0 {
                // the CISC stop names no DATA-IN (its request is the block alone): the IOP's
                // clock the RISC system reads there is not asked for, so the trace ends, its last
                // buffer goes up, and the stop completes with its response block alone
                self.trace.stop_answer(cmd).map(|_| {
                    notes.push(format!("LAN| step {} trace stopped (no DATA-IN asked): {} records, {} buffers up in all", cmd.step, self.trace.records, self.trace.buffers_up));
                    Outcome::CompleteWith {
                        status: crate::lan::STATUS_PORT_CLEAN.value(),
                        reply: Reply::Blob(crate::lan::response_blob(crate::lan::trace::STOP, [cmd.u16_at(0x0c).unwrap_or(0), 0, 0])),
                    }
                })
            } else {
                self.trace.stop(cmd, data_in, &mut notes)
            };
            let o = o.unwrap_or_else(|r| {
                notes.push(format!("ACME| ! step {} {:#06x} refused {:#010x}: {}", cmd.step, cmd.code, r.status, r.why));
                Outcome::CompleteWith { status: r.status, reply: r.reply }
            });
            self.notes.extend(notes.lines().map(|l| format!("ACME| {}", l.strip_prefix("LAN| ").unwrap_or(l))));
            self.trace_up(cmd.step);
            return o;
        }
        if let Some(o) = self.ip_command(cmd) {
            return o;
        }
        self.undecoded(cmd)
    }

    /// The commands the port held that it has now completed (their op-ends are due): the link
    /// stations' and the IP assist's `0x0710`s, each in its own ticket space.
    pub fn completions(&mut self) -> Vec<solstice_bus::ioa::Completion> {
        let mut done = self.ip.completions();
        done.extend(self.stations.completions());
        done
    }

    fn with_stations<T>(&mut self, f: impl FnOnce(&mut Stations, &mut dyn StationPort) -> T) -> T {
        let mut st = std::mem::take(&mut self.stations);
        let r = f(&mut st, self);
        self.stations = st;
        r
    }

    /// The link stations' records, up in the CISC envelope on the IOP's connection each names; a
    /// request the system answers (`0x4c20`) names its reply area as DATA-IN.
    fn station_ups(&mut self, recs: Vec<solstice_bus::ioa::InboundRecord>, step: u64) {
        for r in recs {
            let Some((block, data)) = crate::control::autosend_parts(&r.buffer) else {
                self.notes.push(format!("ACME| ! step {step} a link station's record the port cannot send up: {}", r.why));
                continue;
            };
            let data_in = r
                .answer
                .and_then(|a| a.reply_desc_at)
                .and_then(|at| r.buffer.get(at + 2..at + 4))
                .map_or(0, |b| u16::from_be_bytes([b[0], b[1]]));
            self.notes.push(format!("ACME| step {step} {} up on connection {} ({}{})", r.why, r.conn, hex(&block[..block.len().min(0x18)]), if data_in > 0 { format!(", a {data_in:#x}-byte answer asked") } else { String::new() }));
            self.up.push(UpCall { on: UpOn::Conn(r.conn), kind: UpKind::Station(r.conn), block, data, data_in, after: 0 });
        }
    }

    /// The system's answer to a link station's request (`0x4c20`, `0x4d00`) the port sent with
    /// `block` on the IOP's connection `conn`: to the stations as the RISC bus hands them a
    /// response -- its error form, its extended status (the reply page's first 16 bytes, when
    /// the completion says one was stored) and the reply area's bytes (the DATA-IN).
    pub fn station_answered(&mut self, conn: u32, block: &[u8], c: &CiscCompletion, step: u64) {
        self.notes.push(format!(
            "ACME| step {step} the system answered a link station's record ({}): {c}; DATA-IN {}",
            hex(&block[..block.len().min(0x18)]),
            hex(&c.data_in[..c.data_in.len().min(0x80)])
        ));
        let buffer = crate::control::compose_autosend(block, &[]);
        let ext = (c.wire[2] & 0x80 != 0).then(|| {
            let mut e = [0u8; 16];
            let n = c.reply.len().min(16);
            e[..n].copy_from_slice(&c.reply[..n]);
            e
        });
        let t = solstice_bus::ioa::Taken { conn, step, wire: &c.wire, buffer: &buffer, ext, reply: &c.data_in };
        self.with_stations(|st, p| st.station_record_taken(p, &t));
        self.trace_up(step);
    }

    /// The communications trace's buffers due by `step`, up on the connection the trace was
    /// started on.
    fn trace_up(&mut self, step: u64) {
        for r in self.trace.take_up(step) {
            match crate::control::autosend_parts(&r.buffer) {
                Some((block, data)) => {
                    self.notes.push(format!("ACME| step {step} {} up on connection {}", r.why, r.conn));
                    self.up.push(UpCall { on: UpOn::Conn(r.conn), kind: UpKind::TraceData, block, data, data_in: 0, after: 0 });
                }
                None => self.notes.push(format!("ACME| ! step {step} a trace buffer the port cannot send up: {}", r.why)),
            }
        }
    }

    /// A frame the wire took, at `step`: the communications trace records it.
    pub fn sent(&mut self, frame: &[u8], step: u64) {
        self.trace.sent(frame, step);
        self.trace_up(step);
    }

    /// The IP assist's commands (`0x0700`, `0x0710`, `0x0720`; none fills DATA-IN), or `None`
    /// for any other.
    pub fn ip_command(&mut self, cmd: &Command<'_>) -> Option<Outcome> {
        if cmd.code == ip_assist::SET_PARAMETERS {
            return Some(match self.ip.set_parameters(cmd.block, cmd.data_out, cmd.conn) {
                Ok((status, offset, notes)) => {
                    for n in notes {
                        self.notes.push(marked(format!("ACME| step {} 0x0700 on connection {}: {n}", cmd.step, cmd.conn)));
                    }
                    Outcome::CompleteWith { status, reply: Reply::Blob(ip::set_parameters_blob(offset)) }
                }
                Err(why) => Outcome::Halt(format!("the {}'s 0x0700 is not one it takes ({why}): block {} DATA-OUT {}", self.card.name(), hex(cmd.block), hex(cmd.data_out))),
            });
        }
        if cmd.code == ip_assist::ARP_CACHE {
            let mac = self.link.mac;
            return Some(match self.ip.arp_cache(cmd.block, &self.saps, mac, cmd.conn, cmd.step) {
                Ok((ip::ArpCacheEnd::Now(status), frames, what)) => {
                    self.notes.push(marked(format!("ACME| step {} {what}: status {status:#010x}, {} frame(s) out", cmd.step, frames.len())));
                    self.tx.extend(frames);
                    let ip = cmd.block.get(8..12).map_or([0; 4], |b| [b[0], b[1], b[2], b[3]]);
                    Outcome::CompleteWith { status, reply: Reply::Blob(ip::arp_cache_blob(ip)) }
                }
                Ok((ip::ArpCacheEnd::Held(ticket), frames, what)) => {
                    // its op-end goes when the address answers or is given up
                    // ([`AcmePort::completions`])
                    self.notes.push(format!("ACME| step {} {what}, {} frame(s) out", cmd.step, frames.len()));
                    self.tx.extend(frames);
                    Outcome::Pending { ticket }
                }
                Err(why) => Outcome::Halt(format!("the {}'s 0x0710 is not one it carries out ({why}): block {}", self.card.name(), hex(cmd.block))),
            });
        }
        if cmd.code == ip_assist::IP_SEND {
            if !self.ip.running() {
                self.notes.push(format!("ACME| ! step {} 0x0720 while the IP assist is not running: refused, nothing sent", cmd.step));
                return Some(ip::send_refused());
            }
            let mac = self.link.mac;
            return Some(match self.ip.send(cmd.block, cmd.data_out, &self.saps, mac, cmd.step) {
                Ok(frames) => {
                    for (f, what) in frames {
                        self.notes.push(format!("ACME| step {} frame out, {} bytes, {what}", cmd.step, f.len()));
                        self.tx.push(f);
                    }
                    Outcome::Complete { status: 0 }
                }
                Err(why) => Outcome::Halt(format!("the {}'s 0x0720 is not one it takes ({why}): block {} DATA-OUT {}", self.card.name(), hex(cmd.block), hex(&cmd.data_out[..cmd.data_out.len().min(0x80)]))),
            });
        }
        None
    }

    /// The IP assist's timer at `step`: next hops, and the addresses held `0x0710` commands wait
    /// on, asked again or given up; the ARP entries whose idle timer ran out, deleted or asked
    /// for again.
    pub fn tick(&mut self, step: u64) {
        if !self.stations.list.is_empty() {
            let recs = self.with_stations(|st, p| st.stations_tick(p, step));
            self.station_ups(recs, step);
        }
        if !self.ip.next_due().is_some_and(|t| t <= step) {
            return;
        }
        let (frames, notes) = self.ip.tick(&self.saps, self.link.mac, step);
        // a note the assist marks as a loss keeps its mark first, as the RISC port's lines do
        self.notes.extend(notes.into_iter().map(|n| match n.strip_prefix("! ") {
            Some(n) => format!("ACME| ! step {step} {n}"),
            None => format!("ACME| step {step} {n}"),
        }));
        self.tx.extend(frames);
    }

    /// A frame the wire delivered: IPv4 and ARP on an open IP SAP to the IP assist while it
    /// runs (an ARP answered or learned, a datagram for the system up as `0x4720`); any other
    /// frame up on the connection that owns its SAP's unit data, or dropped (and said so).
    pub fn receive(&mut self, frame: &[u8], step: u64) {
        let mac = self.link.mac;
        self.counts.frames_in += 1;
        // the adapter takes no frame without a whole header, nor one longer than 1514 bytes (its
        // FCS off): neither is looked into, counted in or composed into a record, whatever the
        // wire hands over
        if frame.len() < 14 || frame.len() > MAX_FRAME {
            self.counts.frames_dropped += 1;
            if self.activation.is_some() {
                self.counts.rx_undelivered += 1;
            }
            let why = if frame.len() < 14 { "has no whole Ethernet header" } else { "is longer than the adapter takes" };
            self.notes.push(format!("ACME| ! step {step} a {}-byte frame {why}: dropped", frame.len()));
            return;
        }
        let for_us = self.for_adapter(&frame[0..6]);
        let group = frame[0] & 1 != 0;
        // an IPv4 datagram to any group is the IP assist's to look at (it takes the system's
        // broadcasts and multicasts); ARP and everything else only to the adapter's addresses
        let assisted = if self.ip.running() && (for_us || group) {
            crate::lan::IpFraming::parse(frame).filter(|(f, kind, _)| (*kind == 0x0800 || (*kind == 0x0806 && for_us)) && self.saps.iter().any(|s| s.sap == f.sap()))
        } else {
            None
        };
        if for_us || assisted.is_some() {
            self.mib.interface.received(frame.len(), &frame[0..6]);
            self.trace.received(frame, step);
            self.trace_up(step);
        } else {
            self.counts.frames_ignored += 1;
            let why = if group { "a group address the line has not joined" } else { "not for this adapter" };
            self.notes.push(format!("ACME| step {step} frame in, {} bytes, ignored: {why}", frame.len()));
            return;
        }
        if let Some((framing, kind, payload)) = assisted {
            let payload = payload.to_vec();
            if kind == 0x0806 {
                let (frames, what) = self.ip.arp_in(framing, &payload, mac, step);
                self.notes.push(marked(format!("ACME| step {step} frame in, {} bytes: {what}", frame.len())));
                self.tx.extend(frames);
                return;
            }
            match self.ip.ip_in(framing, group, &payload) {
                Taken::Up(block, data, sap) => {
                    let s = self.saps.iter().find(|s| s.sap == sap);
                    let conn = s.map(|s| if s.registered & 0x20 != 0 { s.reg_conn } else { s.conn }).or(self.ip.conn);
                    let Some(conn) = conn else {
                        self.discarded();
                        self.notes.push(format!("ACME| ! step {step} a datagram for the system and no connection to take it: dropped"));
                        return;
                    };
                    self.notes.push(format!(
                        "ACME| step {step} frame in, {} bytes: IPv4 proto {} from {} to {}, {} bytes up as 0x4720 on connection {conn}",
                        frame.len(),
                        data[9],
                        ip::fmt_ip([data[12], data[13], data[14], data[15]]),
                        ip::fmt_ip([data[16], data[17], data[18], data[19]]),
                        data.len()
                    ));
                    self.up.push(UpCall { on: UpOn::Conn(conn), kind: UpKind::Datagram, block, data, data_in: 0, after: 0 });
                    return;
                }
                Taken::Consumed(why) => {
                    // a datagram the IP assist dropped is one nothing took
                    if why.contains("dropped") {
                        self.discarded();
                    }
                    self.notes.push(marked(format!("ACME| step {step} frame in, {} bytes: {why}", frame.len())));
                    return;
                }
                Taken::NotAssisted => {}
            }
        }
        if !for_us {
            // a datagram to a group not joined the IP assist did not take
            self.counts.frames_ignored += 1;
            self.notes.push(format!("ACME| step {step} frame in, {} bytes, ignored: a group address the line has not joined", frame.len()));
            return;
        }
        if let Some(typed) = super::ipx::raw_as_type_user(frame) {
            // Novell's raw 802.3 IPX: up on the type user as Ethernet II 0x8137
            match received(&typed, &self.saps, &self.link.mac) {
                Ok((block, data, conn)) => {
                    self.notes.push(format!("ACME| step {step} frame in, {} bytes from {}: raw 802.3 IPX, {} bytes up on connection {conn} as type 8137", frame.len(), hex(&frame[6..12]), data.len()));
                    self.ipx.received(frame);
                    self.up.push(UpCall { on: UpOn::Conn(conn), kind: UpKind::UnitData, block, data, data_in: 0, after: 0 });
                }
                Err(why) => {
                    self.discarded();
                    self.notes.extend(self.ipx.raw_dropped(frame, why, step));
                }
            }
            return;
        }
        // a link station's frame (LLC type 2, not UI), as the RISC port takes it
        if let Some(recs) = self.with_stations(|st, p| st.station_frame(p, frame, step)) {
            self.station_ups(recs, step);
            return;
        }
        match received(frame, &self.saps, &self.link.mac) {
            Ok((block, data, conn)) => {
                self.notes.push(format!("ACME| step {step} frame in, {} bytes from {}: {} bytes up on connection {conn}", frame.len(), hex(&frame[6..12]), data.len()));
                self.ipx.received(frame);
                self.up.push(UpCall { on: UpOn::Conn(conn), kind: UpKind::UnitData, block, data, data_in: 0, after: 0 });
            }
            Err(why) => {
                // a frame for this station nothing takes is counted (the end-of-run report's
                // frames_discarded), and its line is printed under `[log] lan_trace`'s budget as
                // the frames' are (the system's LogVolume, at the `ACME| ` prefix): a busy LAN's
                // broadcasts for SAPs no line opened are no fault.  The port keeps the line only
                // until the next drain, one per frame the look took
                self.discarded();
                self.notes.push(format!("ACME| step {step} frame in, {} bytes, not taken: {why}", frame.len()));
            }
        }
    }

    /// The group addresses the line joined (`GRPADR`, the MAC's configuration): none before it
    /// is in or after the vary-off.
    pub fn groups(&self) -> Vec<[u8; 6]> {
        self.mac_config.as_deref().map_or_else(Vec::new, |c| config_groups(c).0)
    }

    /// Is a frame to `dst` the adapter's: the station's address, the broadcast address, or one
    /// of the line's group addresses?  As the RISC port's adapter, it takes no other group.
    pub fn for_adapter(&self, dst: &[u8]) -> bool {
        dst == self.link.mac || dst == [0xff; 6] || self.groups().iter().any(|g| g[..] == *dst)
    }

    /// The 0xb8-byte MAC configuration `0x0c31` reads.
    pub fn mac_config_record(&self) -> Vec<u8> {
        let mut c = vec![0u8; MAC_CONFIG_LEN];
        c[0..6].copy_from_slice(&self.adapter_mac);
        c[6..12].copy_from_slice(&self.link.mac);
        if let Some(m) = &self.mac_config {
            let n = m.len().min(MAC_CONFIG_LEN - MAC_CONFIG_CONFIGURED_AT);
            c[MAC_CONFIG_CONFIGURED_AT..MAC_CONFIG_CONFIGURED_AT + n].copy_from_slice(&m[..n]);
        }
        let (full, speed) = LINK_MODE.value();
        c[0xa4] = full;
        c[0xa5] = speed;
        c[0xb6..0xb8].copy_from_slice(&0x001eu16.to_be_bytes());
        c
    }

    /// A command the port does not decode: the run halts with its record.
    pub fn undecoded(&self, cmd: &Command<'_>) -> Outcome {
        Outcome::Halt(format!(
            "the {}'s LLC connection: command {:#06x} is not decoded (link {}, station {}): block {} DATA-OUT {}",
            self.card.name(),
            cmd.code,
            self.link.state.name(),
            mac_text(&self.link.mac),
            hex(cmd.block),
            hex(cmd.data_out)
        ))
    }

    /// `0x0aa4` Deactivate: the link detaches (idempotent), and everything the line set
    /// goes with it.
    pub fn deactivate(&mut self, step: u64) {
        self.restarting = false;
        self.llc_closed(step);
    }

    /// After a close of SAPs: with the last one gone the IP assist ends, nothing answers for
    /// the system.
    pub(super) fn saps_closed(&mut self, step: u64) {
        if self.saps.is_empty() && self.ip.running() && !self.ip_kept_for_restart(step, "the last SAP closed") {
            self.notes.push(format!("ACME| step {step} the last SAP closed: the IP assist ends"));
            self.ip.end();
        }
    }

    /// The SAPs or the LLC connection go while the adapter has failed and the LLC stays
    /// activated -- the system restarting the line: the IP assist keeps the parameters the
    /// system set (on, its interfaces) and forgets only what the dead link made stale (its ARP
    /// cache, what waited on it) and the connection it ran on.  True when so.  After the
    /// restart the system opens its SAPs and sends datagrams (`0x0720`) without setting the
    /// parameters again, as on the RISC port.
    fn ip_kept_for_restart(&mut self, step: u64, at: &str) -> bool {
        if !self.restarting {
            return false;
        }
        if self.ip.running() {
            let held: usize = self.ip.waiting.iter().map(|w| w.held.len()).sum();
            self.notes.push(format!(
                "ACME| step {step} {at}: the line restarts: the IP assist keeps its {} interface(s); {} ARP entries forgotten, {held} held datagrams dropped",
                self.ip.interfaces().len(),
                self.ip.arp.len()
            ));
        }
        self.ip.arp.clear();
        self.ip.waiting.clear();
        self.ip.give_up_asked();
        self.ip.conn = None;
        true
    }

    /// The LLC connection closed: the link detaches (idempotent); the IP assist's
    /// parameters stay when the system is restarting the line after a failure.
    pub fn llc_closed(&mut self, step: u64) {
        self.link.deactivate(step);
        if self.trace.running() {
            self.notes.push(format!("ACME| ! step {step} the port went down: the trace running on it ended, its data unsent"));
        }
        self.trace.reset();
        if !self.stations.list.is_empty() {
            self.notes.push(format!("ACME| step {step} the port went down: its {} link station(s) go with it", self.stations.list.len()));
        }
        self.stations = Stations::default();
        self.saps.clear();
        if !self.ip_kept_for_restart(step, "the LLC connection closed") {
            self.ip.end();
        }
        self.llc_conn = None;
        // the LLC's configuration goes with it: a MAC activated before the LLC is configured
        // again is the system's own (the RISC system's), not one the LLC asked for
        self.llc_config = None;
    }

    /// A frame for this station nothing took.
    fn discarded(&mut self) {
        self.counts.frames_discarded += 1;
        if self.activation.is_some() {
            self.counts.rx_undelivered += 1;
        }
    }

    /// The port's counters for the end-of-run report, by the RISC port's names
    /// (`crate::lan::LanIoa::report`) where the 2617 counts the same thing.
    pub fn report(&self) -> Vec<(&'static str, u64)> {
        let c = &self.counts;
        vec![
            ("saps_open", self.saps.len() as u64),
            ("frames_in", c.frames_in),
            ("frames_out", c.frames_out),
            ("frames_dropped", c.frames_dropped),
            ("frames_ignored", c.frames_ignored),
            ("frames_discarded", c.frames_discarded),
            ("rx_undelivered", c.rx_undelivered),
            ("arp_unresolved", self.ip.unresolved),
            ("looks", c.looks),
            ("looks_active", c.looks_active),
            ("trace_records", self.trace.records),
            ("trace_buffers_up", self.trace.buffers_up),
            ("ipx_up", self.ipx.up_total()),
            ("ipx_out", self.ipx.out_total()),
            ("ipx_raw_dropped", self.ipx.dropped),
        ]
    }

    /// The link's trace lines and the port's notes, for the run's trace.
    pub fn drain(&mut self) -> Vec<String> {
        let mut v = std::mem::take(&mut self.notes);
        v.extend(self.link.take_trace());
        v
    }
}

impl StationPort for AcmePort {
    fn sap(&self, handle: u32) -> Option<StationSap> {
        if handle & 0xffff_ff00 != SAP_HANDLE_PREFIX.value() {
            return None;
        }
        self.saps.iter().find(|s| s.sap == (handle & 0xff) as u8).map(station_sap)
    }
    fn saps(&self) -> Vec<StationSap> {
        self.saps.iter().map(station_sap).collect()
    }
    /// The 2617 keeps no per-SAP statistics (the CISC system has not asked for them).
    fn sap_sent(&mut self, _sap: u8, _bytes: usize) {}
    fn address(&self) -> [u8; 6] {
        self.link.mac
    }
    /// To the wire with the port's other frames ([`AcmePort::tx`]): counted, traced and sent
    /// (or dropped, with no wire) as they are.
    fn transmit(&mut self, frame: &[u8], step: u64, what: &str) -> bool {
        self.notes.push(format!("ACME| step {step} frame out, {} bytes: {what}", frame.len()));
        self.tx.push(frame.to_vec());
        true
    }
    /// The port traces every frame for its station as it arrives ([`AcmePort::receive`]).
    fn trace_received(&mut self, _frame: &[u8], _step: u64) {}
    fn dropped(&mut self) {
        self.discarded();
    }
    fn note(&mut self, line: String) {
        self.notes.push(line);
    }
}

/// A port line that says something was lost, dropped, discarded, refused or not learned, with
/// the failure mark (`ACME| !`), as the RISC port marks its lines.
fn marked(line: String) -> String {
    let says = ["lost", "dropped", "discarded", "refused", "not learned"].iter().any(|w| line.contains(w));
    match line.strip_prefix("ACME| ") {
        Some(rest) if says && !rest.starts_with('!') => format!("ACME| ! {rest}"),
        _ => line,
    }
}

fn station_sap(s: &AcmeSap) -> StationSap {
    StationSap { sap: s.sap, kind: s.kind, flags: s.flags, correlator: s.correlator, conn: s.conn }
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A MIB get's or get-next's answer for the log: each variable as `tree:oid=value` (a value
/// other than 4 bytes in hex), or `tree:oid=none` for one with no such name.
fn mib_answer_text(out: &[u8], count: usize) -> String {
    let be16 = |o: usize| out.get(o..o + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]])) as usize;
    let be32 = |o: usize| out.get(o..o + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let mut at = 4;
    let mut vars = Vec::new();
    for _ in 0..count {
        let (tree, ol) = (be16(at), be16(at + 2));
        let oid: Vec<String> = (0..ol / 4).map(|k| be32(at + 6 + 4 * k).to_string()).collect();
        at += 6 + ol;
        let (status, vl) = (be32(at), be16(at + 4));
        let value = match (status, vl) {
            (0, 4) => be32(at + 8).to_string(),
            (0, _) => out.get(at + 8..at + 8 + vl).map_or_else(String::new, hex),
            _ => "none".to_string(),
        };
        at += if status == 0 { 8 + vl } else { 8 };
        vars.push(format!("{tree:x}:{}={value}", oid.join(".")));
    }
    vars.join(" ")
}

pub(crate) fn mac_text(m: &[u8; 6]) -> String {
    m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// EBCDIC letters and digits as text, anything else as `.`.
fn ebcdic_text(b: &[u8]) -> String {
    b.iter()
        .map(|&c| match c {
            0xc1..=0xc9 => (b'A' + (c - 0xc1)) as char,
            0xd1..=0xd9 => (b'J' + (c - 0xd1)) as char,
            0xe2..=0xe9 => (b'S' + (c - 0xe2)) as char,
            0xf0..=0xf9 => (b'0' + (c - 0xf0)) as char,
            0x40 => ' ',
            _ => '.',
        })
        .collect()
}

solstice_formats::state_struct!(AcmeSap { sap, kind, flags, correlator, conn, registered, reg_conn });
impl solstice_formats::state::State for UpKind {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        let (tag, conn) = match *self {
            UpKind::LlcConfig => (0, 0),
            UpKind::ActivateLower => (1, 0),
            UpKind::LowerConfig => (2, 0),
            UpKind::PortStatus => (3, 0),
            UpKind::MacStatus => (4, 0),
            UpKind::UnitData => (5, 0),
            UpKind::Datagram => (6, 0),
            UpKind::TraceData => (7, 0),
            UpKind::Station(c) => (8, c),
        };
        w.u8(tag);
        w.u32(conn);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let tag = r.u8()?;
        let conn = r.u32()?;
        Ok(match tag {
            0 => UpKind::LlcConfig,
            1 => UpKind::ActivateLower,
            2 => UpKind::LowerConfig,
            3 => UpKind::PortStatus,
            4 => UpKind::MacStatus,
            5 => UpKind::UnitData,
            6 => UpKind::Datagram,
            7 => UpKind::TraceData,
            8 => UpKind::Station(conn),
            _ => return Err(r.error("not a 2617 request's kind")),
        })
    }
}
solstice_formats::state_struct!(UpCall { on, kind, block, data, data_in, after });
solstice_formats::state_struct!(CiscCompletion { wire, reply, data_in });
// the whole port, as the RISC port's `LanIoa` keeps its own: a line varied on, TCP/IP started,
// resumes where it stood (the wire is the build's, attached again from the declaration)
solstice_formats::state_struct!(AcmePort {
    link, adapter_mac, activation, lower_name, mac_activation, mac_conn, mac_status_sent, saps, ip, tx, llc_config,
    mac_config, llc_conn, up, status_taken, failed, notes, mib, counts, trace, stations
} skip {
    // the declared card: a CISC MFIOP keeps the one its port ran as in its own state (the RISC
    // port is always a 2617, so its state has no card)
    card = super::LanCard::C2617,
    // the IPX frames counted from the resume on
    ipx = super::ipx::AcmeIpx::default(),
    // the link as the machine finds it again at its first look after a resume
    link_down = false,
    restarting = false
});
solstice_formats::state_struct!(AcmeCounts { frames_in, frames_out, frames_dropped, frames_ignored, frames_discarded, rx_undelivered, looks, looks_active });

impl solstice_formats::state::State for UpOn {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        let (tag, id) = match *self {
            UpOn::Control => (0, 0),
            UpOn::Llc(id) => (1, id),
            UpOn::Mac(id) => (2, id),
            UpOn::Conn(id) => (3, id),
        };
        w.u8(tag);
        w.u32(id);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let tag = r.u8()?;
        let id = r.u32()?;
        Ok(match tag {
            0 => UpOn::Control,
            1 => UpOn::Llc(id),
            2 => UpOn::Mac(id),
            3 => UpOn::Conn(id),
            _ => return Err(r.error("not a 2617 request's connection")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_bus::ipcf::ServiceSelector;

    const MAC: [u8; 6] = [0x02, 0x04, 0xac, 0x03, 0x32, 0x32];
    /// The Activate's DATA-OUT as the system sends it for the line: "ETHLLCAE" and 12 bytes.
    const NAME: [u8; 20] = [0xc5, 0xe3, 0xc8, 0xd3, 0xd3, 0xc3, 0xc1, 0xc5, 0x00, 0x4d, 0xa6, 0x00, 0, 0, 1, 1, 0, 0, 0, 0];

    fn activate_block() -> Vec<u8> {
        let mut b = vec![0u8; 0x2c];
        b[0..2].copy_from_slice(&0x2cu16.to_be_bytes());
        b[2..4].copy_from_slice(&0x0aa3u16.to_be_bytes());
        b[4] = 0x40;
        b[6..8].copy_from_slice(&0x14u16.to_be_bytes());
        b[0x18..0x1c].copy_from_slice(&super::super::LLC_PROGRAM.to_be_bytes());
        b[0x24..0x28].copy_from_slice(&super::super::LLC_PROGRAM.to_be_bytes());
        b
    }

    fn cmd<'a>(block: &'a [u8], data_out: &'a [u8]) -> Command<'a> {
        Command { code: u16::from_be_bytes([block[2], block[3]]), block, data_out, conn: 2, selector: ServiceSelector::IOP_CONTROL, activation: 0, request_id: 1, step: 100 }
    }

    /// A completion of request 3: `form`, `status`, DATA-IN `data`, a reply page with one word.
    fn done(form: u8, status: u32, data: Vec<u8>) -> CiscCompletion {
        let mut wire = [0u8; 12];
        wire[3] = form;
        wire[4..8].copy_from_slice(&3u32.to_be_bytes());
        wire[8..12].copy_from_slice(&status.to_be_bytes());
        let mut reply = vec![0u8; 0x40];
        reply[0x10..0x14].copy_from_slice(&[0, 0, 0, 7]);
        CiscCompletion { wire, reply, data_in: data }
    }

    /// The link stations are the RISC port's: a remote's XID calling in on an LLC type 2 SAP
    /// that takes calls makes a station and asks the system (`0x4c20` kind 2, the RISC port's
    /// record, which the CISC system takes as it is), up in the CISC envelope on the connection
    /// that opened the SAP, naming the RISC port's reply area.
    #[test]
    fn a_remote_calling_in_on_an_llc2_sap_asks_the_system_as_the_risc_port_does() {
        let mut p = AcmePort::new(MAC, 0);
        p.saps = vec![AcmeSap { sap: 0x04, kind: 3, flags: 0x0140, correlator: 9, conn: 5, registered: 0, reg_conn: 0 }];
        let peer = [0x02, 0x04, 0xac, 0x05, 0x43, 0x21];
        let llc = [0x04, 0x04, 0xbf, 0x32, 0x00, 0x00];
        let frame = [&MAC[..], &peer[..], &(llc.len() as u16).to_be_bytes()[..], &llc[..], &[0u8; 40][..]].concat();
        p.receive(&frame, 7);
        assert_eq!(p.stations.list.len(), 1, "{:?}", p.notes);
        let up: Vec<&UpCall> = p.up.iter().filter(|u| matches!(u.kind, UpKind::Station(_))).collect();
        assert_eq!(up.len(), 1);
        assert_eq!((up[0].on, up[0].kind, &up[0].block[2..4]), (UpOn::Conn(5), UpKind::Station(5), &[0x4c, 0x20][..]));
        assert_eq!(up[0].data_in, crate::lan::stations::XID_REPLY_AREA.value());
        assert_eq!(&up[0].block[0x10..0x16], &peer[..]);
    }

    /// The communications trace is the RISC port's: a frame the port receives is recorded, and
    /// the stop sends the buffer up as a `0x4101` on the connection the trace started on, in the
    /// CISC envelope (its block and its records, not the RISC transport's buffer).
    #[test]
    fn a_trace_buffer_goes_up_as_the_risc_ports_record_in_the_cisc_envelope() {
        let mut p = AcmePort::new(MAC, 0);
        // the CISC STRCMNTRC's start: +4 0x18 with no filter (+6 = 0), both directions,
        // a 0x102c buffer, 1514 bytes of a frame
        let start = crate::testing::block_of("00180101001800000000000000000300102c010005ea0000");
        let mut notes = solstice_bus::ioa::Notes::default();
        let c = Command { conn: 7, ..cmd(&start, &[0; 24]) };
        assert!(matches!(p.trace.start(&c, &mut notes), Outcome::CompleteWith { status: 0, .. }));
        let frame = [&MAC[..], &[0x02, 0, 0, 0, 0, 1][..], &[0x08, 0x06][..], &[0x22; 46][..]].concat();
        p.receive(&frame, 5);
        let stop = crate::testing::block_of("000e01030000000000000000 0000");
        p.trace.stop_answer(&Command { conn: 7, ..cmd(&stop, &[]) }).unwrap();
        p.trace_up(100);
        let up: Vec<&UpCall> = p.up.iter().filter(|u| u.kind == UpKind::TraceData).collect();
        assert_eq!(up.len(), 1);
        assert_eq!((up[0].on, &up[0].block[2..4]), (UpOn::Conn(7), &[0x41, 0x01][..]));
        assert_eq!(up[0].data.len(), u16::from_be_bytes([up[0].block[4], up[0].block[5]]) as usize);
        assert_eq!(p.report().iter().find(|(k, _)| *k == "trace_records").map(|(_, v)| *v), Some(1));
    }

    /// The port counts what the wire brings as the RISC port does: every frame in, another
    /// station's ignored, one for this station nothing takes discarded (and, a line varied on,
    /// undelivered); the report names them by the RISC port's keys.
    #[test]
    fn the_port_counts_the_frames_it_ignores_and_discards() {
        let mut p = AcmePort::new(MAC, 0);
        let frame = |to: [u8; 6]| [&to[..], &[0x02, 0, 0, 0, 0, 1][..], &[0x08, 0x06][..], &[0x22; 46][..]].concat();
        p.receive(&frame([0x02, 9, 9, 9, 9, 9]), 1);
        p.receive(&frame(MAC), 2);
        p.activation = Some((1, Vec::new()));
        p.receive(&frame(MAC), 3);
        let r = p.report();
        let g = |k: &str| r.iter().find(|(n, _)| *n == k).map(|(_, v)| *v);
        assert_eq!((g("frames_in"), g("frames_ignored"), g("frames_discarded"), g("rx_undelivered")), (Some(3), Some(1), Some(2), Some(1)));
        assert_eq!(g("saps_open"), Some(0));
    }

    #[test]
    fn a_port_status_completed_with_status_zero_and_no_data_in_is_taken() {
        let mut p = AcmePort::new(MAC, 0);
        let c = done(0x42, 0, Vec::new());
        assert!(c.ok() && !c.error());
        p.config_answered(UpKind::PortStatus, &c, 5);
        assert_eq!(p.status_taken, Some(true));
        let line = p.drain().concat();
        assert!(line.contains("status 00000000 (completed, status 0)") && line.contains("DATA-IN 0 bytes"), "{line}");
        assert!(line.contains("nonzero: 0x13..0x14"), "the reply page is kept: {line}");
    }

    #[test]
    fn a_nonzero_status_or_an_error_completion_is_not_taken() {
        for (form, status) in [(0x42, 0x0315_0000), (0xc2, 0)] {
            let mut p = AcmePort::new(MAC, 0);
            p.config_answered(UpKind::PortStatus, &done(form, status, Vec::new()), 5);
            assert_eq!(p.status_taken, Some(false), "{form:02x}");
            assert_eq!(p.failed.len(), 1);
            let line = p.drain().concat();
            assert!(line.contains("did NOT complete") && !line.contains("completed the port's status with success"), "{line}");
            // a configuration ended so is not kept, and asks for nothing below
            let mut p = AcmePort::new(MAC, 0);
            p.config_answered(UpKind::LlcConfig, &done(form, status, llc_config()), 5);
            assert!(p.llc_config.is_none() && p.up.is_empty());
        }
    }

    /// The LLC's configuration as the system answers it, naming "ETHMACAE".
    fn llc_config() -> Vec<u8> {
        let mut d = vec![0u8; 0x100];
        d[0x1e..0x20].copy_from_slice(&16u16.to_be_bytes());
        d[0x20..0x28].copy_from_slice(&[0xc5, 0xe3, 0xc8, 0xd4, 0xc1, 0xc3, 0xc1, 0xc5]);
        d[0x28..0x30].copy_from_slice(&[0x00, 0x4d, 0xa6, 0x00, 0, 0, 1, 1]);
        d
    }

    // 1 -- the activation of the LLC a1000040, then the LLC connection and the port up.
    #[test]
    fn the_llc_is_activated_configured_connected_and_says_it_is_operational() {
        let mut p = AcmePort::new(MAC, 0);
        let b = activate_block();
        let o = p.activate(&cmd(&b, &NAME));
        let Outcome::CompleteWith { status, reply: Reply::Blob(blob) } = o else { panic!("{o:?}") };
        assert_eq!(status, 0x0100_0000);
        assert_eq!(&blob[..4], &ACTIVATION_ID.value().to_be_bytes());
        // the LLC asks for its configuration by the activation's name
        let up = std::mem::take(&mut p.up);
        assert_eq!(up.len(), 1);
        assert_eq!((up[0].on, up[0].kind), (UpOn::Control, UpKind::LlcConfig));
        assert_eq!(&up[0].block[0..8], &[0x00, 0x1c, 0x0a, 0xa2, 0x80, 0x00, 0x00, 0x10]);
        assert_eq!(&up[0].block[8..0x18], &NAME[..16]);
        // its answer names the MAC below it: the IOP asks the system to activate it (0x0aa1)
        p.config_answered(UpKind::LlcConfig, &done(0x02, 0, llc_config()), 110);
        let up = std::mem::take(&mut p.up);
        assert_eq!((up.len(), up[0].on, up[0].kind, up[0].data_in), (1, UpOn::Control, UpKind::ActivateLower, 0));
        assert_eq!(&up[0].block[..8], &[0x00, 0x18, 0x0a, 0xa1, 0, 0, 0x00, 0x10]);
        assert_eq!(&up[0].block[8..0x18], &llc_config()[0x20..0x30], "the configuration's 16-byte form of the name");
        // the system takes it: status 0x01010000, not a failure
        p.config_answered(UpKind::ActivateLower, &done(0x02, ACTIVATE_REQUEST_DONE.value(), Vec::new()), 112);
        assert!(p.up.is_empty() && p.failed.is_empty());
        // a refusal (the blank-padded name's 0x03150000) is one
        let mut q = AcmePort::new(MAC, 0);
        q.config_answered(UpKind::ActivateLower, &done(0x02, 0x0315_0000, Vec::new()), 112);
        assert_eq!(q.failed.len(), 1);
        // the system activates the MAC; the MAC asks for its configuration by that name
        let mut mb = activate_block();
        mb[0x18..0x1c].copy_from_slice(&super::super::ETHERNET_MAC_PROGRAM.to_be_bytes());
        let mac_name: Vec<u8> = llc_config()[0x20..0x30].iter().copied().chain([0u8; 4]).collect();
        let Outcome::CompleteWith { status, reply: Reply::Blob(blob) } = p.activate(&cmd(&mb, &mac_name)) else { panic!() };
        assert_eq!((status, &blob[..4]), (0x0100_0000, &MAC_ACTIVATION_ID.value().to_be_bytes()[..]));
        let up = std::mem::take(&mut p.up);
        assert_eq!(up[0].kind, UpKind::LowerConfig);
        assert_eq!(&up[0].block[8..0x10], &[0xc5, 0xe3, 0xc8, 0xd4, 0xc1, 0xc3, 0xc1, 0xc5]);
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, vec![0u8; 0x76]), 120);
        assert_eq!(p.link.mac, MAC, "a zero line address: the adapter's own");
        // the connection: the link up, the status owed on it
        p.connection_opened(3, 0x109, ACTIVATION_ID.value(), 1, 200, 100_000).unwrap();
        assert_eq!(p.link.state, super::super::LinkState::Ready);
        let up = std::mem::take(&mut p.up);
        assert_eq!(up[0].on, UpOn::Llc(0x109));
        assert_eq!(&up[0].block[..0x10], &[0x00, 0x1c, 0x4d, 0x1a, 0, 0, 0, 5, 0, 0, 0, 0, 0x12, 0x00, 0x20, 0x00]);
        assert!(up[0].after > 100_000, "after the open's op-end");
        let lines = p.drain();
        assert!(lines.iter().any(|l| l.contains("ETHLLCAE")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("Detached -> Ready: LAP initialized")), "{lines:?}");
        // the second connection to the LLC (0080/0080, for the SAPs): the link stays up,
        // no detach and no second wake; the port's status goes on it too
        let woken = p.link.trace.len();
        p.connection_opened(5, 0x10b, ACTIVATION_ID.value(), 0x80, 300, 100_000).unwrap();
        assert_eq!(p.link.state, super::super::LinkState::Ready);
        assert_eq!(p.link.trace.len(), woken, "no transition: {:?}", &p.link.trace[woken..]);
        assert_eq!(p.llc_conn, Some((5, 0x10b)));
        let up = std::mem::take(&mut p.up);
        assert_eq!((up.len(), up[0].on, up[0].kind), (1, UpOn::Llc(0x10b), UpKind::PortStatus));
        let lines = p.drain();
        assert!(!lines.iter().any(|l| l.contains("-> Detached")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("the link stays Ready")), "{lines:?}");
    }

    /// The RISC system activates the MAC by its program before the LLC: the MAC keeps its
    /// activation through the LLC's and the LLC's configuration asks for no activation of the
    /// layer below, on every vary-on.
    #[test]
    fn a_mac_activated_before_the_llc_stays_and_is_not_asked_for_again() {
        let mut p = AcmePort::new(MAC, 0);
        let mut mb = activate_block();
        mb[0x18..0x1c].copy_from_slice(&super::super::ETHERNET_MAC_PROGRAM.to_be_bytes());
        let mac_name: Vec<u8> = llc_config()[0x20..0x30].iter().copied().chain([0u8; 4]).collect();
        let Outcome::CompleteWith { reply: Reply::Blob(blob), .. } = p.activate(&cmd(&mb, &mac_name)) else { panic!() };
        assert_eq!(&blob[..4], &MAC_ACTIVATION_ID.value().to_be_bytes());
        assert_eq!(std::mem::take(&mut p.up)[0].kind, UpKind::LowerConfig);
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, vec![0u8; 0x76]), 10);
        p.activate(&cmd(&activate_block(), &NAME));
        assert!(p.mac_activation.is_some() && p.mac_config.is_some(), "the LLC's activation leaves the MAC's");
        assert_eq!(std::mem::take(&mut p.up)[0].kind, UpKind::LlcConfig);
        p.config_answered(UpKind::LlcConfig, &done(0x02, 0, llc_config()), 20);
        assert!(p.up.is_empty(), "no 0x0aa1: the MAC is active: {:?}", p.up);
        assert!(p.lower_name.is_some());
        // the next vary-on, the same way
        p.deactivate(30);
        p.activate(&cmd(&mb, &mac_name));
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, vec![0u8; 0x76]), 40);
        p.activate(&cmd(&activate_block(), &NAME));
        assert!(p.mac_activation.is_some() && p.mac_config.is_some());
        p.up.clear();
        p.config_answered(UpKind::LlcConfig, &done(0x02, 0, llc_config()), 50);
        assert!(p.up.is_empty(), "no 0x0aa1 the second time either: {:?}", p.up);
        // the CISC system's next vary-on still asks for the MAC
        let mut q = port_with_mac();
        q.deactivate(60);
        q.activate(&cmd(&activate_block(), &NAME));
        assert!(q.mac_activation.is_none());
        q.up.clear();
        q.config_answered(UpKind::LlcConfig, &done(0x02, 0, llc_config()), 70);
        assert_eq!(q.up[0].kind, UpKind::ActivateLower);
    }

    /// A port whose MAC the system activated (id [`MAC_ACTIVATION_ID`]).
    fn port_with_mac() -> AcmePort {
        let mut p = AcmePort::new(MAC, 0);
        p.activate(&cmd(&activate_block(), &NAME));
        p.config_answered(UpKind::LlcConfig, &done(0x02, 0, llc_config()), 1);
        let mut mb = activate_block();
        mb[0x18..0x1c].copy_from_slice(&super::super::ETHERNET_MAC_PROGRAM.to_be_bytes());
        p.activate(&cmd(&mb, &llc_config()[0x20..0x34]));
        p.up.clear();
        p
    }

    #[test]
    fn the_mac_says_it_is_operational_once_on_its_data_connection_only() {
        let mut p = port_with_mac();
        // the LLC's connections: the LLC's code, never the MAC's
        p.connection_opened(3, 0x109, ACTIVATION_ID.value(), 1, 10, 100).unwrap();
        p.connection_opened(5, 0x10b, ACTIVATION_ID.value(), 0x80, 12, 100).unwrap();
        let up = std::mem::take(&mut p.up);
        assert!(up.iter().all(|u| u.kind == UpKind::PortStatus && u.block[0x0c..0x10] == PORT_OPERATIONAL.value().to_be_bytes()), "{up:?}");
        // the MAC's 1/1 connection: nothing
        p.connection_opened(4, 0x10a, MAC_ACTIVATION_ID.value(), 1, 14, 100).unwrap();
        assert!(p.up.is_empty());
        // its data connection: one status, 12001000, on it
        p.connection_opened(6, 0x10c, MAC_ACTIVATION_ID.value(), MAC_DATA_PAIR.value(), 20, 100).unwrap();
        let up = std::mem::take(&mut p.up);
        assert_eq!(up.len(), 1);
        assert_eq!((up[0].on, up[0].kind), (UpOn::Mac(0x10c), UpKind::MacStatus));
        assert_eq!(up[0].block.len(), 0x18);
        assert_eq!(&up[0].block[..0x10], &[0x00, 0x18, 0x4d, 0x1a, 0, 0, 0, 5, 0, 0, 0, 0, 0x12, 0x00, 0x10, 0x00]);
        // a second data connection of the same activation: no second status
        p.connection_opened(7, 0x10d, MAC_ACTIVATION_ID.value(), MAC_DATA_PAIR.value(), 30, 100).unwrap();
        assert!(p.up.is_empty());
        // a new activation of the MAC may say it once more
        let mut mb = activate_block();
        mb[0x18..0x1c].copy_from_slice(&super::super::ETHERNET_MAC_PROGRAM.to_be_bytes());
        p.activate(&cmd(&mb, &llc_config()[0x20..0x34]));
        p.up.clear();
        p.connection_opened(8, 0x10e, MAC_ACTIVATION_ID.value(), MAC_DATA_PAIR.value(), 40, 100).unwrap();
        assert_eq!(p.up.len(), 1);
    }

    /// The link down fails the adapter on the MAC's data connection; the system's recovery opens
    /// the connections again, answered failed while the link is down and operational once it is up.
    #[test]
    fn a_link_down_fails_the_adapter_and_the_recovery_finds_it_as_the_link_is() {
        let mut p = port_with_mac();
        p.link_changed(true, 5);
        assert!(p.up.is_empty(), "no line varied on: nothing to tell");
        p.link_changed(false, 6);
        p.connection_opened(5, 0x10b, ACTIVATION_ID.value(), 0x80, 10, 100).unwrap();
        p.connection_opened(6, 0x10c, MAC_ACTIVATION_ID.value(), MAC_DATA_PAIR.value(), 20, 100).unwrap();
        p.up.clear();
        let code = |u: &UpCall| u32::from_be_bytes([u.block[0x0c], u.block[0x0d], u.block[0x0e], u.block[0x0f]]);
        p.link_changed(true, 30);
        let up = std::mem::take(&mut p.up);
        assert_eq!(up.len(), 1);
        assert_eq!((up[0].on, up[0].kind, code(&up[0])), (UpOn::Mac(0x10c), UpKind::MacStatus, LINK_FAILED.value()));
        // the recovery's opens while the link is still down: failed, both
        p.deactivate(40);
        p.connection_opened(7, 0x10d, ACTIVATION_ID.value(), 0x80, 50, 100).unwrap();
        p.connection_opened(8, 0x10e, MAC_ACTIVATION_ID.value(), MAC_DATA_PAIR.value(), 60, 100).unwrap();
        let up = std::mem::take(&mut p.up);
        assert_eq!(up.iter().map(code).collect::<Vec<_>>(), [PORT_FAILED.value(), LINK_FAILED.value()]);
        // and once it is up: operational, both
        p.link_changed(false, 70);
        assert!(p.up.is_empty(), "the port says nothing of the link coming back");
        p.deactivate(80);
        p.connection_opened(9, 0x10f, ACTIVATION_ID.value(), 0x80, 90, 100).unwrap();
        p.connection_opened(10, 0x110, MAC_ACTIVATION_ID.value(), MAC_DATA_PAIR.value(), 100, 100).unwrap();
        let up = std::mem::take(&mut p.up);
        assert_eq!(up.iter().map(code).collect::<Vec<_>>(), [PORT_OPERATIONAL.value(), MAC_OPERATIONAL.value()]);
    }

    #[test]
    fn a_refused_mac_status_is_logged_and_never_retried() {
        for (form, status) in [(0xc2, 0), (0x02, 0x0301_0000)] {
            let mut p = port_with_mac();
            p.connection_opened(6, 0x10c, MAC_ACTIVATION_ID.value(), MAC_DATA_PAIR.value(), 20, 100).unwrap();
            p.up.clear();
            p.config_answered(UpKind::MacStatus, &done(form, status, Vec::new()), 30);
            assert_eq!(p.failed.len(), 1);
            assert!(p.up.is_empty(), "no retry");
            p.connection_opened(6, 0x10c, MAC_ACTIVATION_ID.value(), MAC_DATA_PAIR.value(), 40, 100).unwrap();
            assert!(p.up.is_empty(), "not again on the same activation");
            assert!(p.drain().concat().contains("did NOT complete the port's MacStatus"));
        }
    }

    #[test]
    fn the_saps_the_system_opens_get_a_result_record_each_and_the_count_in_the_blob() {
        // the system's 0x0c0d as a V3R2 vary-on sends it: SSAPs 04, 12, AA, C8 and 00
        let block = [&[0x00, 0x28, 0x0c, 0x0d, 0x00, 0x64, 0x00, 0x05][..], &[0u8; 0x20][..]].concat();
        let d: Vec<u8> = [(0x04, 0x03, 0x0140), (0x12, 0x01, 0), (0xaa, 0x01, 0), (0xc8, 0x01, 0x0220), (0x00, 0x01, 0x0300)]
            .iter()
            .enumerate()
            .flat_map(|(i, (sap, kind, flags))| {
                let mut e = vec![0u8; SAP_ENTRY_LEN];
                e[0] = *sap;
                e[1] = *kind;
                e[2..4].copy_from_slice(&(*flags as u16).to_be_bytes());
                e[4..8].copy_from_slice(&(i as u32 + 1).to_be_bytes());
                e
            })
            .collect();
        let saps = sap_entries(&block, &d, 5).unwrap();
        assert_eq!(saps.len(), 5);
        assert_eq!(saps[3], AcmeSap { sap: 0xc8, kind: 1, flags: 0x0220, correlator: 4, conn: 5, registered: 0, reg_conn: 0 });
        let (r, blob) = sap_results(&saps);
        assert_eq!(r.len(), 5 * SAP_RESULT_LEN);
        assert_eq!(&r[0..12], &[0, 0, 0, 0, 0, 0, 0, 1, 0xe2, 0xc1, 0xd7, 0x04]);
        assert_eq!(blob, [0, 0, 0, 0, 0, 0, 0xcc, 0x0d, 0, 0, 0, 5, 0, 0, 0, 0]);
        // the vary-off's close-all names every open SAP's handle
        let h = close_handles(&[0x00, 0x08, 0x0c, 0x0e, 0x01, 0x2c, 0xff, 0xff], &[], &saps).unwrap();
        assert_eq!(h, vec![0xe2c1_d704, 0xe2c1_d712, 0xe2c1_d7aa, 0xe2c1_d7c8, 0xe2c1_d700]);
        assert_eq!(close_handles(&[0x00, 0x08, 0x0c, 0x0e, 0x00, 0x04, 0x00, 0x01], &[0xe2, 0xc1, 0xd7, 0xaa], &saps).unwrap(), vec![0xe2c1_d7aa]);
        assert!(close_handles(&[0x00, 0x08, 0x0c, 0x0e, 0x00, 0x08, 0x00, 0x01], &[0; 8], &saps).is_err());
        // STRTCP's 0x0c0f: AA then 00 registered for unit data on connection 7; ENDTCP's undoes it
        let mut saps = saps;
        let entry = |reg: u8, sap: u8| {
            let mut e = vec![0u8; SAP_ENTRY_LEN];
            e[0] = 0x80;
            e[3] = reg;
            e[4..8].copy_from_slice(&(0xe2c1_d700u32 | sap as u32).to_be_bytes());
            e
        };
        let strtcp = [entry(0xa0, 0xaa), entry(0xa0, 0x00)].concat();
        let (r, last, n) = modify_saps(&[0x00, 0x08, 0x0c, 0x0f, 0x00, 0x28, 0x00, 0x02], &strtcp, &mut saps, 7).unwrap();
        assert_eq!((last, n, r.len()), (0, 2, 2 * SAP_RESULT_LEN));
        assert_eq!(&r[..12], &[0, 0, 0, 0, 0, 0, 0, 3, 0xe2, 0xc1, 0xd7, 0xaa], "the AA entry's correlator echoed");
        let aa = saps.iter().find(|s| s.sap == 0xaa).unwrap();
        assert_eq!((aa.registered, aa.reg_conn), (0x20, 7));
        let endtcp = [entry(0x20, 0xaa), entry(0x20, 0x00)].concat();
        modify_saps(&[0x00, 0x08, 0x0c, 0x0f, 0x00, 0x28, 0x00, 0x02], &endtcp, &mut saps, 7).unwrap();
        assert!(saps.iter().all(|s| s.registered == 0));
        // the CISC system's record: a 0x28-byte block, the length field the 0x64-byte DATA-OUT
        // (room for five entries), two used and the rest zero
        let mut cisc_block = vec![0u8; 0x28];
        cisc_block[..8].copy_from_slice(&[0x00, 0x28, 0x0c, 0x0f, 0x00, 0x64, 0x00, 0x02]);
        let mut cisc = strtcp.clone();
        cisc.resize(0x64, 0);
        let (r, last, n) = modify_saps(&cisc_block, &cisc, &mut saps, 7).unwrap();
        assert_eq!((last, n, r.len()), (0, 2, 2 * SAP_RESULT_LEN));
        assert!(saps.iter().filter(|s| s.sap == 0xaa || s.sap == 0x00).all(|s| (s.registered, s.reg_conn) == (0x20, 7)));
        // ... but not with a third entry hiding in the room, nor a block with more than zeros
        let mut hidden = cisc.clone();
        hidden[0x28..0x3c].copy_from_slice(&entry(0xa0, 0x12));
        assert!(modify_saps(&cisc_block, &hidden, &mut saps, 7).is_err());
        let mut odd = cisc_block.clone();
        odd[0x10] = 1;
        assert!(modify_saps(&odd, &cisc, &mut saps, 7).is_err());
        modify_saps(&[0x00, 0x08, 0x0c, 0x0f, 0x00, 0x28, 0x00, 0x02], &endtcp, &mut saps, 7).unwrap();
        // a handle of no open SAP: its record and the command's status say so
        let (r, last, _) = modify_saps(&[0x00, 0x08, 0x0c, 0x0f, 0x00, 0x14, 0x00, 0x01], &entry(0xa0, 0x42), &mut saps, 7).unwrap();
        assert_eq!((last, &r[0..4]), (SAP_NOT_OPEN.value(), &SAP_NOT_OPEN.value().to_be_bytes()[..]));
        // a length that is not the entries': not taken
        assert!(sap_entries(&[0x00, 0x28, 0x0c, 0x0d, 0x00, 0x60, 0x00, 0x05], &d, 5).is_err());
    }

    #[test]
    fn the_mac_configuration_record_carries_the_addresses_and_the_lines_configuration() {
        let mut p = AcmePort::new(MAC, 0);
        let mut d = vec![0u8; 0x76];
        d[..6].copy_from_slice(&[0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee]);
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, d.clone()), 1);
        let c = p.mac_config_record();
        assert_eq!(c.len(), 0xb8);
        assert_eq!(&c[0..6], &MAC);
        assert_eq!(&c[6..12], &[0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee]);
        assert_eq!(&c[0x42..0xb6], &d[..0x74], "the line's configuration, under the tail");
        assert_eq!(&c[0xb6..], &[0x00, 0x1e]);
    }

    #[test]
    fn unit_data_goes_out_as_ethernet_ii_or_802_3_frames() {
        let open = [
            AcmeSap { sap: 0x00, kind: 1, flags: 0x0300, correlator: 5, conn: 5, registered: 0x20, reg_conn: 7 },
            AcmeSap { sap: 0xaa, kind: 1, flags: 0, correlator: 3, conn: 5, registered: 0x20, reg_conn: 7 },
        ];
        let entry = |sap: u8, count: u16, ri: u16, dl: u16| {
            let mut e = vec![0u8; UNIT_DATA_ENTRY_LEN];
            e[0..4].copy_from_slice(&[0x00, 0x1a, 0x0d, 0x11]);
            e[4..6].copy_from_slice(&count.to_be_bytes());
            e[8..12].copy_from_slice(&(0xe2c1_d700u32 | sap as u32).to_be_bytes());
            e[0x0c..0x12].copy_from_slice(&[0xff; 6]);
            e[0x12] = 0xaa;
            e[0x16..0x18].copy_from_slice(&ri.to_be_bytes());
            e[0x18..0x1a].copy_from_slice(&dl.to_be_bytes());
            e
        };
        // an ARP request (type 0806, 28 bytes) on the type user, then 4 bytes of SNAP data on AA
        let arp: Vec<u8> = [&[0x08, 0x06][..], &[0x11; 28][..]].concat();
        let block = [entry(0x00, 30, 0, 0), entry(0xaa, 0, 0, 4)].concat();
        let data = [&arp[..], &[1, 2, 3, 4][..]].concat();
        let f = unit_data_frames(&block, &data, &open, &MAC, 7, crate::acme::LanCard::C2617).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(&f[0].0[..14], &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02, 0x04, 0xac, 0x03, 0x32, 0x32, 0x08, 0x06]);
        assert_eq!(f[0].0.len(), 12 + 30);
        assert_eq!(&f[1].0[12..], &[0x00, 0x07, 0xaa, 0xaa, 0x03, 1, 2, 3, 4]);
        // a handle of no open SAP, a short DATA-OUT, a torn block: not taken
        assert!(unit_data_frames(&entry(0x42, 2, 0, 0), &[8, 6], &open, &MAC, 7, crate::acme::LanCard::C2617).is_err());
        assert!(unit_data_frames(&entry(0x00, 30, 0, 0), &arp[..10], &open, &MAC, 7, crate::acme::LanCard::C2617).is_err());
        assert!(unit_data_frames(&block[..0x20], &data, &open, &MAC, 7, crate::acme::LanCard::C2617).is_err());
    }

    /// A 2625's entry names handle 0: the SAP the sending connection holds unit data on, which
    /// must be one -- held on two (SAP 00 and AA), the record is not taken.
    #[test]
    fn a_2625s_handle_0_entry_needs_one_sap_with_unit_data() {
        let mut open = vec![AcmeSap { sap: 0x00, kind: 1, flags: 0, correlator: 2, conn: 5, registered: 0x20, reg_conn: 5 }];
        let mut e = vec![0u8; UNIT_DATA_ENTRY_LEN];
        e[0..4].copy_from_slice(&[0x00, 0x1a, 0x0d, 0x11]);
        e[4..6].copy_from_slice(&30u16.to_be_bytes());
        e[0x0c..0x12].copy_from_slice(&[0xff; 6]);
        let arp: Vec<u8> = [&[0x08, 0x06][..], &[0x11; 28][..]].concat();
        let c2625 = crate::acme::LanCard::C2625;
        let f = unit_data_frames(&e, &arp, &open, &MAC, 5, c2625).unwrap();
        assert_eq!((f.len(), &f[0].0[12..14]), (1, &[0x08, 0x06][..]));
        // another connection holds none; the 2617 takes no handle 0
        assert!(unit_data_frames(&e, &arp, &open, &MAC, 7, c2625).unwrap_err().contains("on no SAP"));
        assert!(unit_data_frames(&e, &arp, &open, &MAC, 5, crate::acme::LanCard::C2617).is_err());
        open.push(AcmeSap { sap: 0xaa, kind: 1, flags: 0, correlator: 3, conn: 5, registered: 0x20, reg_conn: 5 });
        let why = unit_data_frames(&e, &arp, &open, &MAC, 5, c2625).unwrap_err();
        assert!(why.contains("SAPs 00 and aa"), "{why}");
    }

    #[test]
    fn a_received_frame_goes_up_on_the_connection_that_owns_its_sap() {
        let mut open = vec![
            AcmeSap { sap: 0x00, kind: 1, flags: 0x0300, correlator: 5, conn: 5, registered: 0x20, reg_conn: 7 },
            AcmeSap { sap: 0xaa, kind: 1, flags: 0, correlator: 3, conn: 5, registered: 0, reg_conn: 0 },
            AcmeSap { sap: 0xc8, kind: 1, flags: 0x0220, correlator: 4, conn: 5, registered: 0, reg_conn: 0 },
        ];
        // an ARP reply to us (Ethernet II): its data from the type field, up on 7 under 00's correlator
        let mut f = [&MAC[..], &[0x02, 0, 0, 0, 0, 1][..], &[0x08, 0x06][..], &[0x22; 28][..]].concat();
        let (b, d, conn) = received(&f, &open, &MAC).unwrap();
        assert_eq!(conn, 7);
        assert_eq!(&b[..4], &[0x00, 0x1c, 0x4d, 0x11]);
        assert_eq!(&b[4..6], &30u16.to_be_bytes());
        assert_eq!(&b[8..12], &5u32.to_be_bytes());
        assert_eq!(&b[0x10..0x16], &[0x02, 0, 0, 0, 0, 1]);
        assert_eq!((b[0x16], &b[0x1a..0x1c]), (0, &30u16.to_be_bytes()[..]));
        assert_eq!(&d[..2], &[0x08, 0x06]);
        // broadcast is taken; another station's unicast is not
        f[..6].copy_from_slice(&[0xff; 6]);
        assert!(received(&f, &open, &MAC).is_ok());
        f[..6].copy_from_slice(&[0x02, 9, 9, 9, 9, 9]);
        assert!(received(&f, &open, &MAC).is_err());
        // 802.3 UI to C8, which owns its unit data from its open: up on its opener, 5; to AA,
        // which nothing registered, dropped
        let llc = |dsap: u8| [&MAC[..], &[0x02, 0, 0, 0, 0, 1][..], &[0x00, 0x07, dsap, 0x04, 0x03, 1, 2, 3, 4][..]].concat();
        let (b, d, conn) = received(&llc(0xc8), &open, &MAC).unwrap();
        assert_eq!((conn, b[0x16], d), (5, 0x04, vec![1, 2, 3, 4]));
        assert!(received(&llc(0xaa), &open, &MAC).is_err());
        // ENDTCP's deregistration: 00's frames go up no more
        open[0].registered = 0;
        f[..6].copy_from_slice(&MAC);
        assert!(received(&f, &open, &MAC).is_err());
        // the port queues it up by the IOP's connection id
        let mut p = AcmePort::new(MAC, 0);
        p.saps = vec![AcmeSap { registered: 0x20, ..open[0] }];
        p.receive(&f, 9);
        assert_eq!((p.up[0].on, p.up[0].kind, p.up[0].data.len()), (UpOn::Conn(7), UpKind::UnitData, 30));
    }

    #[test]
    fn a_configured_line_address_is_the_station_address() {
        let mut p = AcmePort::new(MAC, 0);
        let mut d = vec![0u8; 0x76];
        d[..6].copy_from_slice(&[0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee]);
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, d), 1);
        assert_eq!(p.link.mac, [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee]);
    }

    #[test]
    fn an_open_to_an_activation_the_port_did_not_give_is_refused() {
        let mut p = AcmePort::new(MAC, 0);
        assert!(p.connection_opened(3, 0x109, 0x0001_0001, 1, 1, 0).is_err());
    }

    // 14 (upper) -- a command on the LLC connection is not handed to any other decoder: it halts
    // with its bytes and the link's state.
    #[test]
    fn an_undecoded_command_on_the_llc_connection_halts_with_its_record() {
        let p = AcmePort::new(MAC, 0);
        let b = [0x00, 0x0c, 0x0d, 0x11, 0, 0, 0, 0, 0, 0, 0, 1];
        let Outcome::Halt(why) = p.undecoded(&cmd(&b, &[])) else { panic!() };
        assert!(why.contains("0x0d11 is not decoded") && why.contains("link Detached") && why.contains("000c0d11"), "{why}");
    }

    #[test]
    fn deactivation_is_idempotent() {
        let mut p = AcmePort::new(MAC, 0);
        let b = activate_block();
        p.activate(&cmd(&b, &NAME));
        p.connection_opened(3, 0x109, ACTIVATION_ID.value(), 1, 1, 0).unwrap();
        p.deactivate(2);
        p.deactivate(3);
        assert_eq!(p.link.state, super::super::LinkState::Detached);
        assert_eq!(p.llc_conn, None);
    }

    /// The port with the IP SAPs open and registered on connection 5, and STRTCP's IP assist
    /// on for 10.99.3.2/24 with every checksum filled in.
    fn ip_port() -> AcmePort {
        let mut p = AcmePort::new(MAC, 0);
        p.saps = [(0xaa, 3), (0x00, 5)].iter().map(|&(sap, c)| AcmeSap { sap, kind: 1, flags: 0, correlator: c, conn: 5, registered: 0x20, reg_conn: 5 }).collect();
        let t = |t: u16, v: &[u8]| [&(v.len() as u16).to_be_bytes()[..], &t.to_be_bytes()[..], v].concat();
        let d = [t(0x00ff, &[0, 0]), t(0x0301, &[0, 1]), t(0x0302, &[0, 1]), t(0x0304, &[0, 1]), t(0x0501, &[0, 1]), t(0x0601, &[0, 1]), t(0x0309, &[10, 99, 3, 2, 255, 255, 255, 0])].concat();
        let b = [0x00, 0x08, 0x07, 0x00, 0x00, d.len() as u8, 0x00, 0x07];
        let o = p.ip_command(&Command { conn: 5, ..cmd(&b, &d) }).unwrap();
        let Outcome::CompleteWith { status: 0, reply: Reply::Blob(blob) } = o else { panic!("{o:?}") };
        assert_eq!(blob, [0, 0, 0, 0, 0, 0, 0xc7, 0x00, 0, 0, 0, 0, 0, 0, 0, 0]);
        p
    }

    /// A line restarted after the adapter failed keeps the IP assist's parameters through the
    /// SAPs' and the connection's close; a deactivation, or a close with no failure, ends them.
    #[test]
    fn the_ip_assist_outlives_the_restart_after_a_failure_only() {
        let mut p = ip_port();
        p.llc_conn = Some((5, 0x10b));
        p.activation = Some((ACTIVATION_ID.value(), Vec::new()));
        p.ip.arp.insert([10, 99, 3, 1], crate::lan::ArpEntry::new([2, 0, 0, 0, 0, 1], crate::lan::IpFraming::EthernetII, 0));
        p.link_changed(true, 10);
        assert!(p.restarting);
        p.llc_closed(20);
        assert!(p.ip.running(), "kept for the restart");
        assert!(p.ip.arp.is_empty() && p.ip.conn.is_none(), "what the dead link made stale is forgotten");
        // a retry while the link is down: failed, and the restart goes on
        p.connection_opened(7, 0x10d, ACTIVATION_ID.value(), 0x80, 30, 100).unwrap();
        p.llc_closed(40);
        assert!(p.ip.running());
        // the link back: the open ends the restart, the parameters still set
        p.link_changed(false, 50);
        p.connection_opened(8, 0x10e, ACTIVATION_ID.value(), 0x80, 60, 100).unwrap();
        assert!(!p.restarting && p.ip.running());
        // a close with no failure ends the IP assist, as does a deactivation
        p.llc_closed(70);
        assert!(!p.ip.running());
        let mut q = ip_port();
        q.llc_conn = Some((5, 0x10b));
        q.link_changed(true, 10);
        q.deactivate(20);
        assert!(!q.ip.running() && !q.restarting);
    }

    #[test]
    fn the_ip_assists_commands_are_taken_by_the_port() {
        let mut p = ip_port();
        assert!(p.ip.running() && p.ip.fills(0x0302));
        // 0x0710 op 0 for its own address: completed 0 with C710 and the address, a gratuitous
        // ARP in each framing out
        let b = [0x00, 0x10, 0x07, 0x10, 0x01, 0x00, 0x00, 0x00, 10, 99, 3, 2, 10, 99, 3, 2];
        let Some(Outcome::CompleteWith { status: 0, reply: Reply::Blob(blob) }) = p.ip_command(&cmd(&b, &[])) else { panic!() };
        assert_eq!(&blob[6..12], &[0xc7, 0x10, 10, 99, 3, 2]);
        assert_eq!(std::mem::take(&mut p.tx).len(), 2);
        // 0x0720 to 10.99.3.1: completed 0, an ARP who-has goes first
        let mut d = vec![0x45, 0, 0, 28, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 3, 2, 10, 99, 3, 1];
        d.extend_from_slice(&[8, 0, 0, 0, 0, 1, 0, 1]);
        let mut e = vec![0u8; 0x14];
        e[0..4].copy_from_slice(&[0x00, 0x14, 0x07, 0x20]);
        e[6..10].copy_from_slice(&[0, 20, 0, 8]);
        e[0x0c..0x10].copy_from_slice(&[10, 99, 3, 1]);
        e[0x10..0x14].copy_from_slice(&[10, 99, 3, 2]);
        assert_eq!(p.ip_command(&cmd(&e, &d)), Some(Outcome::Complete { status: 0 }));
        let tx = std::mem::take(&mut p.tx);
        assert!(tx.iter().all(|f| f[..6] == [0xff; 6]) && tx[0][12..14] == [0x08, 0x06]);
        // the host answers: the echo request goes to its MAC, both checksums filled in
        let host = [0x76, 0x1f, 0xce, 0x13, 0x35, 0x89];
        let reply = ip::arp_frame(crate::lan::IpFraming::EthernetII, 2, host, [10, 99, 3, 1], MAC, [10, 99, 3, 2], MAC);
        p.receive(&reply, 50);
        let tx = std::mem::take(&mut p.tx);
        assert_eq!(tx.len(), 1);
        assert_eq!(&tx[0][..6], &host);
        assert_eq!(ip::checksum(&tx[0][14..34], 0), 0);
        assert_eq!(ip::checksum(&tx[0][34..], 0), 0);
        assert!(p.up.is_empty(), "ARP is the IP assist's, not unit data");
        // its echo reply goes up as 0x4720 on connection 5
        let mut r = vec![0u8; 14];
        r[..6].copy_from_slice(&MAC);
        r[6..12].copy_from_slice(&host);
        r[12..14].copy_from_slice(&[0x08, 0x00]);
        r.extend_from_slice(&[0x45, 0, 0, 28, 0, 2, 0, 0, 64, 1, 0, 0, 10, 99, 3, 1, 10, 99, 3, 2, 0, 0, 0, 0, 0, 1, 0, 1]);
        r.extend_from_slice(&[0; 18]);
        p.receive(&r, 60);
        let up = std::mem::take(&mut p.up);
        assert_eq!((up.len(), up[0].on, up[0].kind, up[0].data.len()), (1, UpOn::Conn(5), UpKind::Datagram, 28));
        assert_eq!(&up[0].block[..4], &[0x00, 0x12, 0x47, 0x20]);
        // anything else on the wire is still unit data: an IPv6 frame up as 0x4d11
        r[12..14].copy_from_slice(&[0x86, 0xdd]);
        p.receive(&r, 70);
        assert_eq!(std::mem::take(&mut p.up)[0].kind, UpKind::UnitData);
        // the vary-off forgets it
        p.deactivate(80);
        assert!(!p.ip.running() && p.ip.arp.is_empty());
    }

    #[test]
    fn an_ip_send_while_the_assist_is_off_is_refused_and_an_unknown_op_halts() {
        let mut p = AcmePort::new(MAC, 0);
        let e = [0x00, 0x14, 0x07, 0x20, 0, 0, 0, 20, 0, 0, 0, 0, 10, 99, 3, 1, 10, 99, 3, 2];
        let Some(Outcome::CompleteWith { status, .. }) = p.ip_command(&cmd(&e, &[0; 20])) else { panic!() };
        assert_eq!(status, crate::lan::IP_ASSIST_OFF.value());
        assert!(p.tx.is_empty());
        let mut p = ip_port();
        assert!(matches!(p.ip_command(&cmd(&arp_block(3, [10, 99, 3, 7]), &[])), Some(Outcome::Halt(_))));
        // a command that is not the IP assist's is left to the rest of the port
        assert_eq!(p.ip_command(&cmd(&[0x00, 0x08, 0x0c, 0x31, 0, 0, 0, 0], &[])), None);
    }

    /// A `0x0710` op `op` for `ip` from the system's 10.99.3.2.
    fn arp_block(op: u8, ip: [u8; 4]) -> Vec<u8> {
        [&[0x00, 0x10, 0x07, 0x10, 0x01, 0x00, 0x00, op][..], &ip[..], &[10, 99, 3, 2][..]].concat()
    }

    const GW: [u8; 4] = [10, 99, 3, 1];
    const GW_MAC: [u8; 6] = [0x76, 0x1f, 0xce, 0x13, 0x35, 0x89];

    /// The port's `0x0710` on connection 5 at `step`: the ticket it is held under, or `None`
    /// with the outcome it ended with at once.
    fn arp_command(p: &mut AcmePort, op: u8, ip: [u8; 4], step: u64) -> Result<u64, Outcome> {
        match p.ip_command(&Command { conn: 5, step, ..cmd(&arp_block(op, ip), &[]) }).unwrap() {
            Outcome::Pending { ticket } => Ok(ticket),
            o => Err(o),
        }
    }

    /// The gateway's answer to the system's who-has.
    fn gw_answers(p: &mut AcmePort, mac: [u8; 6], step: u64) {
        p.receive(&ip::arp_frame(crate::lan::IpFraming::EthernetII, 2, mac, GW, MAC, [10, 99, 3, 2], MAC), step);
    }

    /// The port's timer run past every request's interval from `start` (the timers' defaults:
    /// the port on the bench is not given STRTCP's).
    fn arp_timer_out(p: &mut AcmePort, start: u64) {
        let interval = ip::ARP_INTERVAL_DEFAULT as u64 * ip::ARP_TICK_STEPS.value();
        for k in 1..=ip::ARP_RETRIES_DEFAULT as u64 + 1 {
            p.tick(start + k * interval);
        }
    }

    /// A resolve of an address not in the cache is held: who-has out, its op-end when the
    /// address answers -- 0 and the blob -- or, unanswered, unresolved after the last request.
    #[test]
    fn an_arp_cache_resolve_not_held_waits_on_the_wires_answer() {
        let mut p = ip_port();
        let ticket = arp_command(&mut p, 0, GW, 10).expect("held");
        let tx = std::mem::take(&mut p.tx);
        assert_eq!(tx.len(), 2, "who-has, Ethernet II and SNAP");
        assert!(tx.iter().all(|f| f[..6] == [0xff; 6]));
        assert!(p.completions().is_empty(), "no op-end yet");
        gw_answers(&mut p, GW_MAC, 20);
        let c = p.completions();
        assert_eq!((c.len(), c[0].ticket, c[0].status), (1, ticket, 0));
        assert_eq!(c[0].reply, Some(Reply::Blob(ip::arp_cache_blob(GW))));
        assert_eq!(p.ip.arp.get(&GW).map(|e| e.mac), Some(GW_MAC));
        // unanswered: asked as parameters 0x0104/0x0105 say, then completed unresolved
        let mut p = ip_port();
        let ticket = arp_command(&mut p, 0, [10, 99, 3, 7], 0).expect("held");
        p.tx.clear();
        arp_timer_out(&mut p, 0);
        assert_eq!(p.tx.len(), 2 * ip::ARP_RETRIES_DEFAULT as usize, "the retries, each way");
        let c = p.completions();
        assert_eq!((c.len(), c[0].ticket, c[0].status), (1, ticket, crate::lan::ARP_CACHE_UNRESOLVED.value()));
        assert!(p.drain().iter().any(|l| l.starts_with("ACME| !") && l.contains("no answer to 7 requests")));
    }

    /// The system's re-verify of its gateway: asked though held, the entry in use meanwhile; the
    /// answer reloads it and completes the command 0, no answer deletes it and completes it
    /// unresolved.  Refused as a resolve is.
    #[test]
    fn an_arp_cache_re_verify_asks_a_held_gateway_again() {
        let mut p = ip_port();
        p.ip.arp.insert(GW, crate::lan::ArpEntry::new(GW_MAC, crate::lan::IpFraming::EthernetII, 0));
        let ticket = arp_command(&mut p, 1, GW, 10).expect("held, though the entry is");
        assert_eq!(std::mem::take(&mut p.tx).len(), 2);
        assert!(p.ip.arp.contains_key(&GW), "kept in use meanwhile");
        // a request from the gateway for another station does not reload the entry
        p.receive(&ip::arp_frame(crate::lan::IpFraming::EthernetII, 1, GW_MAC, GW, [0; 6], [10, 99, 3, 50], [0xff; 6]), 15);
        assert!(p.completions().is_empty());
        let moved = [0x02, 0, 0, 0, 0, 0x42];
        gw_answers(&mut p, moved, 20);
        let c = p.completions();
        assert_eq!((c.len(), c[0].ticket, c[0].status), (1, ticket, 0));
        assert_eq!(p.ip.arp.get(&GW).map(|e| e.mac), Some(moved), "reloaded");
        // unanswered: the entry goes
        let ticket = arp_command(&mut p, 1, GW, 100).expect("held");
        arp_timer_out(&mut p, 100);
        let c = p.completions();
        assert_eq!((c.len(), c[0].ticket, c[0].status), (1, ticket, crate::lan::ARP_CACHE_UNRESOLVED.value()));
        assert!(!p.ip.arp.contains_key(&GW));
        // refused: sent from an address not the system's, or with the IP assist off
        let b = [&[0x00, 0x10, 0x07, 0x10, 0x01, 0x00, 0x00, 0x01][..], &GW[..], &[10, 1, 1, 1][..]].concat();
        let Some(Outcome::CompleteWith { status, .. }) = p.ip_command(&cmd(&b, &[])) else { panic!() };
        assert_eq!(status, crate::lan::ARP_CACHE_NOT_OURS.value());
        let mut off = AcmePort::new(MAC, 0);
        let Err(Outcome::CompleteWith { status, .. }) = arp_command(&mut off, 1, GW, 0) else { panic!() };
        assert_eq!(status, crate::lan::ARP_CACHE_ASSIST_OFF.value());
        assert!(p.ip.asked.is_empty() && off.ip.asked.is_empty() && off.tx.is_empty());
    }

    /// Held `0x0710`s end with the IP assist: the last SAP closed completes them unresolved;
    /// the LLC connection closed, the bus drops them, so the port gives them up as it ends.
    #[test]
    fn held_arp_cache_commands_end_with_the_ip_assist() {
        let mut p = ip_port();
        let ticket = arp_command(&mut p, 0, GW, 0).unwrap();
        let close = [0x00, 0x08, 0x0c, 0x0e, 0x00, 0x08, 0x00, 0x02];
        let d = [0xe2, 0xc1, 0xd7, 0xaa, 0xe2, 0xc1, 0xd7, 0x00];
        let mut mem = solstice_bus::mem::FlatMemory::new();
        let mut di = solstice_bus::cisc::CiscRequest::data_in_over(&[(0x1000, 0x100)], &mut mem);
        let o = p.command(&cmd(&close, &d), &mut di);
        assert!(matches!(o, Outcome::CompleteWith { status: 0, .. }), "{o:?}");
        assert!(!p.ip.running());
        let c = p.completions();
        assert_eq!((c.len(), c[0].ticket, c[0].status), (1, ticket, crate::lan::ARP_CACHE_UNRESOLVED.value()));
        let mut p = ip_port();
        arp_command(&mut p, 1, GW, 0).unwrap();
        p.llc_closed(10);
        assert!(p.ip.asked.is_empty());
    }

    /// A held `0x0710` is the port's state: a port restored from one completes it as the saved
    /// one would.
    #[test]
    fn a_held_arp_cache_command_round_trips_through_the_ports_state() {
        use solstice_formats::state::{Reader, Writer};
        let mut p = ip_port();
        p.ip.arp.insert(GW, crate::lan::ArpEntry::new(GW_MAC, crate::lan::IpFraming::EthernetII, 0));
        let ticket = arp_command(&mut p, 1, GW, 10).unwrap();
        let mut w = Writer::new();
        w.put(&p);
        let bytes = w.into_bytes();
        let mut r = Reader::new(&bytes, "the 2617's port");
        let mut back: AcmePort = r.get().unwrap();
        r.finish().unwrap();
        assert_eq!((&back.ip.asked, back.ip.tickets), (&p.ip.asked, p.ip.tickets));
        gw_answers(&mut back, GW_MAC, 20);
        let c = back.completions();
        assert_eq!((c.len(), c[0].ticket, c[0].status), (1, ticket, 0));
        // and the next one held goes under a ticket of its own
        assert_ne!(arp_command(&mut back, 0, [10, 99, 3, 7], 30).unwrap(), ticket);
    }

    /// What the port loses, drops, discards or refuses, and what it does not learn, it says with
    /// the failure mark; nothing that went as it should carries it.
    #[test]
    fn every_line_that_says_something_was_lost_dropped_or_refused_carries_the_failure_mark() {
        let mut p = ip_port();
        p.activation = Some((ACTIVATION_ID.value(), Vec::new()));
        let host = [0x02, 0, 0, 0, 0, 1];
        let eth = |dst: [u8; 6], tl: u16, body: &[u8]| [&dst[..], &host[..], &tl.to_be_bytes()[..], body].concat();
        // from the wire: a runt, a frame too long, a datagram that does not hold together, one
        // for another host, a frame for this station nothing takes, another station's
        p.receive(&[0xff; 10], 1);
        p.receive(&vec![0x11; MAX_FRAME + 1], 2);
        p.receive(&eth(MAC, 0x0800, &[0x40, 0, 0, 4]), 3);
        p.receive(&eth(MAC, 0x0800, &[0x45, 0, 0, 20, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 3, 1, 10, 99, 3, 9]), 4);
        p.receive(&eth(MAC, 7, &[0x42, 0x04, 0x03, 1, 2, 3, 4]), 5);
        p.receive(&eth([0x02, 9, 9, 9, 9, 9], 0x86dd, &[0x60; 46]), 6);
        // a full cache: the next station is not learned
        for i in 0..crate::lan::ARP_CACHE_MAX.value() as u32 {
            p.ip.arp.insert([10, 98, (i >> 8) as u8, i as u8], crate::lan::ArpEntry::new([2, 0, 0, 0, (i >> 8) as u8, i as u8], crate::lan::IpFraming::EthernetII, 0));
        }
        p.receive(&ip::arp_frame(crate::lan::IpFraming::EthernetII, 1, host, [10, 99, 3, 1], [0; 6], [10, 99, 3, 2], [0xff; 6]), 7);
        // a parameter refused, an ARP cache op refused
        let d = [0x00, 0x02, 0x7f, 0x7f, 0, 0];
        p.ip_command(&Command { conn: 5, ..cmd(&[0x00, 0x08, 0x07, 0x00, 0x00, 0x06, 0x00, 0x01], &d) });
        p.ip_command(&cmd(&[0x00, 0x10, 0x07, 0x10, 0x01, 0x00, 0x00, 0x00, 10, 1, 1, 1, 10, 1, 1, 1], &[]));
        // an unanswered next hop given up
        p.ip.arp.clear();
        let mut e = vec![0u8; 0x14];
        e[0..4].copy_from_slice(&[0x00, 0x14, 0x07, 0x20]);
        e[6..10].copy_from_slice(&[0, 20, 0, 0]);
        e[0x0c..0x10].copy_from_slice(&[10, 99, 3, 7]);
        e[0x10..0x14].copy_from_slice(&[10, 99, 3, 2]);
        let dgram = [0x45, 0, 0, 20, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 3, 2, 10, 99, 3, 7];
        p.ip_command(&cmd(&e, &dgram));
        for k in 1..=8 {
            p.tick(k * 20 * ip::ARP_TICK_STEPS.value());
        }
        // the port going down with a trace running
        let start = crate::testing::block_of("00180101001800000000000000000300102c010005ea0000");
        let mut notes = solstice_bus::ioa::Notes::default();
        p.trace.start(&Command { conn: 7, ..cmd(&start, &[0; 24]) }, &mut notes);
        p.llc_closed(1 << 40);
        let lines = p.drain();
        let says = |l: &str| ["lost", "dropped", "discarded", "refused", "not learned", "ended"].iter().any(|w| l.contains(w));
        for l in lines.iter().filter(|l| l.starts_with("ACME|") && says(l)) {
            assert!(l.starts_with("ACME| !"), "not marked: {l}");
        }
        let failed: Vec<&String> = lines.iter().filter(|l| l.starts_with("ACME| !")).collect();
        for what in [
            "no whole Ethernet header",
            "longer than the adapter takes",
            "no IPv4 header: dropped",
            "not the system's: dropped",
            "not learned",
            "refused",
            "did not answer",
            "the trace running on it ended",
        ] {
            assert!(failed.iter().any(|l| l.contains(what)), "{what} is not marked: {failed:#?}");
        }
        // a frame no SAP takes, and another station's, are counted, and no fault
        assert!(lines.iter().any(|l| l.contains("not taken: no open SAP takes it") && !l.starts_with("ACME| !")));
        assert!(lines.iter().any(|l| l.contains("ignored: not for this adapter") && !l.starts_with("ACME| !")));
        assert_eq!((p.counts.frames_discarded, p.counts.frames_ignored), (3, 1), "the frame no SAP took, and the two datagrams the IP assist dropped");
    }

    /// An 802.3 SNAP frame for the adapter carrying an ICMP datagram 10.99.3.1 -> .2.
    fn snap_ip_frame(to: [u8; 6]) -> Vec<u8> {
        let mut ip = vec![0x45, 0, 0, 84, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 3, 1, 10, 99, 3, 2];
        ip.resize(84, 0x08);
        crate::lan::IpFraming::Snap.frame(to, [2, 0, 0x0a, 0x63, 3, 1], 0x0800, &ip)
    }

    /// The IP assist's framings are its SAPs': a SNAP datagram goes up as 0x4720 under SAP AA
    /// while the assist runs, and as unit data on AA while it is off; Ethernet II IPv4 is not
    /// the assist's while SAP 00 is closed.
    #[test]
    fn the_ip_assist_takes_ip_in_the_framings_of_its_open_saps_only() {
        let mut p = ip_port();
        p.receive(&snap_ip_frame(MAC), 1);
        let up = std::mem::take(&mut p.up);
        assert_eq!((up.len(), up[0].kind, up[0].data.len()), (1, UpKind::Datagram, 84));
        assert_eq!(&up[0].block[2..4], &[0x47, 0x20]);
        // the assist off: SNAP IP on AA is AA's unit data
        let mut q = AcmePort::new(MAC, 0);
        q.saps = ip_port().saps;
        q.receive(&snap_ip_frame(MAC), 2);
        let up = std::mem::take(&mut q.up);
        assert_eq!((up.len(), up[0].kind), (1, UpKind::UnitData));
        assert_eq!(&up[0].block[2..4], &[0x4d, 0x11]);
        // SAP 00 closed: Ethernet II IPv4 is not the assist's (nor, with no SAP for it, anyone's)
        let mut r = ip_port();
        r.saps.retain(|s| s.sap != 0x00);
        let mut f = vec![0u8; 14];
        f[..6].copy_from_slice(&MAC);
        f[6..12].copy_from_slice(&[2, 0, 0x0a, 0x63, 3, 1]);
        f[12..14].copy_from_slice(&[0x08, 0x00]);
        f.extend_from_slice(&snap_ip_frame(MAC)[22..]);
        r.receive(&f, 3);
        assert!(r.up.is_empty());
        assert_eq!(r.counts.frames_discarded, 1);
    }

    /// A line's own address configured: the station sends from it and takes frames for it, not
    /// for the adapter's burned-in address (another station's then); the interface counts in
    /// only what it took.  The next activation's configuration names the address again.
    #[test]
    fn the_configured_address_is_the_one_the_station_sends_from_and_takes_frames_for() {
        let line = [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
        let mut p = ip_port();
        let mut d = vec![0u8; 0x76];
        d[..6].copy_from_slice(&line);
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, d), 1);
        let to = |m: [u8; 6]| [&m[..], &[2, 0, 0, 0, 0, 1][..], &[0x86, 0xdd][..], &[0x60; 46][..]].concat();
        p.receive(&to(MAC), 2);
        assert!(p.up.is_empty());
        assert_eq!((p.counts.frames_ignored, p.mib.interface.in_ucast), (1, 0), "the burned-in address is another station's now");
        p.receive(&to(line), 3);
        assert_eq!((p.up.len(), p.mib.interface.in_ucast), (1, 1));
        // a broadcast ARP request for the system is answered from the line's address
        p.receive(&ip::arp_frame(crate::lan::IpFraming::EthernetII, 1, [2, 0, 0, 0, 0, 1], [10, 99, 3, 1], [0; 6], [10, 99, 3, 2], [0xff; 6]), 4);
        let tx = std::mem::take(&mut p.tx);
        assert_eq!((&tx[0][6..12], &tx[0][22..28]), (&line[..], &line[..]));
        // a vary-off and a vary-on whose configuration names no address: the adapter's own
        p.deactivate(5);
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, vec![0u8; 0x76]), 6);
        assert_eq!(p.link.mac, MAC);
    }

    const GROUP: [u8; 6] = [0x03, 0, 0, 0, 0, 0x01];

    /// A MAC configuration as V3R2 answers it (0x76 bytes): `address`, `+0x06..+0x08`
    /// `01 01 01`, `groups` counted at `+0x09` from `+0x0a`.
    fn mac_config(address: [u8; 6], groups: &[[u8; 6]]) -> Vec<u8> {
        let mut d = vec![0u8; 0x76];
        d[..6].copy_from_slice(&address);
        d[6..9].copy_from_slice(&[1, 1, 1]);
        d[MAC_GROUP_COUNT_AT] = groups.len() as u8;
        for (i, g) in groups.iter().enumerate() {
            d[MAC_GROUPS_AT + 6 * i..MAC_GROUPS_AT + 6 * i + 6].copy_from_slice(g);
        }
        d
    }

    /// V3R2's MAC configurations for `GRPADR(030000000001 09002B000004)`, `GRPADR(09002B000004)`
    /// and `GRPADR(*NONE)`, as a live vary-on answered the MAC's GetConfig (their first 0x16
    /// bytes; the rest zero up to `+0x56`).
    #[test]
    fn v3r2s_group_addresses_are_read_from_the_mac_configuration() {
        let two = hex_bytes("0000000000000101010203000000000109002b000004");
        let one = hex_bytes("0000000000000101010109002b000004");
        let none = hex_bytes("000000000000010101000000000000000000");
        let decnet = [0x09, 0x00, 0x2b, 0x00, 0x00, 0x04];
        for (bytes, groups) in [(two, vec![GROUP, decnet]), (one, vec![decnet]), (none, vec![])] {
            let mut d = vec![0u8; 0x76];
            d[..bytes.len()].copy_from_slice(&bytes);
            assert_eq!(d, mac_config([0; 6], &groups));
            let mut p = AcmePort::new(MAC, 0);
            p.config_answered(UpKind::LowerConfig, &done(0x02, 0, d), 1);
            assert_eq!((p.groups(), p.link.mac), (groups.clone(), MAC));
            assert!(p.notes.iter().any(|n| n.contains(&format!("groups [{}]", groups.iter().map(mac_text).collect::<Vec<_>>().join(" ")))), "{:?}", p.notes);
        }
    }

    fn hex_bytes(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn a_group_or_all_ones_address_is_not_taken_as_the_station_address() {
        // In the configuration's (the wire's) bit order a group address has bit 0x01 of its
        // first byte set -- the bit the group list is checked by; bit 0x80 is refused too.  An
        // individual address with neither is the station's.
        for bad in [[0xff; 6], [0x03, 0, 0, 0, 0, 1], [0x01, 0, 0x5e, 0, 0, 1], [0x82, 1, 2, 3, 4, 5]] {
            let mut p = AcmePort::new(MAC, 0);
            p.config_answered(UpKind::LowerConfig, &done(0x02, 0, mac_config(bad, &[])), 1);
            assert_eq!(p.link.mac, MAC, "{bad:02x?}: the adapter's own kept");
            assert!(p.notes.iter().any(|n| n.contains("ACME| ! ") && n.contains("not taken")), "{bad:02x?}: {:?}", p.notes);
            assert!(!p.for_adapter(&bad) || bad == [0xff; 6]);
        }
        for good in [[0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee], [0x06, 0, 0, 0, 0, 1], [0x7e, 1, 2, 3, 4, 5]] {
            let mut p = AcmePort::new(MAC, 0);
            p.config_answered(UpKind::LowerConfig, &done(0x02, 0, mac_config(good, &[])), 1);
            assert_eq!(p.link.mac, good);
        }
        // the group the line names, and the station's address, are matched in the order the
        // frames carry them
        let line = [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
        let mut p = AcmePort::new(MAC, 0);
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, mac_config(line, &[GROUP])), 1);
        assert!(p.for_adapter(&GROUP) && p.for_adapter(&line));
        assert!(!p.for_adapter(&[0xc0, 0, 0, 0, 0, 0]), "the same group in the other bit order");
    }

    #[test]
    fn a_group_list_entry_that_is_no_group_is_not_joined_and_more_than_twelve_are_not_read() {
        let mut p = AcmePort::new(MAC, 0);
        let individual = [0x02, 0, 0, 0, 0, 1];
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, mac_config([0; 6], &[individual, [0xff; 6], GROUP])), 1);
        assert_eq!(p.groups(), vec![GROUP]);
        assert!(p.notes.iter().any(|n| n.contains("ACME| ! ") && n.contains("02:00:00:00:00:01 ff:ff:ff:ff:ff:ff") && n.contains("not joined")), "{:?}", p.notes);
        let many: Vec<[u8; 6]> = (1..=13).map(|i| [0x03, 0, 0, 0, 0, i]).collect();
        let mut p = AcmePort::new(MAC, 0);
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, mac_config([0; 6], &many)), 1);
        assert_eq!(p.groups(), many[..12].to_vec(), "at most 12");
    }

    #[test]
    fn frames_to_the_lines_group_addresses_are_taken_and_other_groups_are_not() {
        let mut p = ip_port();
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, mac_config([0; 6], &[GROUP])), 1);
        let to = |m: [u8; 6], tl: [u8; 2]| [&m[..], &[2, 0, 0, 0, 0, 1][..], &tl[..], &[0x60; 46][..]].concat();
        // unit data on SAP 00 to the line's group, and to another
        p.receive(&to(GROUP, [0x80, 0xd5]), 2);
        assert_eq!((p.up.len(), p.counts.frames_ignored), (1, 0));
        p.receive(&to([0x03, 0, 0, 0, 0, 2], [0x80, 0xd5]), 3);
        assert_eq!((p.up.len(), p.counts.frames_ignored), (1, 1));
        assert!(p.notes.iter().any(|n| n.contains("ignored: a group address the line has not joined")), "{:?}", p.notes);
        // an ARP to a group not joined is not the IP assist's either; the broadcast is
        let arp = |dst: [u8; 6]| ip::arp_frame(crate::lan::IpFraming::EthernetII, 1, [2, 0, 0, 0, 0, 1], [10, 99, 3, 1], [0; 6], [10, 99, 3, 2], dst);
        p.receive(&arp([0x03, 0, 0, 0, 0, 2]), 4);
        assert!(p.tx.is_empty());
        p.receive(&arp([0xff; 6]), 5);
        assert_eq!(p.tx.len(), 1, "answered");
        // a datagram to an IP multicast group the IP assist looks at, whether or not the line
        // joined its MAC group (the RISC port's IP assist does the same)
        let mut d = vec![0x45, 0, 0, 28, 0, 0, 0, 0, 1, 17, 0, 0, 10, 99, 3, 1, 224, 0, 0, 1];
        d.extend_from_slice(&[0, 1, 0, 2, 0, 8, 0, 0]);
        let m = [&[0x01, 0x00, 0x5e, 0, 0, 1][..], &[2, 0, 0, 0, 0, 1][..], &[0x08, 0x00][..], &d[..], &[0; 18][..]].concat();
        p.up.clear();
        p.receive(&m, 6);
        assert_eq!(p.up.len(), 1, "{:?}", p.notes);
        // no MAC configuration, no group: the station's own and the broadcast address alone
        let p = AcmePort::new(MAC, 0);
        assert!(!p.for_adapter(&GROUP));
        assert!(p.for_adapter(&[0xff; 6]) && p.for_adapter(&MAC));
    }

    #[test]
    fn a_vary_on_whose_configuration_names_no_address_or_group_leaves_them() {
        let line = [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
        let mut p = ip_port();
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, mac_config(line, &[GROUP])), 1);
        assert!(p.for_adapter(&GROUP) && p.link.mac == line);
        p.deactivate(2);
        p.config_answered(UpKind::LowerConfig, &done(0x02, 0, mac_config([0; 6], &[])), 3);
        assert!(!p.for_adapter(&GROUP) && p.groups().is_empty());
        assert_eq!(p.link.mac, MAC);
    }

    /// Vary off and on three times, as the system does: each Activate answered with its id,
    /// each configuration asked again, each connection's status said again.
    #[test]
    fn vary_off_and_on_three_times_answers_every_activate_and_says_the_port_is_up_each_time() {
        let mut p = AcmePort::new(MAC, 0);
        let mut mb = activate_block();
        mb[0x18..0x1c].copy_from_slice(&super::super::ETHERNET_MAC_PROGRAM.to_be_bytes());
        for round in 0..3u64 {
            let at = round * 1000;
            let Outcome::CompleteWith { reply: Reply::Blob(blob), .. } = p.activate(&cmd(&activate_block(), &NAME)) else { panic!() };
            assert_eq!(&blob[..4], &ACTIVATION_ID.value().to_be_bytes());
            p.config_answered(UpKind::LlcConfig, &done(0x02, 0, llc_config()), at + 1);
            let Outcome::CompleteWith { reply: Reply::Blob(blob), .. } = p.activate(&cmd(&mb, &llc_config()[0x20..0x34])) else { panic!() };
            assert_eq!(&blob[..4], &MAC_ACTIVATION_ID.value().to_be_bytes());
            p.config_answered(UpKind::LowerConfig, &done(0x02, 0, vec![0u8; 0x76]), at + 2);
            p.connection_opened(5, 0x10b, ACTIVATION_ID.value(), 0x80, at + 3, 100).unwrap();
            p.connection_opened(6, 0x10c, MAC_ACTIVATION_ID.value(), MAC_DATA_PAIR.value(), at + 4, 100).unwrap();
            let up = std::mem::take(&mut p.up);
            let kinds: Vec<UpKind> = up.iter().map(|u| u.kind).collect();
            assert_eq!(kinds, [UpKind::LlcConfig, UpKind::ActivateLower, UpKind::LowerConfig, UpKind::PortStatus, UpKind::MacStatus], "round {round}");
            assert_eq!(p.link.state, super::super::LinkState::Ready);
            p.deactivate(at + 5);
            assert!(p.llc_conn.is_none() && p.saps.is_empty());
        }
        assert!(p.failed.is_empty());
    }
}
