//! The RRCB (request response control block) and its descriptors.
//!
//! The adapter DMAs the RRCB named by the doorbell's token and walks it:
//! a 0x18-byte header, then descriptors.  The REQUEST descriptor carries the
//! command block; DATA-OUT descriptors carry what the host is sending; the
//! `0x4800` out-of-line buffers are the ones the IOP fills.
//!
//! Nothing here is cached: the RRCB is host storage, the token resolves to a
//! different RRCB on different sends, and the read must happen in the
//! instruction that rang the doorbell.

pub use crate::iommu::Pieces;
use crate::iommu::{IoAddress, Iommu, Span};
use crate::mem::{GuestMemory, Real};

/// The RRCB header's length.
pub const HDR_LEN: u16 = 0x18;
/// `+0x04`: the target connection id.
pub const OFF_TARGET: u64 = 0x04;
/// `+0x0c`: the request id.
pub const OFF_ID: u64 = 0x0c;
/// `+0x14`: the I/O address of the request's 16-byte extended status, where the unit that
/// answers stores it -- the field a record the system answers names its own by
/// ([`crate::bus::ANSWER_EXT_ADDR_AT`]).  The system leaves the 16 bytes zeroed right after the block (at
/// its length), and an answer's reply is read from there by a system that does not take it
/// from the op-end (V4R1); 0 names none.
pub const OFF_EXT_STATUS: u64 = crate::bus::ANSWER_EXT_ADDR_AT as u64;
/// The extended status's length.
pub const EXT_STATUS_LEN: usize = 16;
/// The in-line test is on the descriptor's FIRST BYTE: in line when
/// `(byte0 >> 3) & 3 == 2`.
pub const INLINE_TEST: u8 = 2;
/// `block+0x02`: the CCIOA command.
pub const CMD_OFF: usize = 0x02;

pub mod desc_type {
    /// The command block, in line.
    pub const REQUEST: u16 = 0x3000;
    /// The command block out of line, in a buffer named by a token: the REQUEST's
    /// counterpart of [`DATA_OUT_OOL`] (`0x3000`/`0x2800` as `0x7000`/`0x6800`).  V4R4
    /// sends one when it activates four twinax LUs at once: four `0x0d10` entries do not
    /// fit in line beside their four DATA-OUT descriptors.
    pub const REQUEST_OOL: u16 = 0x2800;
    /// Bytes the host is sending us, in line.
    pub const DATA_OUT: u16 = 0x7000;
    /// DATA-OUT that does NOT ride in the RRCB: the host's bytes in a buffer
    /// named by a token.  The out-of-line types are `0x4800` (the reply
    /// buffers) and `0x6800` (the `0x2001` write data, a `0x0d10` console
    /// body); `0x7000` never occurs out of line.  So the in-line/out-of-line
    /// pair for "the host is sending" is `0x7000`/`0x6800`: an RRCB is capped at
    /// `0x1000`, so a write of a page or more cannot ride in line.
    pub const DATA_OUT_OOL: u16 = 0x6800;
    /// The buffer the IOP fills: the guest allocates it empty and reads it back
    /// (named from that role, not from the type field).  Every DATA-IN answer
    /// this crate composes goes here.
    pub const IOP_FILLS: u16 = 0x4800;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// Bytes live in the RRCB itself, at `rrcb + off`.
    Inline { off: u16 },
    /// Bytes live in a buffer named by a TCE token.  `wide` descriptors are
    /// 0x10 bytes and their extra eight are not decoded; the walk steps over
    /// them by their size.
    OutOfLine { token: u32, wide: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descriptor {
    pub at: u16,
    pub kind: u16,
    pub len: u16,
    pub body: Body,
}

/// Where one DATA-OUT descriptor's bytes are in guest storage ([`Rrcb::data_out_sources`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataSource {
    /// The descriptor type: [`desc_type::DATA_OUT`] (in line) or [`desc_type::DATA_OUT_OOL`].
    pub kind: u16,
    pub len: u16,
    /// The real address of the first byte; `None` for a token that does not resolve.
    pub real: Option<u64>,
    /// The token of an out-of-line descriptor.
    pub token: Option<u32>,
}

solstice_formats::state_struct!(DataSource { kind, len, real, token });

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RrcbError {
    /// The wire's length is outside `(HDR_LEN, 0x1000]`.
    BadLength { len: u16 },
    Unreadable { at: u64 },
    /// No REQUEST descriptor in the walk: we cannot know what is being asked.
    NoRequest { seen: Vec<String> },
    /// The REQUEST descriptor is shorter than `block+0x04`.
    ShortRequest { at: u16, len: u16 },
    /// An out-of-line REQUEST whose token does not resolve, or whose buffer cannot be read.
    RequestUnreachable { at: u16, token: u32, why: String },
}

impl core::fmt::Display for RrcbError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            RrcbError::BadLength { len } => {
                write!(f, "RRCB length {len:#x} from the wire is outside (0x18, 0x1000]")
            }
            RrcbError::Unreadable { at } => write!(f, "RRCB storage at real {at:#x} unreadable"),
            RrcbError::NoRequest { seen } => write!(
                f,
                "no REQUEST (0x3000) descriptor in the RRCB [{}]",
                if seen.is_empty() { "no descriptors at all".into() } else { seen.join(", ") }
            ),
            RrcbError::ShortRequest { at, len } => write!(
                f,
                "REQUEST descriptor at RRCB+{at:#x} is only {len:#x} bytes, shorter than block+0x04"
            ),
            RrcbError::RequestUnreachable { at, token, why } => write!(
                f,
                "the out-of-line REQUEST (0x2800) at RRCB+{at:#x}, token {token:#x}, cannot be read: {why}"
            ),
        }
    }
}

