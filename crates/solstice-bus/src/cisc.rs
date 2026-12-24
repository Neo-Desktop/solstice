//! The CISC AS/400's bus transport: the same IPCF request as the SPD bus's, with no IOMMU.
//!
//! **What it is.**  On a 9402/9404 (V3R2, IMPI) the licensed internal code sends an IOP a request
//! by an asynchronous bus operation (`0D r,7`, command 01): the operation block names the
//! connection (`+0x20`) and the request id (`+0x24`), and the request slot 0x40 below it points
//! (`+0x32`) at the request message.  That message is an **RRCB** byte for byte (inferred from
//! the licensed internal code's use): a 0x18-byte header (`+0x00` u16 its length, `+0x04` the target connection,
//! `+0x0c` the request id), the REQUEST descriptor `3000 <len>` at `+0x18` with the command block
//! in line from `+0x1c`, then out-of-line descriptors `4x00 <len> <address>`, walked by the SPD
//! bus's own grammar ([`crate::rrcb::walk`]).
//!
//! **What differs.**  The address in an out-of-line descriptor is not an I/O token translated by
//! an IOMMU: VLIC took it from `HWA` with immediate bit 0x20, which hands it the frame's REAL
//! address.  So this module is the one
//! further source of a [`Real`] the bus may name (the crate's rule, [`crate::mem`]): **a CISC
//! request's descriptor**, which VLIC filled with a real address before it rang.  The message
//! itself is read by the caller (it sits at a virtual address the processor translates).
//!
//! The answer goes back as the RISC op-end does (the op block on its
//! queue with `+0xF = 02`, the 12-byte `00 00 80 02 | id | status` response and the 16-byte
//! reply blob in the slot) -- the processor's half, `solstice-cpu-impi`'s `Inbound::RequestEnd`.

use crate::mem::{GuestMemory, Real};
use crate::rrcb::{desc_type, is_data_out, walk, Body, DataIn, Descriptor, Rrcb, RrcbError, HDR_LEN};

/// The descriptor type that continues a request message at another real address (probably:
/// it sits in the last 8 bytes of a full first page, its length the rest of the header's).
pub const CONTINUATION: u16 = 0x8800;

/// One request message as the CISC bus carries it: an RRCB whose out-of-line addresses are real.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiscRequest {
    rrcb: Rrcb,
    /// The command block of an out-of-line REQUEST ([`desc_type::REQUEST_OOL`]), read from its
    /// real address when the message was ([`CiscRequest::of_pieces`]).
    request_ool: Option<Vec<u8>>,
}

impl CiscRequest {
    /// The message whose bytes the caller read at `real` (the real address of its first byte),
    /// `bytes` at least its `+0x00` halfword long.  Refused, as an RRCB is, when that length is
    /// outside `(0x18, 0x1000]` or the bytes are shorter than it.
    pub fn of_bytes(real: u64, bytes: &[u8]) -> Result<CiscRequest, RrcbError> {
        let len = Self::length(bytes);
        if len <= HDR_LEN || len > 0x1000 {
            return Err(RrcbError::BadLength { len });
        }
        if bytes.len() < len as usize {
            return Err(RrcbError::Unreadable { at: real });
        }
        let bytes = bytes[..len as usize].to_vec();
        let descriptors = walk(&bytes, len);
        Ok(CiscRequest { rrcb: Rrcb { real: Real::new(real), bytes, descriptors }, request_ool: None })
    }

