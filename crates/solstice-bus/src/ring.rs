//! The SPD interrupt stack: the ring the IOP posts records into, and the three
//! record forms it writes.
//!
//! An adapter reads no storage it is not handed, so the base arrives
//! through the register window (`wire::reg::STACK_BASE`), stride and size are
//! declared protocol constants, and the write cursor is the IOP's own: it
//! advances by a slot per post and wraps, and the only thing it reads is the
//! slot head, which is host storage inside the ring it was given.
//!
//! **Never an interrupt without a record**: a bare re-raise finds no record, and
//! the system ends with the interrupt stack invalid (SRC `80D34320`).

use crate::mem::{GuestMemory, Real};
use crate::wire::BusUnit;

/// `[rec+0x00]`: what a FREE slot reads as.
pub const FREE: u8 = 0xff;
/// `[rec+0x00]`: an inbound message.
pub const OPCODE_INBOUND: u8 = 0x00;
/// `[rec+0x00]`: the SUOPC flow-control completion.
pub const OPCODE_SUOPC: u8 = 0x08;
/// `[rec+0x00]`: the SSOPC, the completion of a DMA request ([`crate::wire::DmaRequest`]), either
/// direction.  The system takes opcode 0x08 as a flow-control completion, 0x0d as a DMA's, 0x00
/// as an inbound message.  The SSOPC's `+0x0c` is read as the SUOPC's: 0x03 with none of
/// 0x04..0x20 (nor 0x40/0x80) set is the clean completion.
pub const OPCODE_SSOPC: u8 = 0x0d;
/// `[rec+0x09]`: the bus-transport class.
pub const BTM_CLASS: u8 = 0xc0;
/// `[rec+0x0f]`: the message type of an op-end.
pub const BTM_TYPE_OPEND: u8 = 0x02;
/// `[rec+0x0c]`: the SUOPC status byte.
pub const OFF_FLAGS: usize = 0x0c;
/// `[rec+0x10..0x13]` = `[msgdata+4]`, the request id.
pub const OFF_ID: usize = 0x10;
/// `[rec+0x14..0x17]` -> the op-end's `+0x08`, the status.
pub const OFF_STATUS: usize = 0x14;
/// `[rec+0x0e]`: bit 7 SET *and* `(b & 3) == 1`: the reply blob is valid, and
/// the guest takes it.
pub const OFF_REPLY_GATE: usize = 0x0e;
pub const REPLY_GATE_VAL: u8 = 0x81;
/// `[rec+0x18..0x27]` -> the 16-byte blob the guest reads an open's response from.
pub const OFF_REPLY_BLOB: usize = 0x18;
/// The reply blob's length.
pub const REPLY_BLOB_LEN: usize = 16;
/// `[rec+0x1e..0x22]`: the assigned twinax station id.
pub const OFF_STNID: usize = 0x1e;
/// The message payload starts here (`msgdata+0`).
pub const OFF_MSGDATA: usize = 0x0c;

/// The declared ring geometry.  Stride and size are NOT written to any register
/// the guest programs; they are protocol constants until `reg::INIT_A`/`INIT_B`
/// are decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub stride: u64,
    pub size: u64,
}