/// One RRCB, read whole at doorbell time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rrcb {
    pub real: Real,
    pub bytes: Vec<u8>,
    pub descriptors: Vec<Descriptor>,
}

impl Rrcb {
    /// DMA the RRCB and walk it.  `len` is the wire's `rrcblen`.
    pub fn read(mem: &mut dyn GuestMemory, at: Real, len: u16) -> Result<Rrcb, RrcbError> {
        if len <= HDR_LEN || len > 0x1000 {
            return Err(RrcbError::BadLength { len });
        }
        let bytes = mem
            .read_vec(at, len as usize)
            .map_err(|_| RrcbError::Unreadable { at: at.get() })?;
        let descriptors = walk(&bytes, len);
        Ok(Rrcb { real: at, bytes, descriptors })
    }

    pub fn target_conn(&self) -> u32 {
        be32(&self.bytes, OFF_TARGET as usize)
    }
    pub fn request_id(&self) -> u32 {
        be32(&self.bytes, OFF_ID as usize)
    }
    /// The I/O address of the extended status ([`OFF_EXT_STATUS`]); `None` when it is 0.
    pub fn ext_status(&self) -> Option<IoAddress> {
        Some(be32(&self.bytes, OFF_EXT_STATUS as usize)).filter(|&t| t != 0).map(|t| IoAddress::from(u64::from(t)))
    }

    /// The command block of the first REQUEST descriptor, and the command: in line
    /// ([`desc_type::REQUEST`]) or out of line ([`desc_type::REQUEST_OOL`], its buffer
    /// resolved through its token).
    pub fn command(
        &self,
        mem: &mut dyn GuestMemory,
        iommu: &Iommu,
        selector: u8,
    ) -> Result<(u16, Vec<u8>), RrcbError> {
        for d in &self.descriptors {
            let blk = match (d.kind, &d.body) {
                (desc_type::REQUEST, Body::Inline { off }) => {
                    let s = *off as usize + 4;
                    let e = (s + d.len as usize).min(self.bytes.len());
                    self.bytes[s.min(self.bytes.len())..e].to_vec()
                }
                (desc_type::REQUEST_OOL, Body::OutOfLine { token, .. }) => {
                    let token = *token;
                    let unreachable = |why: String| RrcbError::RequestUnreachable { at: d.at, token, why };
                    read_span(mem, iommu, selector, token, d.len as usize).map_err(unreachable)?
                }
                // An in-line 0x2800 or an out-of-line 0x3000 is no form the guest was seen to
                // send: not found rather than mis-parsed, so an unread command halts.
                _ => continue,
            };
            if (d.len as usize) < CMD_OFF + 2 || blk.len() < CMD_OFF + 2 {
                return Err(RrcbError::ShortRequest { at: d.at, len: d.len });
            }
            return Ok((be16(&blk, CMD_OFF), blk));
        }
        Err(RrcbError::NoRequest { seen: self.descriptors.iter().map(describe).collect() })
    }