    /// The message from its first piece -- the bytes of its first 512-byte page, read by the
    /// caller at `real` -- and its continuations: VLIC builds a request in a virtual page, and
    /// when the descriptors overflow it the page's last 8 bytes are an out-of-line descriptor of
    /// type [`CONTINUATION`] naming the REAL address and length of the rest (the virtual
    /// successor page need not be mapped; the header's length counts both pieces and the
    /// continuation descriptor).  The pieces are joined as one RRCB, the continuation
    /// descriptor cut out.  An out-of-line REQUEST's command block is read here too, from its
    /// real address ([`CiscRequest::command`]).
    pub fn of_pieces(real: u64, first: &[u8], mem: &mut dyn GuestMemory) -> Result<(CiscRequest, Vec<(u64, u16)>), RrcbError> {
        let len = Self::length(first);
        if len <= HDR_LEN || len > 0x1000 {
            return Err(RrcbError::BadLength { len });
        }
        let mut bytes = first[..first.len().min(len as usize)].to_vec();
        let mut pieces = Vec::new();
        loop {
            let ds = walk(&bytes, bytes.len() as u16);
            let Some(c) = ds.iter().find(|d| d.kind == CONTINUATION) else { break };
            let Body::OutOfLine { token, .. } = c.body else { break };
            if pieces.len() >= 8 {
                return Err(RrcbError::Unreadable { at: token as u64 });
            }
            let more = mem.read_vec(Real::new(token as u64), c.len as usize).map_err(|_| RrcbError::Unreadable { at: token as u64 })?;
            bytes.truncate(c.at as usize);
            bytes.extend_from_slice(&more);
            pieces.push((token as u64, c.len));
        }
        let joined = bytes.len() as u16;
        let mut whole = bytes;
        whole[0..2].copy_from_slice(&joined.max(HDR_LEN + 1).to_be_bytes());
        let mut r = CiscRequest::of_bytes(real, &whole)?;
        let first_request = r.rrcb.descriptors.iter().find(|d| matches!((d.kind, &d.body), (desc_type::REQUEST, Body::Inline { .. }) | (desc_type::REQUEST_OOL, Body::OutOfLine { .. })));
        if let Some(&Descriptor { at, kind: desc_type::REQUEST_OOL, len, body: Body::OutOfLine { token, .. } }) = first_request {
            let blk = mem
                .read_vec(Real::new(token as u64), len as usize)
                .map_err(|e| RrcbError::RequestUnreachable { at, token, why: format!("real {token:#x}: {e}") })?;
            r.request_ool = Some(blk);
        }
        Ok((r, pieces))
    }

    /// The message's own length, `+0x00` (a halfword: the CISC header's first word is
    /// `<length> <flags>`, `0048 0001` on an open).
    pub fn length(bytes: &[u8]) -> u16 {
        match bytes {
            [a, b, ..] => u16::from_be_bytes([*a, *b]),
            _ => 0,
        }
    }

    /// The RRCB as walked.
    pub fn rrcb(&self) -> &Rrcb {
        &self.rrcb
    }

    /// `+0x0c`, the request id.
    pub fn request_id(&self) -> u32 {
        self.rrcb.request_id()
    }

    /// The command block of the first REQUEST descriptor, and the command (`block+0x02`): in
    /// line ([`desc_type::REQUEST`]), or out of line ([`desc_type::REQUEST_OOL`]) at the real
    /// address its descriptor names, as the SPD bus's REQUEST is through its token.
    pub fn command(&self) -> Result<(u16, Vec<u8>), RrcbError> {
        for d in &self.rrcb.descriptors {
            let blk = match (d.kind, &d.body) {
                (desc_type::REQUEST, Body::Inline { off }) => {
                    let s = *off as usize + 4;
                    let e = (s + d.len as usize).min(self.rrcb.bytes.len());
                    self.rrcb.bytes[s.min(e)..e].to_vec()
                }
                (desc_type::REQUEST_OOL, Body::OutOfLine { token, .. }) => match &self.request_ool {
                    Some(b) => b.clone(),
                    None => return Err(RrcbError::RequestUnreachable { at: d.at, token: *token, why: "the message was read with no storage to read it from".into() }),
                },
                _ => continue,
            };
            if (d.len as usize) < 4 || blk.len() < 4 {
                return Err(RrcbError::ShortRequest { at: d.at, len: d.len });
            }
            return Ok((u16::from_be_bytes([blk[2], blk[3]]), blk));
        }
        Err(RrcbError::NoRequest {
            seen: self.rrcb.descriptors.iter().map(|d| format!("type {:#06x} {:#x}", d.kind, d.len)).collect(),
        })
    }

    /// The real buffers of the out-of-line descriptors of `kind`, in order.
    fn buffers(&self, want: impl Fn(u16) -> bool) -> Vec<(Real, usize)> {
        self.rrcb
            .descriptors
            .iter()
            .filter(|d| want(d.kind))
            .filter_map(|d| match d.body {
                Body::OutOfLine { token, .. } => Some((Real::new(token as u64), d.len as usize)),
                Body::Inline { .. } => None,
            })
            .collect()
    }