impl Default for Geometry {
    fn default() -> Self {
        // stride 0x40, size 0x1000 (64 slots).
        Geometry { stride: 0x40, size: 0x1000 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingError {
    /// The host has not programmed `reg::STACK_BASE` yet.
    NotProgrammed,
    /// The slot the IOP would write is still occupied by a record the host has
    /// not consumed.  Not an error: re-poll.  (`[slot+0] != 0xff`.)
    SlotBusy { slot: u64, head: u8 },
    Unwritable { slot: u64 },
}

/// The interrupt stack as the ADAPTER sees it.
#[derive(Debug, Clone, Default)]
pub struct Ring {
    base: Option<u64>,
    pub geometry: Geometry,
    /// The IOP's own write cursor, in slots from `base`.
    slot: u64,
    /// What the host last told us through the cursor-update registers, for the
    /// record; the model does not depend on it.
    pub system_drained: u64,
    pub posted: u64,
}

impl Ring {
    pub fn new() -> Self {
        Ring::default()
    }

    /// `reg::STACK_BASE` was written.  This is the ONLY way a base gets in.
    pub fn program_base(&mut self, base: u64) {
        self.base = Some(base & 0x0000_ffff_ffff_ffff);
        self.slot = 0;
    }
    pub fn base(&self) -> Option<u64> {
        self.base
    }
    pub fn programmed(&self) -> bool {
        self.base.is_some()
    }
    /// The host consumed a record (`reg::CURSOR_MORE` / `CURSOR_DRAINED`).
    pub fn system_cursor_update(&mut self, drained: bool) {
        self.system_drained += 1;
        let _ = drained;
    }

    pub fn slots(&self) -> u64 {
        (self.geometry.size / self.geometry.stride).max(1)
    }

    fn slot_addr(&self) -> Option<u64> {
        self.base.map(|b| b + (self.slot % self.slots()) * self.geometry.stride)
    }

    /// Write one record into the next free slot and advance.  The caller raises
    /// the external interrupt AFTER this returns `Ok` — never before, and never
    /// without it.
    pub fn post(&mut self, mem: &mut dyn GuestMemory, rec: &[u8]) -> Result<u64, RingError> {
        let slot = self.slot_addr().ok_or(RingError::NotProgrammed)?;
        let head = mem.read_u8(Real::new(slot)).map_err(|_| RingError::Unwritable { slot })?;
        if head != FREE {
            return Err(RingError::SlotBusy { slot, head });
        }
        let mut full = vec![0u8; self.geometry.stride as usize];
        let n = rec.len().min(full.len());
        full[..n].copy_from_slice(&rec[..n]);
        mem.note("record");
        mem.write(Real::new(slot), &full).map_err(|_| RingError::Unwritable { slot })?;
        self.slot += 1;
        self.posted += 1;
        Ok(slot)
    }
}

/// What an op-end record says.  Built by the bus, never by a controller.
#[derive(Debug, Clone, Default)]
pub struct OpEnd {
    /// The unit the record names as its sender (`+0x08`).
    pub unit: BusUnit,
    pub request_id: u32,
    pub status: u32,
    /// An IPCF open's reply: the target connection id we assigned.
    pub assign_conn: Option<u32>,
    /// A twinax station-up's reply: the station id the IOP assigned.
    pub station_id: Option<u32>,
    /// A storage command's reply: the whole blob, as the controller composed it.
    pub blob: Option<[u8; REPLY_BLOB_LEN]>,
}

impl OpEnd {
    pub fn compose(&self, stride: usize) -> Vec<u8> {
        let mut r = vec![0u8; stride];
        r[0x00] = OPCODE_INBOUND;
        r[0x08] = self.unit.number();
        r[0x09] = BTM_CLASS;
        r[0x0f] = BTM_TYPE_OPEND;
        r[OFF_ID..OFF_ID + 4].copy_from_slice(&self.request_id.to_be_bytes());
        r[OFF_STATUS..OFF_STATUS + 4].copy_from_slice(&self.status.to_be_bytes());
        if let Some(id) = self.station_id {
            // The station id rides INSIDE the reply blob (rec+0x18..0x27), so
            // a station-up needs the SAME gate an open does — bit 7, which is
            // what makes the guest take the blob at all — plus bit 0, which
            // says the blob carries a station id.  Setting bit 0 alone sends an
            // id nobody takes: every 0x0c0a op-end carries 0x81 here.
            r[OFF_REPLY_GATE] = (r[OFF_REPLY_GATE] & !0x83) | REPLY_GATE_VAL;
            r[OFF_STNID..OFF_STNID + 4].copy_from_slice(&id.to_be_bytes());
        }
        if let Some(blob) = self.blob {
            // The same gate an open's reply needs: bit 7 makes the guest take
            // the blob at all.
            r[OFF_REPLY_GATE] = (r[OFF_REPLY_GATE] & !0x83) | REPLY_GATE_VAL;
            r[OFF_REPLY_BLOB..OFF_REPLY_BLOB + REPLY_BLOB_LEN].copy_from_slice(&blob);
        }
        if let Some(conn) = self.assign_conn {
            // Both halves of the gate, then the blob.  Every other blob byte
            // stays ZERO, so the id is the only information it carries.
            r[OFF_REPLY_GATE] = (r[OFF_REPLY_GATE] & !0x83) | REPLY_GATE_VAL;
            r[OFF_REPLY_BLOB..OFF_REPLY_BLOB + 4].copy_from_slice(&conn.to_be_bytes());
        }
        r
    }
}

/// The SUOPC flow-control completion: "I have taken your message."  Strict
/// FIFO — there is no correlator.
pub fn compose_suopc(stride: usize, flags: u8) -> Vec<u8> {
    let mut r = vec![0u8; stride];
    r[0x00] = OPCODE_SUOPC;
    r[OFF_FLAGS] = flags;
    r
}

/// The SSOPC: "the DMA you asked for is done."  The system takes it for the bus's one active
/// request; there is no correlator.
pub fn compose_ssopc(stride: usize, flags: u8) -> Vec<u8> {
    let mut r = vec![0u8; stride];
    r[0x00] = OPCODE_SSOPC;
    r[OFF_FLAGS] = flags;
    r
}

/// What a direct-select probe's completion says of the card it named.  Read by the
/// system's slot walk and by its service-processor IPL from the SUOPC record itself: present
/// is status `+0x0c = 0x03` (the clean value every message needs), `+0x10 = 0x81` (acknowledged:
/// the system's poll tests `+0x10 & 0x01`, and polls on while only `0x80` is set; `0x80` is kept
/// beside it), `+0x12 = 0` (not faulted), and `+0x0a` the unit number the card holds, `unit << 3`
/// (its reader shifts by 3 and masks 5 bits).  Absent is status [`REQUEST_SUPPRESSED`] and
/// nothing else: no card answered, and the bus follows the completion with a time-out
/// ([`crate::access::BusTimeout`]).  A release whose walk reads the status itself takes any
/// value but `0x03` as no card; V3R6's walk reads only bits `0x80` and `0x40`, takes a completion
/// with neither as a card that answered, and with `0x80` waits for the time-out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectSelectStatus {
    /// The card is there, holding `unit`; `loaded` is the record's `+0x11` bit `0x40`, the
    /// bit the system reads once the unit's install has loaded it (its activate step refuses
    /// an unloaded unit).
    Present { unit: BusUnit, loaded: bool },
    Absent,
}

/// The status of a direct select no card answered: the request was suppressed.
pub const REQUEST_SUPPRESSED: u8 = 0x80;

/// The completion of a direct-select: a SUOPC record carrying [`DirectSelectStatus`].
pub fn compose_direct_select(stride: usize, status: DirectSelectStatus) -> Vec<u8> {
    let mut r = vec![0u8; stride];
    r[0x00] = OPCODE_SUOPC;
    if let DirectSelectStatus::Present { unit, loaded } = status {
        r[0x0a] = unit.number() << 3;
        r[OFF_FLAGS] = 0x03;
        r[0x10] = 0x81;
        if loaded {
            r[0x11] |= 0x40;
        }
    } else {
        r[OFF_FLAGS] = REQUEST_SUPPRESSED;
    }
    r
}

/// An IOP-originated (inbound) record: the direction storage never uses and the
/// workstation controller lives on.
pub fn compose_inbound(stride: usize, unit: BusUnit, class: u8, mtype: u8, msgdata: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; stride];
    r[0x00] = OPCODE_INBOUND;
    r[0x08] = unit.number();
    r[0x09] = class;
    let n = msgdata.len().min(stride - OFF_MSGDATA);
    r[OFF_MSGDATA..OFF_MSGDATA + n].copy_from_slice(&msgdata[..n]);
    r[0x0f] = mtype;
    r
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Geometry { stride, size });
solstice_formats::state_struct!(Ring { base, geometry, slot, system_drained, posted });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::FlatMemory;