    /// Every DATA-OUT byte, in descriptor order: in-line bodies and out-of-line
    /// buffers resolved through their token.  Bounded; an unreadable or
    /// unresolved piece is skipped, so the caller sees a short frame, never a
    /// guess.
    pub fn data_out(
        &self,
        mem: &mut dyn GuestMemory,
        iommu: &Iommu,
        selector: u8,
        cap: usize,
    ) -> Vec<u8> {
        self.data_out_reporting(mem, iommu, selector, cap).0
    }

    /// The same, and what it could NOT gather.
    ///
    /// For a READ a short frame is merely short, but for a WRITE it is a wrong
    /// write, and the controller can only say "the DATA-OUT is not the length
    /// this command needs" without being able to say why.  Every skip is named
    /// here so the halt can carry it.
    pub fn data_out_reporting(
        &self,
        mem: &mut dyn GuestMemory,
        iommu: &Iommu,
        selector: u8,
        cap: usize,
    ) -> (Vec<u8>, Vec<String>) {
        let mut skipped: Vec<String> = Vec::new();
        let mut out = Vec::new();
        for d in &self.descriptors {
            if !is_data_out(d.kind) {
                continue;
            }
            // A TRUNCATION IS NEVER SILENT.  The cap exists so a malformed
            // descriptor cannot make us read the world; it must not quietly
            // shorten a well-formed request (a 32-sector `0x2001` needs 0x4100
            // bytes -- headers 0x100 then data 0x4000).
            if out.len() >= cap || d.len as usize > cap - out.len() {
                skipped.push(format!(
                    "DATA-OUT type {:#06x} len {:#x} TRUNCATED: the gather cap is {cap:#x} and {:#x} byte(s) are already held",
                    d.kind,
                    d.len,
                    out.len()
                ));
                continue;
            }
            let take = d.len as usize;
            match d.body {
                Body::Inline { off } => {
                    let s = off as usize + 4;
                    let e = (s + take).min(self.bytes.len());
                    if s < e {
                        out.extend_from_slice(&self.bytes[s..e]);
                    }
                }
                Body::OutOfLine { token, .. } => match read_span(mem, iommu, selector, token, take) {
                    Ok(v) => {
                        skipped.push(format!(
                            "DATA-OUT type {:#06x} len {:#x} token {token:#x}, first 8 {}",
                            d.kind,
                            d.len,
                            v.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>()
                        ));
                        out.extend_from_slice(&v);
                    }
                    Err(why) => skipped.push(format!("DATA-OUT type {:#06x} len {:#x} token {token:#x}: {why}", d.kind, d.len)),
                },
            }
        }
        for d in &self.descriptors {
            if d.kind != desc_type::REQUEST
                && d.kind != desc_type::REQUEST_OOL
                && !is_data_out(d.kind)
                && d.kind != desc_type::IOP_FILLS
            {
                skipped.push(format!("descriptor type {:#06x} len {:#x} is not a type we gather", d.kind, d.len));
            }
        }
        (out, skipped)
    }

    /// Where each DATA-OUT descriptor's bytes lie in guest storage, in descriptor order: in
    /// line, inside the RRCB itself; out of line, the real address its token resolves to
    /// (`None` when it does not resolve).
    pub fn data_out_sources(&self, mem: &mut dyn GuestMemory, iommu: &Iommu, selector: u8) -> Vec<DataSource> {
        self.descriptors
            .iter()
            .filter(|d| is_data_out(d.kind))
            .map(|d| match d.body {
                Body::Inline { off } => DataSource { kind: d.kind, len: d.len, real: Some(self.real.get() + off as u64 + 4), token: None },
                Body::OutOfLine { token, .. } => DataSource {
                    kind: d.kind,
                    len: d.len,
                    real: iommu.resolve(mem, selector, token, None).ok().map(Real::get),
                    token: Some(token),
                },
            })
            .collect()
    }

    /// The out-of-line buffers, whatever their type, with the real storage each occupies
    /// ([`Iommu::pieces`]: page by page through the window).
    pub fn buffers(
        &self,
        mem: &mut dyn GuestMemory,
        iommu: &Iommu,
        selector: u8,
    ) -> Vec<(u16, u16, u32, Span)> {
        self.descriptors
            .iter()
            .filter_map(|d| match d.body {
                Body::OutOfLine { token, .. } => {
                    Some((d.kind, d.len, token, iommu.pieces(mem, selector, token, d.len as usize)))
                }
                Body::Inline { .. } => None,
            })
            .collect()
    }
}