    /// Every DATA-OUT byte, in descriptor order (in line, or at a descriptor's real address),
    /// and what could not be gathered (a skip is never silent; a write must see it).
    pub fn data_out(&self, mem: &mut dyn GuestMemory) -> (Vec<u8>, Vec<String>) {
        let mut out = Vec::new();
        let mut skipped = Vec::new();
        for d in &self.rrcb.descriptors {
            if !is_data_out(d.kind) {
                continue;
            }
            match d.body {
                Body::Inline { off } => {
                    let s = off as usize + 4;
                    let e = (s + d.len as usize).min(self.rrcb.bytes.len());
                    if s < e {
                        out.extend_from_slice(&self.rrcb.bytes[s..e]);
                    }
                }
                Body::OutOfLine { token, .. } => match mem.read_vec(Real::new(token as u64), d.len as usize) {
                    Ok(v) => out.extend_from_slice(&v),
                    Err(e) => skipped.push(format!("DATA-OUT type {:#06x} len {:#x} at real {token:#x}: {e}", d.kind, d.len)),
                },
            }
        }
        (out, skipped)
    }

    /// The DATA-IN sink over the request's `0x4800` buffers at their real addresses, in order.
    pub fn data_in<'a>(&self, mem: &'a mut dyn GuestMemory) -> DataIn<'a> {
        DataIn::new(self.buffers(|k| k == desc_type::IOP_FILLS), mem)
    }

    /// The `(real address, length)` of each `0x4800` buffer, in order: what a command the IOP
    /// completes later (a held one) writes its DATA-IN into, the system keeping the buffers
    /// until its op-end ([`CiscRequest::data_in_over`]).
    pub fn fills(&self) -> Vec<(u64, usize)> {
        self.buffers(|k| k == desc_type::IOP_FILLS).into_iter().map(|(r, n)| (r.get(), n)).collect()
    }

    /// The DATA-IN sink over buffers [`CiscRequest::fills`] named.
    pub fn data_in_over<'a>(fills: &[(u64, usize)], mem: &'a mut dyn GuestMemory) -> DataIn<'a> {
        DataIn::new(fills.iter().map(|&(a, n)| (Real::new(a), n)).collect(), mem)
    }

    /// The `(type, length, real address)` of every out-of-line descriptor, for the trace.
    pub fn descriptors(&self) -> Vec<(u16, u16, u32)> {
        self.rrcb
            .descriptors
            .iter()
            .filter_map(|d| match d.body {
                Body::OutOfLine { token, .. } => Some((d.kind, d.len, token)),
                Body::Inline { .. } => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::{FlatMemory, MemError};

    fn unhex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect()
    }

    /// An open request (a 0x48-byte message and the 0x26-byte open block): an RRCB whose
    /// in-line REQUEST is the IPCF open block.
    #[test]
    fn the_open_request_is_an_rrcb() {
        let mut m = unhex("00480001 ffffffff 001e0000 00000088 00000086 00000000 30000026");
        m.extend(unhex("00260100 00000002 00020002 0004ffff ffff0000 00000010 2100"));
        m.resize(0x48, 0);
        let r = CiscRequest::of_bytes(0x40_0000, &m).unwrap();
        assert_eq!(r.request_id(), 0x88);
        let (cmd, blk) = r.command().unwrap();
        assert_eq!(cmd, 0x0100);
        assert_eq!(&blk[8..12], &[0, 2, 0, 2], "the CISC IOP control selector 0002/0002");
    }

    /// A 0x0332 request: a 12-byte block, then 0x4800 buffers at REAL addresses, which the
    /// DATA-IN scatters across in order.
    #[test]
    fn data_in_lands_at_the_descriptors_real_addresses() {
        let mut m = unhex("00280001 00000002 00000000 0000006c 00000000 00000000 3000000c 000c0332 00000000 00000000");
        m.extend(unhex("48000004 00010000 48000200 00020000"));
        m[1] = 0x38;
        let r = CiscRequest::of_bytes(0x1000, &m).unwrap();
        assert_eq!(r.command().unwrap().0, 0x0332);
        assert_eq!(r.descriptors(), vec![(0x4800, 4, 0x10000), (0x4800, 0x200, 0x20000)]);
        let mut mem = FlatMemory::new();
        mem.place(0x10000, &[0; 4]);
        mem.place(0x20000, &[0; 0x200]);
        {
            let mut d = r.data_in(&mut mem);
            assert_eq!(d.capacity(), 0x204);
            assert_eq!(d.put(&[1, 2, 3, 4, 5, 6]), 6);
        }
        let at = mem.addr(0x20000);
        assert_eq!(mem.read_vec(at, 2).unwrap(), vec![5, 6]);
    }

    /// A 0x8000-byte tape read: 58 buffers in the first page, the 6 more in a continuation at
    /// real 0x6080.
    #[test]
    fn a_message_continues_at_a_real_address() {
        let mut m = unhex("02300001 00000003 001e0000 00006200 00000000 00006018 3000000c 000c1004 00008000 00000000");
        for k in 0..58u32 {
            m.extend(unhex("48000200"));
            m.extend((0x2ea00 + 0x200 * k).to_be_bytes());
        }
        m.extend(unhex("88000030 00006080"));
        assert_eq!(m.len(), 0x200);
        let mut mem = FlatMemory::new();
        let mut rest = Vec::new();
        for k in 58..64u32 {
            rest.extend(unhex("48000200"));
            rest.extend((0x2ea00 + 0x200 * k).to_be_bytes());
        }
        mem.place(0x6080, &rest);
        let (r, pieces) = CiscRequest::of_pieces(0x40_0000, &m, &mut mem).unwrap();
        assert_eq!(pieces, vec![(0x6080, 0x30)]);
        assert_eq!(r.command().unwrap().0, 0x1004);
        let d = r.descriptors();
        assert_eq!(d.len(), 64);
        assert_eq!(d[63], (0x4800, 0x200, 0x2ea00 + 0x200 * 63));
    }

    /// A request whose 0x140-byte command block is out of line (`2800 0140 <real>`), sixteen
    /// DATA-OUT descriptors after it: the block is read from its real address.
    #[test]
    fn an_out_of_line_request_is_read_at_its_real_address() {
        let mut m = unhex("00000001 00000005 10000000 006b491f 00000000 00bce030");
        m.extend(unhex("28000140 00070000"));
        for k in 0..16u32 {
            m.extend(unhex("68000028"));
            m.extend((0x10000 + 0x800 * k).to_be_bytes());
        }
        let n = m.len() as u16;
        m[0..2].copy_from_slice(&n.to_be_bytes());
        let mut block = Vec::new();
        for _ in 0..16 {
            block.extend(unhex("00140720 00000014 05c00000 0a630301 0a630302"));
        }
        let mut mem = FlatMemory::new();
        mem.place(0x70000, &block);
        let (r, _) = CiscRequest::of_pieces(0x40_0000, &m, &mut mem).unwrap();
        let (cmd, blk) = r.command().unwrap();
        assert_eq!(cmd, 0x0720);
        assert_eq!(blk, block);
        assert_eq!(r.descriptors().iter().filter(|d| d.0 == desc_type::DATA_OUT_OOL).count(), 16);
        // read with no storage (of_bytes), the block is unreachable, never misread
        let bare = CiscRequest::of_bytes(0x40_0000, &m).unwrap();
        assert!(matches!(bare.command(), Err(RrcbError::RequestUnreachable { token: 0x70000, .. })));
    }

    /// Storage that refuses every read.
    struct NoStorage;
    impl GuestMemory for NoStorage {
        fn read(&mut self, at: Real, into: &mut [u8]) -> Result<(), MemError> {
            Err(MemError { real: at.get(), len: into.len(), what: "no storage" })
        }
        fn write(&mut self, at: Real, from: &[u8]) -> Result<(), MemError> {
            Err(MemError { real: at.get(), len: from.len(), what: "no storage" })
        }
    }

    #[test]
    fn an_out_of_line_request_whose_block_cannot_be_read_is_refused() {
        let mut m = unhex("00000001 00000005 10000000 006b491f 00000000 00bce030 28000010 00070000");
        let n = m.len() as u16;
        m[0..2].copy_from_slice(&n.to_be_bytes());
        let e = CiscRequest::of_pieces(0x40_0000, &m, &mut NoStorage).unwrap_err();
        assert!(matches!(e, RrcbError::RequestUnreachable { at: 0x18, token: 0x70000, .. }), "{e:?}");
    }

    #[test]
    fn an_out_of_line_request_shorter_than_its_command_is_refused() {
        let mut m = unhex("00000001 00000005 10000000 006b491f 00000000 00bce030 28000002 00070000");
        let n = m.len() as u16;
        m[0..2].copy_from_slice(&n.to_be_bytes());
        let mut mem = FlatMemory::new();
        mem.place(0x70000, &[0x00, 0x02]);
        let (r, _) = CiscRequest::of_pieces(0x40_0000, &m, &mut mem).unwrap();
        assert_eq!(r.command(), Err(RrcbError::ShortRequest { at: 0x18, len: 2 }));
    }

    #[test]
    fn a_short_or_long_message_is_refused() {
        assert_eq!(CiscRequest::of_bytes(0, &[0x00, 0x10]), Err(RrcbError::BadLength { len: 0x10 }));
        assert_eq!(CiscRequest::of_bytes(0, &[0x00, 0x48, 0, 0]), Err(RrcbError::Unreadable { at: 0 }));
    }
}