    fn ring_at(m: &mut FlatMemory, base: u64) -> Ring {
        let mut r = Ring::new();
        r.program_base(base);
        // A free ring: every slot head 0xff.
        for i in 0..r.slots() {
            m.place(base + i * r.geometry.stride, &[FREE]);
        }
        r
    }

    #[test]
    fn a_ring_with_no_base_refuses_rather_than_guessing() {
        let mut m = FlatMemory::new();
        let mut r = Ring::new();
        assert_eq!(r.post(&mut m, &[0]), Err(RingError::NotProgrammed));
    }

    #[test]
    fn posts_advance_by_a_slot_and_wrap() {
        let mut m = FlatMemory::new();
        let base = 0x2dad000;
        let mut r = ring_at(&mut m, base);
        assert_eq!(r.slots(), 64);
        let first = r.post(&mut m, &[1]).unwrap();
        // The slot is no longer free, so refresh it as the host would.
        m.place(base, &[FREE]);
        let second = r.post(&mut m, &[2]).unwrap();
        assert_eq!((first, second), (base, base + 0x40));
        for i in 2..64 {
            m.place(base + i * 0x40, &[FREE]);
            r.post(&mut m, &[0]).unwrap();
        }
        m.place(base, &[FREE]);
        assert_eq!(r.post(&mut m, &[0]).unwrap(), base, "the 65th post wraps");
    }

    #[test]
    fn a_busy_slot_is_a_repoll_not_a_drop() {
        let mut m = FlatMemory::new();
        let base = 0x2dad000;
        let mut r = ring_at(&mut m, base);
        m.place(base, &[0x00]); // the host has not consumed it
        match r.post(&mut m, &[1]) {
            Err(RingError::SlotBusy { slot, head }) => assert_eq!((slot, head), (base, 0x00)),
            other => panic!("{other:?}"),
        }
        assert_eq!(r.posted, 0, "a busy slot posts nothing");
    }

    fn unit(n: u8) -> BusUnit {
        BusUnit::new(n).unwrap()
    }