/// `len` bytes from the I/O address `token`, each I/O page read through its own TCE entry.
fn read_span(mem: &mut dyn GuestMemory, iommu: &Iommu, selector: u8, token: u32, len: usize) -> Result<Vec<u8>, String> {
    let pieces = iommu.pieces(mem, selector, token, len).map_err(|(_, f)| format!("does not resolve: {f}"))?;
    let mut v = Vec::with_capacity(len);
    for (at, n) in pieces {
        v.extend(mem.read_vec(at, n).map_err(|e| format!("at {at:?} unreadable ({e})"))?);
    }
    Ok(v)
}

/// "The host is sending these bytes", in either position.
pub fn is_data_out(kind: u16) -> bool {
    kind == desc_type::DATA_OUT || kind == desc_type::DATA_OUT_OOL
}

fn describe(d: &Descriptor) -> String {
    match d.body {
        Body::Inline { .. } => match d.kind {
            desc_type::REQUEST => format!("REQUEST {:#x}", d.len),
            desc_type::DATA_OUT => format!("DATA-OUT {:#x}", d.len),
            k => format!("type {k:#06x} {:#x}", d.len),
        },
        Body::OutOfLine { .. } => format!("out-of-line type {:#06x}", d.kind),
    }
}

/// The descriptor grammar, including BOTH advance rules.
pub fn walk(bytes: &[u8], len: u16) -> Vec<Descriptor> {
    let mut out = Vec::new();
    let mut off = HDR_LEN as usize;
    let bound = (len as usize).min(bytes.len());
    while off + 4 <= bound {
        let b0 = bytes[off];
        let kind = be16(bytes, off);
        let dlen = be16(bytes, off + 2);
        if (b0 >> 3) & 3 != INLINE_TEST {
            let wide = (b0 >> 2) & 1 == 1;
            let token = if off + 8 <= bytes.len() { be32(bytes, off + 4) } else { 0 };
            out.push(Descriptor { at: off as u16, kind, len: dlen, body: Body::OutOfLine { token, wide } });
            off += if wide { 0x10 } else { 8 };
            continue;
        }
        out.push(Descriptor { at: off as u16, kind, len: dlen, body: Body::Inline { off: off as u16 } });
        off += ((dlen as usize) + 0xb) & !7;
    }
    out
}

fn be16(b: &[u8], o: usize) -> u16 {
    if o + 2 > b.len() { return 0; }
    u16::from_be_bytes([b[o], b[o + 1]])
}
fn be32(b: &[u8], o: usize) -> u32 {
    if o + 4 > b.len() { return 0; }
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// The DATA-IN side: the `0x4800` buffers, as one scatter sink.
///
/// A controller never sees an address — it calls [`DataIn::put`] and the bus
/// scatters across the descriptors the guest supplied, in order.  That is what
/// keeps `solstice-iop` and `solstice-devices` unable to name guest memory.
pub struct DataIn<'a> {
    /// The buffers, each the real storage it occupies.
    segs: Vec<Pieces>,
    mem: &'a mut dyn GuestMemory,
    cursor: usize,
    written: usize,
    digest: u64,
    head: Vec<u8>,
    pub writes: Vec<(u64, usize)>,
}

impl<'a> DataIn<'a> {
    /// Buffers each contiguous in real storage: one piece apiece.
    pub(crate) fn new(segs: Vec<(Real, usize)>, mem: &'a mut dyn GuestMemory) -> Self {
        Self::scattered(segs.into_iter().map(|s| vec![s]).collect(), mem)
    }

    /// Buffers each in one or more pieces of real storage ([`Rrcb::buffers`]).
    pub(crate) fn scattered(segs: Vec<Pieces>, mem: &'a mut dyn GuestMemory) -> Self {
        DataIn { segs, mem, cursor: 0, written: 0, digest: 0xcbf2_9ce4_8422_2325, head: Vec::new(), writes: Vec::new() }
    }

    /// Total bytes the guest offered.
    pub fn capacity(&self) -> usize {
        self.segment_lens().iter().sum()
    }
    pub fn written(&self) -> usize {
        self.written
    }
    /// FNV-1a over every byte handed to the guest.  A digest makes a whole
    /// install's fills comparable for the cost of a multiply per byte.
    pub fn digest(&self) -> u64 {
        self.digest
    }
    /// The first bytes handed to the guest, for a diff that has to say WHAT
    /// differs and not merely that something does.
    pub fn head(&self) -> &[u8] {
        &self.head
    }
    pub fn segments(&self) -> usize {
        self.segs.len()
    }
    /// The length of each buffer, in order — some replies are shaped by it
    /// (a reply with separate header and data buffer lists).
    pub fn segment_lens(&self) -> Vec<usize> {
        self.segs.iter().map(|s| s.iter().map(|p| p.1).sum()).collect()
    }

    /// Append bytes, scattering across the remaining buffers.  Returns how many
    /// landed; a short return means the guest's buffers are full, which is a
    /// fact about the request, not an error.
    pub fn put(&mut self, mut bytes: &[u8]) -> usize {
        let mut done = 0;
        while !bytes.is_empty() {
            let Some(buffer) = self.segs.first() else { break };
            // The piece of the buffer the cursor is in, and how far into it.
            let mut used = self.cursor;
            let mut piece = None;
            for &(base, len) in buffer {
                if used < len {
                    piece = Some((base, len, used));
                    break;
                }
                used -= len;
            }
            let Some((base, len, used)) = piece else {
                self.segs.remove(0);
                self.cursor = 0;
                continue;
            };
            let n = bytes.len().min(len - used);
            let at = base.offset(used as u64);
            self.mem.note("data-in");
            if self.mem.write(at, &bytes[..n]).is_err() {
                break;
            }
            for b in &bytes[..n] {
                if self.head.len() < 0x1100 {
                    self.head.push(*b);
                }
                self.digest ^= *b as u64;
                self.digest = self.digest.wrapping_mul(0x0000_0100_0000_01b3);
            }
            self.writes.push((at.get(), n));
            self.cursor += n;
            self.written += n;
            done += n;
            bytes = &bytes[n..];
        }
        done
    }