    #[test]
    fn op_end_has_the_documented_field_layout() {
        let r = OpEnd { unit: unit(1), request_id: 0x0001_a008, status: 0x0100_0000, ..Default::default() }
            .compose(0x40);
        assert_eq!(r[0x00], OPCODE_INBOUND);
        assert_eq!(r[0x08], 1);
        assert_eq!(r[0x09], BTM_CLASS);
        assert_eq!(r[0x0f], BTM_TYPE_OPEND);
        assert_eq!(&r[0x10..0x14], &0x0001_a008u32.to_be_bytes());
        assert_eq!(&r[0x14..0x18], &0x0100_0000u32.to_be_bytes());
        assert_eq!(r[OFF_REPLY_GATE], 0, "no blob gate on a plain command");
    }

    #[test]
    fn an_open_reply_sets_both_halves_of_the_gate_and_nothing_else() {
        let r = OpEnd { unit: unit(1), request_id: 1, status: 0, assign_conn: Some(2), ..Default::default() }
            .compose(0x40);
        assert_eq!(r[OFF_REPLY_GATE], REPLY_GATE_VAL);
        assert_eq!(&r[OFF_REPLY_BLOB..OFF_REPLY_BLOB + 4], &2u32.to_be_bytes());
        assert!(r[OFF_REPLY_BLOB + 4..OFF_REPLY_BLOB + 16].iter().all(|b| *b == 0));
    }

    #[test]
    fn a_storage_reply_blob_opens_the_gate_and_rides_whole_at_0x18() {
        let mut blob = [0u8; REPLY_BLOB_LEN];
        blob[0] = 0x02;
        blob[1] = 0x3a;
        blob[15] = 0x5a;
        let r = OpEnd { unit: unit(1), request_id: 7, status: 0x0200_0000, blob: Some(blob), ..Default::default() }
            .compose(0x40);
        assert_eq!(r[OFF_REPLY_GATE], REPLY_GATE_VAL);
        assert_eq!(&r[OFF_STATUS..OFF_STATUS + 4], &0x0200_0000u32.to_be_bytes());
        assert_eq!(&r[OFF_REPLY_BLOB..OFF_REPLY_BLOB + REPLY_BLOB_LEN], &blob);
        assert!(r[OFF_REPLY_BLOB + REPLY_BLOB_LEN..].iter().all(|b| *b == 0));
    }

    #[test]
    fn a_station_up_reply_opens_the_blob_gate_because_the_id_lives_in_the_blob() {
        let r = OpEnd { unit: unit(1), request_id: 1, status: 0x0100_0000, station_id: Some(1), ..Default::default() }
            .compose(0x40);
        assert_eq!(r[OFF_REPLY_GATE], REPLY_GATE_VAL, "bit 7 copies the blob, bit 0 routes the id");
        assert_eq!(&r[OFF_STNID..OFF_STNID + 4], &1u32.to_be_bytes());
        // ...and the blob's first word, which an OPEN uses for the connection
        // id, stays zero: the two replies share a gate, not a field.
        assert_eq!(&r[OFF_REPLY_BLOB..OFF_REPLY_BLOB + 4], &[0u8; 4]);
    }

    #[test]
    fn a_direct_select_completion_says_present_with_the_unit_or_absent_as_suppressed() {
        let p = compose_direct_select(0x40, DirectSelectStatus::Present { unit: unit(1), loaded: false });
        assert_eq!((p[0], p[0x0a], p[OFF_FLAGS], p[0x10], p[0x11], p[0x12]), (OPCODE_SUOPC, 1 << 3, 0x03, 0x81, 0, 0));
        assert_eq!(compose_direct_select(0x40, DirectSelectStatus::Present { unit: unit(0), loaded: false })[0x0a], 0);
        assert_eq!(compose_direct_select(0x40, DirectSelectStatus::Present { unit: unit(1), loaded: true })[0x11], 0x40);
        let a = compose_direct_select(0x40, DirectSelectStatus::Absent);
        assert_eq!((a[0], a[OFF_FLAGS]), (OPCODE_SUOPC, REQUEST_SUPPRESSED));
        assert!(a.iter().enumerate().all(|(i, b)| i == 0 || i == OFF_FLAGS || *b == 0), "absent: the suppressed status and nothing else");
    }

    #[test]
    fn suopc_and_inbound_have_their_own_opcodes() {
        assert_eq!(compose_suopc(0x40, 0x03)[0], OPCODE_SUOPC);
        assert_eq!(compose_suopc(0x40, 0x03)[OFF_FLAGS], 0x03);
        let i = compose_inbound(0x40, unit(1), BTM_CLASS, 0x81, &[0xde, 0xad, 0xbe, 0xef]);
        assert_eq!((i[0], i[8], i[9], i[0x0f]), (OPCODE_INBOUND, 1, BTM_CLASS, 0x81));
        // msgdata lands at +0x0c, and +0x0f is the type ON TOP of msgdata[3].
        assert_eq!(&i[0x0c..0x0f], &[0xde, 0xad, 0xbe]);
    }
}