    /// Skip to the start of the next buffer — the shape a reply with separate
    /// header and data lists needs.
    pub fn next_segment(&mut self) {
        if !self.segs.is_empty() {
            self.segs.remove(0);
            self.cursor = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::FlatMemory;

    /// A worked RRCB: a 0x28-byte block with one in-line REQUEST descriptor
    /// carrying command 0x0100.
    fn open_rrcb() -> Vec<u8> {
        let mut b = vec![0u8; 0x28];
        b[0x00..0x04].copy_from_slice(&0x28u32.to_be_bytes());
        b[0x04..0x08].copy_from_slice(&0xffff_ffffu32.to_be_bytes());
        b[0x0c..0x10].copy_from_slice(&0x0001_a000u32.to_be_bytes());
        // descriptor at +0x18: in-line (byte0 >> 3) & 3 == 2 -> 0x30 has bits
        // 0b0011_0000, (0x30 >> 3) & 3 = 0b110 & 3 = 2.  type 0x3000, len 0x0c.
        b[0x18..0x1a].copy_from_slice(&desc_type::REQUEST.to_be_bytes());
        b[0x1a..0x1c].copy_from_slice(&0x0cu16.to_be_bytes());
        b[0x1c..0x1e].copy_from_slice(&0x0028u16.to_be_bytes()); // block length
        b[0x1e..0x20].copy_from_slice(&0x0100u16.to_be_bytes()); // the command
        b
    }

    #[test]
    fn walks_an_inline_request_and_reads_the_command() {
        let mut m = FlatMemory::new();
        m.place(0x2000, &open_rrcb());
        let at = m.addr(0x2000);
        let r = Rrcb::read(&mut m, at, 0x28).unwrap();
        assert_eq!(r.request_id(), 0x0001_a000);
        assert_eq!(r.target_conn(), 0xffff_ffff);
        let (cmd, blk) = r.command(&mut m, &Iommu::new(), 0).unwrap();
        assert_eq!(cmd, 0x0100);
        assert_eq!(blk.len(), 0x0c);
    }

    #[test]
    fn a_short_wire_length_is_refused_rather_than_walked() {
        let mut m = FlatMemory::new();
        let at = m.addr(0);
        assert_eq!(Rrcb::read(&mut m, at, 0x10), Err(RrcbError::BadLength { len: 0x10 }));
        assert_eq!(Rrcb::read(&mut m, at, 0x2000), Err(RrcbError::BadLength { len: 0x2000 }));
    }

    #[test]
    fn no_request_descriptor_names_what_it_did_see() {
        let mut m = FlatMemory::new();
        let mut b = open_rrcb();
        b[0x18..0x1a].copy_from_slice(&desc_type::DATA_OUT.to_be_bytes());
        m.place(0x3000, &b);
        let at = m.addr(0x3000);
        let r = Rrcb::read(&mut m, at, 0x28).unwrap();
        match r.command(&mut m, &Iommu::new(), 0) {
            Err(RrcbError::NoRequest { seen }) => assert_eq!(seen, vec!["DATA-OUT 0xc".to_string()]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn out_of_line_descriptors_advance_by_8_or_16() {
        // The shape of a 0x0332: two 8-byte out-of-line descriptors at +0x28
        // and +0x30, tokens 0x000a1000 and 0x000a2000.
        let mut b = vec![0u8; 0x38];
        b[0x18] = 0x30; // in-line REQUEST, len 0x0c
        b[0x19] = 0x00;
        b[0x1a..0x1c].copy_from_slice(&0x0cu16.to_be_bytes());
        b[0x28..0x2a].copy_from_slice(&desc_type::IOP_FILLS.to_be_bytes());
        b[0x2a..0x2c].copy_from_slice(&0x1000u16.to_be_bytes());
        b[0x2c..0x30].copy_from_slice(&0x000a_1000u32.to_be_bytes());
        b[0x30..0x32].copy_from_slice(&desc_type::IOP_FILLS.to_be_bytes());
        b[0x32..0x34].copy_from_slice(&0x0384u16.to_be_bytes());
        b[0x34..0x38].copy_from_slice(&0x000a_2000u32.to_be_bytes());
        let d = walk(&b, 0x38);
        assert_eq!(d.len(), 3);
        assert_eq!(d[1].body, Body::OutOfLine { token: 0x000a_1000, wide: false });
        assert_eq!(d[2].body, Body::OutOfLine { token: 0x000a_2000, wide: false });
        assert_eq!(d[1].len as usize + d[2].len as usize, 0x1384);
    }

    #[test]
    fn out_of_line_data_out_is_gathered_too() {
        // A write of a page or more CANNOT ride in line (an RRCB is capped at
        // 0x1000), so it arrives as 0x6800 out-of-line descriptors.  A gatherer
        // that reads only 0x7000 hands the controller an empty buffer and every
        // such write is silently lost.
        let mut m = FlatMemory::new();
        let table = 0x10_0000u64;
        m.place(table + 8, &[0x00, 0x00, 0x00, 0x00, 0x00, 0x50, 0x08, 0x00]); // index 1 -> frame
        let mut io = Iommu::new();
        io.program(0, crate::iommu::Window { table, start: 0, size: 1 });
        let token = 1u32 << 12;
        let real = io.resolve(&mut m, 0, token, None).unwrap();
        m.write(real, &[0xab; 0x40]).unwrap();

        let mut b = vec![0u8; 0x30];
        b[0x18] = 0x30; // in-line REQUEST, len 0x0c
        b[0x1a..0x1c].copy_from_slice(&0x0cu16.to_be_bytes());
        b[0x28..0x2a].copy_from_slice(&desc_type::DATA_OUT_OOL.to_be_bytes());
        b[0x2a..0x2c].copy_from_slice(&0x40u16.to_be_bytes());
        b[0x2c..0x30].copy_from_slice(&token.to_be_bytes());
        m.place(0x4000, &b);
        let at = m.addr(0x4000);
        let r = Rrcb::read(&mut m, at, 0x30).unwrap();
        let got = r.data_out(&mut m, &io, 0, 0x4000);
        assert_eq!(got.len(), 0x40, "the out-of-line body is gathered");
        assert!(got.iter().all(|x| *x == 0xab));
    }

    #[test]
    fn an_out_of_line_request_is_read_through_its_token() {
        // V4R4 activating four twinax LUs at once: the four-entry 0x0d10 block rides out of
        // line (0x2800), beside the four in-line DATA-OUT pieces.
        let mut m = FlatMemory::new();
        let table = 0x10_0000u64;
        m.place(table + 8, &[0x00, 0x00, 0x00, 0x00, 0x00, 0x50, 0x08, 0x00]); // index 1 -> frame
        let mut io = Iommu::new();
        io.program(0, crate::iommu::Window { table, start: 0, size: 1 });
        let token = 1u32 << 12;
        let real = io.resolve(&mut m, 0, token, None).unwrap();
        let mut blk = Vec::new();
        for _ in 0..4 {
            blk.extend_from_slice(&[0x00, 0x0c, 0x0d, 0x10, 0x00, 0x08, 0, 0, 0, 0, 0, 1]);
        }
        m.write(real, &blk).unwrap();

        let mut b = vec![0u8; 0x30];
        b[0x18..0x1a].copy_from_slice(&desc_type::REQUEST_OOL.to_be_bytes());
        b[0x1a..0x1c].copy_from_slice(&0x30u16.to_be_bytes());
        b[0x1c..0x20].copy_from_slice(&token.to_be_bytes());
        b[0x20] = 0x70; // in-line DATA-OUT, len 8
        b[0x22..0x24].copy_from_slice(&0x08u16.to_be_bytes());
        m.place(0x4000, &b);
        let at = m.addr(0x4000);
        let r = Rrcb::read(&mut m, at, 0x30).unwrap();
        let (cmd, got) = r.command(&mut m, &io, 0).unwrap();
        assert_eq!(cmd, 0x0d10);
        assert_eq!(got, blk, "the whole out-of-line block");
        // a token that does not resolve is named, not guessed
        let mut b2 = b.clone();
        b2[0x1c..0x20].copy_from_slice(&(9u32 << 12).to_be_bytes());
        m.place(0x5000, &b2);
        let at2 = m.addr(0x5000);
        let r2 = Rrcb::read(&mut m, at2, 0x30).unwrap();
        assert!(matches!(r2.command(&mut m, &io, 0), Err(RrcbError::RequestUnreachable { .. })));
    }

    #[test]
    fn a_gather_truncation_is_reported_rather_than_silently_short() {
        // A 32-sector 0x2001 needs 0x4100 DATA-OUT bytes (headers 0x100 then
        // data 0x4000); a cap must report the truncation, never return exactly
        // the data and drop the headers.
        let mut m = FlatMemory::new();
        let mut b = vec![0u8; 0x28];
        b[0x18] = 0x38; // in-line DATA-OUT: (0x38 >> 3) & 3 == 2
        b[0x19] = 0x00;
        b[0x18..0x1a].copy_from_slice(&desc_type::DATA_OUT.to_be_bytes());
        b[0x1a..0x1c].copy_from_slice(&0x10u16.to_be_bytes());
        m.place(0x5000, &b);
        let at = m.addr(0x5000);
        let r = Rrcb::read(&mut m, at, 0x28).unwrap();
        let io = Iommu::new();
        let (bytes, skipped) = r.data_out_reporting(&mut m, &io, 0, 8);
        assert!(bytes.is_empty(), "nothing is returned rather than half a descriptor");
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].contains("TRUNCATED"), "{}", skipped[0]);
    }

    #[test]
    fn data_in_scatters_across_the_guests_buffers() {
        let mut m = FlatMemory::new();
        let (a, b) = (m.addr(0x8000), m.addr(0x9000));
        let mut di = DataIn::new(vec![(a, 4), (b, 8)], &mut m);
        assert_eq!(di.capacity(), 12);
        assert_eq!(di.put(&[1, 2, 3, 4, 5, 6]), 6);
        assert_eq!(di.written(), 6);
        drop(di);
        assert_eq!(m.snapshot(0x8000, 4), vec![1, 2, 3, 4]);
        assert_eq!(m.snapshot(0x9000, 4), vec![5, 6, 0, 0]);
    }

    #[test]
    fn data_in_put_is_short_when_the_buffers_run_out() {
        let mut m = FlatMemory::new();
        let a = m.addr(0x8000);
        let mut di = DataIn::new(vec![(a, 2)], &mut m);
        assert_eq!(di.put(&[1, 2, 3, 4]), 2);
    }

    #[test]
    fn a_buffer_in_two_pieces_of_real_storage_is_still_one_buffer() {
        let mut m = FlatMemory::new();
        let (a, b, c) = (m.addr(0x8ffc), m.addr(0x3000), m.addr(0x9800));
        let mut di = DataIn::scattered(vec![vec![(a, 4), (b, 4)], vec![(c, 4)]], &mut m);
        assert_eq!(di.segment_lens(), vec![8, 4]);
        assert_eq!(di.capacity(), 12);
        assert_eq!(di.put(&[1, 2, 3, 4, 5, 6]), 6);
        di.next_segment();
        assert_eq!(di.put(&[7]), 1);
        drop(di);
        assert_eq!(m.snapshot(0x8ffc, 8), vec![1, 2, 3, 4, 0, 0, 0, 0], "nothing past the first piece");
        assert_eq!(m.snapshot(0x3000, 4), vec![5, 6, 0, 0]);
        assert_eq!(m.snapshot(0x9800, 1), vec![7]);
    }

    /// A DATA-OUT and a DATA-IN buffer that each run past their I/O page onto an entry that does
    /// NOT continue it: the bytes past the boundary come from, and go to, the next entry's frame.
    #[test]
    fn buffers_that_cross_onto_a_discontiguous_entry_move_page_by_page() {
        let mut m = FlatMemory::new();
        let table = 0x10_0000u64;
        // I/O pages 1 -> frame 0x50, 2 -> frame 0x70 (not 0x51), 3 -> frame 0x60, 4 -> frame 0x80.
        for (idx, frame) in [(1u64, 0x50u64), (2, 0x70), (3, 0x60), (4, 0x80)] {
            let mut e = [0u8; 8];
            e[1..7].copy_from_slice(&((frame << 4) | 0x8).to_be_bytes()[2..8]);
            m.place(table + idx * 8, &e);
        }
        let mut io = Iommu::new();
        io.program(0, crate::iommu::Window { table, start: 0, size: 1 });
        m.place(0x50ff8, &[1, 2, 3, 4, 5, 6, 7, 8]);
        m.place(0x70000, &[9, 10, 11, 12, 13, 14, 15, 16]);

        let mut b = vec![0u8; 0x38];
        b[0x18..0x1a].copy_from_slice(&desc_type::REQUEST.to_be_bytes());
        b[0x1a..0x1c].copy_from_slice(&0x04u16.to_be_bytes());
        b[0x1e..0x20].copy_from_slice(&0x1000u16.to_be_bytes());
        // out-of-line DATA-OUT, 0x10 bytes from I/O 0x1ff8; out-of-line fills, 0x10 from 0x3ff8
        b[0x20..0x22].copy_from_slice(&desc_type::DATA_OUT_OOL.to_be_bytes());
        b[0x22..0x24].copy_from_slice(&0x10u16.to_be_bytes());
        b[0x24..0x28].copy_from_slice(&0x1ff8u32.to_be_bytes());
        b[0x28..0x2a].copy_from_slice(&desc_type::IOP_FILLS.to_be_bytes());
        b[0x2a..0x2c].copy_from_slice(&0x10u16.to_be_bytes());
        b[0x2c..0x30].copy_from_slice(&0x3ff8u32.to_be_bytes());
        m.place(0x4000, &b);
        let at = m.addr(0x4000);
        let r = Rrcb::read(&mut m, at, 0x30).unwrap();
        assert!(r.descriptors.iter().any(|d| d.kind == desc_type::IOP_FILLS), "{:?}", r.descriptors);

        let (out, _) = r.data_out_reporting(&mut m, &io, 0, 0x100);
        assert_eq!(out, (1..=16).collect::<Vec<u8>>(), "the second half from frame 0x70, not 0x51");

        let fills: Vec<Pieces> = r
            .buffers(&mut m, &io, 0)
            .into_iter()
            .filter(|b| b.0 == desc_type::IOP_FILLS)
            .map(|b| b.3.unwrap())
            .collect();
        assert_eq!(fills, vec![vec![(m.addr(0x60ff8), 8), (m.addr(0x80000), 8)]]);
        let mut di = DataIn::scattered(fills, &mut m);
        assert_eq!(di.put(&[0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf]), 16);
        drop(di);
        assert_eq!(m.snapshot(0x60ff8, 8), vec![0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7]);
        assert_eq!(m.snapshot(0x80000, 8), vec![0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf]);
        assert_eq!(m.snapshot(0x61000, 8), vec![0; 8], "nothing at the frame that would continue page 3");
    }

    #[test]
    fn next_segment_starts_the_second_buffer_list() {
        let mut m = FlatMemory::new();
        let (a, b) = (m.addr(0x8000), m.addr(0x9000));
        let mut di = DataIn::new(vec![(a, 8), (b, 8)], &mut m);
        di.put(&[0xaa, 0xbb]);
        di.next_segment();
        di.put(&[0xcc]);
        drop(di);
        assert_eq!(m.snapshot(0x8000, 3), vec![0xaa, 0xbb, 0x00]);
        assert_eq!(m.snapshot(0x9000, 1), vec![0xcc]);
    }
}
