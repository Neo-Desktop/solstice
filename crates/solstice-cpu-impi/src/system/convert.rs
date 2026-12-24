//! The conversions into and out of the compressed record streams of SNA and MULTI-LEAVING
//! remote job entry (MRJE): CVTCS (character to SNA), CVTCM (character to MRJE) and CVTMC (MRJE
//! to character).  CVTSC (SNA to character) is in `character.rs`.
//!
//! All three are `BE B3 e B1 D1 B2 D2`: op1 the receiver (length R(14)), op2 the source (length
//! R(15)), B(B3) the address of the controls.  The controls carry the receiver and source
//! offsets in and out, so an invocation continues where the last one ended; the instructions are
//! interruptible and are modelled as running to their end.  CC 0 source exhausted, 1 receiver
//! overrun.  A specification exception suppresses the instruction (nothing is stored); a
//! conversion or length conformance exception terminates it.
//!
//! Here the conversions work on byte slices: the whole source, the whole receiver (bytes
//! before the receiver offset untouched), and the controls, updated on a condition code.

/// Why a conversion did not end with a condition code.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ConvStop {
    /// Specification exception (0x18).
    Spec(String),
    /// Conversion exception (0x48).
    Conv(String),
    /// Length conformance exception (0x3C).
    Length(String),
    /// A case with no defined result: the run stops.
    Check(String),
}

use ConvStop::*;

const BLANK: u8 = 0x40;

/// Where the next source data byte is: its offset, and how many data bytes are left before the
/// next gap.  CVTCS and CVTCM sources are data fields of `field` bytes separated by gaps of
/// `gap` bytes, read as if the fields were contiguous; a field length
/// of 0 makes the whole source one field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cursor {
    pos: usize,
    left: usize,
}

struct Fields<'a> {
    src: &'a [u8],
    field: usize,
    gap: usize,
}

impl Fields<'_> {
    /// The next data byte, the cursor moved past it; `None` at the end of the source (the cursor
    /// unchanged: it may point at the start of a gap, never into one).
    fn next(&self, c: &mut Cursor) -> Option<u8> {
        let (mut pos, mut left) = (c.pos, c.left);
        if self.field != 0 && left == 0 {
            pos += self.gap;
            left = self.field;
        }
        let b = *self.src.get(pos)?;
        c.pos = pos + 1;
        c.left = if self.field != 0 { left - 1 } else { 0 };
        Some(b)
    }

    /// The next `n` data bytes, or `None` (the cursor unchanged) when the source holds fewer.
    fn take(&self, c: &mut Cursor, n: usize) -> Option<Vec<u8>> {
        let mut t = *c;
        let v = (0..n).map(|_| self.next(&mut t)).collect::<Option<Vec<u8>>>()?;
        *c = t;
        Some(v)
    }

    /// The cursor after `n` data bytes (which the source holds).
    fn skip(&self, mut c: Cursor, n: usize) -> Cursor {
        for _ in 0..n {
            self.next(&mut c);
        }
        c
    }
}

/// `v` without its trailing blanks.
fn trim_blanks(v: &[u8]) -> &[u8] {
    let end = v.iter().rposition(|&b| b != BLANK).map_or(0, |i| i + 1);
    &v[..end]
}

/// The length of the run of bytes equal to `v[i]` from `i`, at most `max`.
fn run(v: &[u8], i: usize, max: usize) -> usize {
    v[i..].iter().take(max).take_while(|&&b| b == v[i]).count()
}

// ---------------------------------------------------------------------- SNA compression
//
// A compression string is an SCB, bits 0-1 the kind, bits 2-7 the count n:
// 00 n nonduplicate characters follow (1-63), 10 n prime compression characters deleted (2-63),
// 11 n duplicates of the specimen byte that follows deleted (3-63).  Prime strings are two or
// more consecutive prime characters, duplicate strings three or more identical others.

/// One SNA compression string.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Sna {
    Nondup(Vec<u8>),
    Prime(usize),
    Dup(usize, u8),
}

impl Sna {
    fn chars(&self) -> usize {
        match self {
            Sna::Nondup(v) => v.len(),
            Sna::Prime(n) | Sna::Dup(n, _) => *n,
        }
    }
    fn bytes(&self) -> Vec<u8> {
        match self {
            Sna::Nondup(v) => [&[v.len() as u8][..], v].concat(),
            Sna::Prime(n) => vec![0x80 | *n as u8],
            Sna::Dup(n, c) => vec![0xC0 | *n as u8, *c],
        }
    }
}

/// The compression strings for `v`: its first `fixed` characters always in a nonduplicate
/// string (the transparency control), the longest runs taken first, a run
/// longer than 63 split at 63 (a remainder too short to compress joins the nonduplicates).
fn sna_compress(v: &[u8], prime: u8, fixed: usize) -> Vec<Sna> {
    let mut out = Vec::new();
    let mut nd: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let n = if i < fixed { 1 } else { run(v, i, 63) };
        let c = v[i];
        let kind = if i < fixed {
            None
        } else if c == prime && n >= 2 {
            Some(Sna::Prime(n))
        } else if c != prime && n >= 3 {
            Some(Sna::Dup(n, c))
        } else {
            None
        };
        match kind {
            Some(k) => {
                if !nd.is_empty() {
                    out.push(Sna::Nondup(std::mem::take(&mut nd)));
                }
                out.push(k);
                i += n;
            }
            None => {
                nd.push(c);
                if nd.len() == 63 {
                    out.push(Sna::Nondup(std::mem::take(&mut nd)));
                }
                i += 1;
            }
        }
    }
    if !nd.is_empty() {
        out.push(Sna::Nondup(nd));
    }
    out
}

/// As many of `entries` as fit in `room` bytes, in order: a
/// nonduplicate string that does not fit is shortened to fit (when two bytes or more are
/// left), a prime or duplicate string is placed only whole.  The bytes and the characters they
/// stand for.
fn sna_place(entries: &[Sna], room: usize) -> (Vec<u8>, usize) {
    let (mut out, mut chars) = (Vec::new(), 0);
    for e in entries {
        let b = e.bytes();
        if out.len() + b.len() <= room {
            out.extend_from_slice(&b);
            chars += e.chars();
            continue;
        }
        let left = room - out.len();
        if let Sna::Nondup(v) = e {
            if left >= 2 {
                out.push((left - 1) as u8);
                out.extend_from_slice(&v[..left - 1]);
                chars += left - 1;
            }
        }
        break;
    }
    (out, chars)
}

// ---------------------------------------------------------------------- CVTCS

/// The CVTCS controls operand (15 bytes):
///   +0  receiver offset (2)   +2  source offset (2)   +4  modifier   +5  source record length
///   +6  data field length (2) +8  gap offset (2)      +10 gap length (2)
///   +12 record separator (RS) +13 prime compression character
///   +14 unconverted source record bytes.
/// Modifier: bit 0 compression; bits 1-2 00 string processing, 01 reserved, 10 record
/// processing, 11 record processing with data transparency; bit 3 record spanning (bit 1 = 1);
/// bits 4-7 zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CvtcsCtl {
    pub rcv_off: usize,
    pub src_off: usize,
    pub modifier: u8,
    pub rec_len: u8,
    pub field: u16,
    pub gap_off: u16,
    pub gap_len: u16,
    pub rs: u8,
    pub prime: u8,
    pub unconv: u8,
}

impl CvtcsCtl {
    pub(crate) fn parse(c: &[u8]) -> Self {
        let h = |i: usize| u16::from_be_bytes([c[i], c[i + 1]]);
        CvtcsCtl {
            rcv_off: h(0) as usize,
            src_off: h(2) as usize,
            modifier: c[4],
            rec_len: c[5],
            field: h(6),
            gap_off: h(8),
            gap_len: h(10),
            rs: c[12],
            prime: c[13],
            unconv: c[14],
        }
    }
    pub(crate) fn bytes(&self) -> [u8; 15] {
        let mut b = [0u8; 15];
        b[0..2].copy_from_slice(&(self.rcv_off as u16).to_be_bytes());
        b[2..4].copy_from_slice(&(self.src_off as u16).to_be_bytes());
        b[4] = self.modifier;
        b[5] = self.rec_len;
        b[6..8].copy_from_slice(&self.field.to_be_bytes());
        b[8..10].copy_from_slice(&self.gap_off.to_be_bytes());
        b[10..12].copy_from_slice(&self.gap_len.to_be_bytes());
        b[12] = self.rs;
        b[13] = self.prime;
        b[14] = self.unconv;
        b
    }
}

/// The offsets checks the three conversions share: an offset beyond the end of
/// its operand.  A receiver offset equal to the receiver's length is one too (the
/// receiver full at a source-exhausted end makes the next invocation's exception).
fn offsets(name: &str, rcv_off: usize, rcv: usize, src_off: usize, src: usize) -> Result<(), ConvStop> {
    if rcv == 0 || src == 0 {
        return Err(Spec(format!("{name}: R(14) or R(15) is 0")));
    }
    if rcv_off >= rcv || src_off > src {
        return Err(Spec(format!("{name}: offset beyond the operand (receiver {rcv_off:04X}/{rcv:04X}, source {src_off:04X}/{src:04X})")));
    }
    Ok(())
}

/// CVTCS on byte slices: `src` the whole source, `rcv` the whole receiver (written from the
/// receiver offset on).  Returns the condition code with `ctl` updated.
pub(crate) fn cvtcs(ctl: &mut CvtcsCtl, src: &[u8], rcv: &mut [u8]) -> Result<u8, ConvStop> {
    let m = ctl.modifier;
    let compress = m & 0x80 != 0;
    let mode = m >> 5 & 3;
    let span = m & 0x10 != 0;
    // The specification checks.
    if rcv.is_empty() || src.is_empty() {
        return Err(Spec("CVTCS: R(14) or R(15) is 0".into()));
    }
    if m & 0x0F != 0 || mode == 1 || span && mode & 2 == 0 {
        return Err(Spec(format!("CVTCS: invalid algorithm modifier {m:02X}")));
    }
    let record = mode != 0;
    if record && ctl.rec_len == 0 {
        return Err(Spec("CVTCS: source record length 0 in record processing".into()));
    }
    // The unconverted count is input only with record spanning.
    if span && ctl.unconv > ctl.rec_len {
        return Err(Spec(format!("CVTCS: unconverted record bytes {} > record length {}", ctl.unconv, ctl.rec_len)));
    }
    offsets("CVTCS", ctl.rcv_off, rcv.len(), ctl.src_off, src.len())?;

    let f = Fields { src, field: ctl.field as usize, gap: ctl.gap_len as usize };
    let mut cur = Cursor { pos: ctl.src_off, left: ctl.gap_off as usize };
    let mut rcv_off = ctl.rcv_off;
    let cc = if !record {
        // String processing: the whole source compressed, always.
        let mut chars = Vec::new();
        let mut t = cur;
        while let Some(b) = f.next(&mut t) {
            chars.push(b);
        }
        let entries = sna_compress(&chars, ctl.prime, 0);
        let (out, k) = sna_place(&entries, rcv.len() - rcv_off);
        rcv[rcv_off..rcv_off + out.len()].copy_from_slice(&out);
        rcv_off += out.len();
        cur = f.skip(cur, k);
        if k == chars.len() {
            0
        } else {
            1
        }
    } else {
        let trn = mode == 3;
        let mut unconv = if span { ctl.unconv as usize } else { 0 };
        let cc = loop {
            // A partly converted record (spanning) is finished first, without its RS; then
            // full records.  The end of the source is checked at the start of each: no partial
            // source record is converted.
            let first = unconv == 0;
            let want = if first { ctl.rec_len as usize } else { unconv };
            let start = cur;
            let Some(data) = f.take(&mut cur, want) else {
                break 0;
            };
            // The record built: RS (a record's first part), the TRN control (35, count) when
            // transparent, the data with its trailing blanks truncated.  A
            // null record is its RS alone; without transparency the RS is truncated with the
            // blanks (an RS of 40 goes with them).
            let rs: &[u8] = if first { std::slice::from_ref(&ctl.rs) } else { &[] };
            let d = trim_blanks(&data);
            let has_trn = trn && !d.is_empty();
            let (v, lead) = if has_trn {
                ([rs, &[0x35, d.len() as u8], d].concat(), rs.len() + 2)
            } else if trn {
                (rs.to_vec(), rs.len())
            } else {
                (trim_blanks(&[rs, &data[..]].concat()).to_vec(), rs.len())
            };
            let entries = if compress { sna_compress(&v, ctl.prime, if has_trn { lead } else { 0 }) } else { Vec::new() };
            let full: Vec<u8> = if compress { entries.iter().flat_map(Sna::bytes).collect() } else { v.clone() };
            let room = rcv.len() - rcv_off;
            if full.len() <= room {
                rcv[rcv_off..rcv_off + full.len()].copy_from_slice(&full);
                rcv_off += full.len();
                unconv = 0;
                continue;
            }
            if !span {
                // The controls describe the last whole record.
                cur = start;
                break 1;
            }
            // Record spanning: as much of the record as fits, the TRN count describing only the
            // transparent data placed.
            let (mut out, k) = if compress {
                if has_trn && first && room <= 5 {
                    // 2-5 bytes left: the nonduplicate string describes the RS alone.
                    (if room >= 2 { vec![0x01, ctl.rs] } else { Vec::new() }, 0)
                } else {
                    let (out, p) = sna_place(&entries, room);
                    let k = p.saturating_sub(lead);
                    if has_trn && k == 0 && !first {
                        // A continuation with no room for any transparent data byte: nothing placed.
                        (Vec::new(), 0)
                    } else {
                        (out, k)
                    }
                }
            } else if has_trn {
                if room > lead {
                    (v[..room].to_vec(), room - lead)
                } else if first && room > 0 {
                    // 1 to 3 bytes left: the RS alone.
                    (rs.to_vec(), 0)
                } else {
                    // A continuation without room for the TRN control and a data byte: nothing placed.
                    (Vec::new(), 0)
                }
            } else {
                (v[..room].to_vec(), room.saturating_sub(lead))
            };
            if has_trn && k > 0 {
                // The TRN count: after the SCB (compressed), the RS (a first part) and the 35.
                let at = compress as usize + rs.len() + 1;
                out[at] = k as u8;
            }
            if !out.is_empty() {
                rcv[rcv_off..rcv_off + out.len()].copy_from_slice(&out);
                rcv_off += out.len();
                cur = f.skip(start, k);
                unconv = want - k;
            } else {
                cur = start;
            }
            break 1;
        };
        if span {
            ctl.unconv = unconv as u8;
        }
        cc
    };
    ctl.rcv_off = rcv_off;
    ctl.src_off = cur.pos;
    if ctl.field != 0 {
        ctl.gap_off = cur.left as u16;
    }
    Ok(cc)
}

// ---------------------------------------------------------------------- MRJE
//
// A record is a record control byte, a subrecord control byte, then
// string control bytes (SCBs) ending in the end-of-record SCB 00.  An SCB other than 00 has bit
// 0 set; bit 1 = 0 a compressed string, bit 2 = 0 blanks (40) deleted, 1 a nonblank specimen
// follows, bits 3-7 the count; bit 1 = 1 bits 2-7 the count of the uncompressed bytes that
// follow.  Trailing blanks are left to the end-of-record SCB.

/// The MRJE string control bytes of one record (the end-of-record SCB included).  `full`:
/// blank strings of 2 or more and identical strings of 3 or more are compressed (counts up to
/// 31, a longer run split); else all before the trailing blanks is one unidentical string
/// (pieces of up to 63).  An all-blank record is one uncompressed blank, then 00.
fn mrje_record(data: &[u8], full: bool) -> Vec<u8> {
    let body = trim_blanks(data);
    if body.is_empty() {
        return vec![0xC1, BLANK, 0x00];
    }
    let mut out = Vec::new();
    let mut nd: Vec<u8> = Vec::new();
    let flush = |out: &mut Vec<u8>, nd: &mut Vec<u8>| {
        if !nd.is_empty() {
            out.push(0xC0 | nd.len() as u8);
            out.append(nd);
        }
    };
    let mut i = 0;
    while i < body.len() {
        let n = if full { run(body, i, 31) } else { 1 };
        let c = body[i];
        if full && c == BLANK && n >= 2 {
            flush(&mut out, &mut nd);
            out.push(0x80 | n as u8);
            i += n;
        } else if full && c != BLANK && n >= 3 {
            flush(&mut out, &mut nd);
            out.extend_from_slice(&[0xA0 | n as u8, c]);
            i += n;
        } else {
            nd.push(c);
            if nd.len() == 63 {
                flush(&mut out, &mut nd);
            }
            i += 1;
        }
    }
    flush(&mut out, &mut nd);
    out.push(0x00);
    out
}

/// The CVTCM controls operand (13 bytes): +0 receiver offset (2), +2 source
/// offset (2), +4 modifier (00 full compression, 01 trailing-blank truncation only), +5 source
/// record length, +6 data field length (2), +8 gap offset (2), +10 gap length (2), +12 the
/// record control byte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CvtcmCtl {
    pub rcv_off: usize,
    pub src_off: usize,
    pub modifier: u8,
    pub rec_len: u8,
    pub field: u16,
    pub gap_off: u16,
    pub gap_len: u16,
    pub rcb: u8,
}

impl CvtcmCtl {
    pub(crate) fn parse(c: &[u8]) -> Self {
        let h = |i: usize| u16::from_be_bytes([c[i], c[i + 1]]);
        CvtcmCtl {
            rcv_off: h(0) as usize,
            src_off: h(2) as usize,
            modifier: c[4],
            rec_len: c[5],
            field: h(6),
            gap_off: h(8),
            gap_len: h(10),
            rcb: c[12],
        }
    }
    pub(crate) fn bytes(&self) -> [u8; 13] {
        let mut b = [0u8; 13];
        b[0..2].copy_from_slice(&(self.rcv_off as u16).to_be_bytes());
        b[2..4].copy_from_slice(&(self.src_off as u16).to_be_bytes());
        b[4] = self.modifier;
        b[5] = self.rec_len;
        b[6..8].copy_from_slice(&self.field.to_be_bytes());
        b[8..10].copy_from_slice(&self.gap_off.to_be_bytes());
        b[10..12].copy_from_slice(&self.gap_len.to_be_bytes());
        b[12] = self.rcb;
        b
    }
}

/// CVTCM on byte slices: whole source records, each the record control
/// byte, subrecord control byte 80 and its SCBs, until the source holds no whole record (CC 0)
/// or the next converted record does not fit (CC 1).
pub(crate) fn cvtcm(ctl: &mut CvtcmCtl, src: &[u8], rcv: &mut [u8]) -> Result<u8, ConvStop> {
    if rcv.is_empty() || src.is_empty() {
        return Err(Spec("CVTCM: R(14) or R(15) is 0".into()));
    }
    if ctl.modifier > 1 {
        return Err(Spec(format!("CVTCM: invalid algorithm modifier {:02X}", ctl.modifier)));
    }
    if ctl.rec_len == 0 {
        return Err(Spec("CVTCM: source record length 0".into()));
    }
    offsets("CVTCM", ctl.rcv_off, rcv.len(), ctl.src_off, src.len())?;
    let f = Fields { src, field: ctl.field as usize, gap: ctl.gap_len as usize };
    let mut cur = Cursor { pos: ctl.src_off, left: ctl.gap_off as usize };
    let mut rcv_off = ctl.rcv_off;
    let cc = loop {
        let start = cur;
        let Some(data) = f.take(&mut cur, ctl.rec_len as usize) else {
            break 0;
        };
        let out = [&[ctl.rcb, 0x80][..], &mrje_record(&data, ctl.modifier == 0)].concat();
        if out.len() > rcv.len() - rcv_off {
            cur = start;
            break 1;
        }
        rcv[rcv_off..rcv_off + out.len()].copy_from_slice(&out);
        rcv_off += out.len();
    };
    ctl.rcv_off = rcv_off;
    ctl.src_off = cur.pos;
    if ctl.field != 0 {
        ctl.gap_off = cur.left as u16;
    }
    Ok(cc)
}

/// The CVTMC controls operand (6 bytes): +0 receiver offset (2), +2 source
/// offset (2), +4 modifier (00 the subrecord control byte dropped, 01 moved into the
/// receiver), +5 the receiver record length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CvtmcCtl {
    pub rcv_off: usize,
    pub src_off: usize,
    pub modifier: u8,
    pub rec_len: u8,
}

impl CvtmcCtl {
    pub(crate) fn parse(c: &[u8]) -> Self {
        CvtmcCtl {
            rcv_off: u16::from_be_bytes([c[0], c[1]]) as usize,
            src_off: u16::from_be_bytes([c[2], c[3]]) as usize,
            modifier: c[4],
            rec_len: c[5],
        }
    }
    pub(crate) fn bytes(&self) -> [u8; 6] {
        let (r, s) = ((self.rcv_off as u16).to_be_bytes(), (self.src_off as u16).to_be_bytes());
        [r[0], r[1], s[0], s[1], self.modifier, self.rec_len]
    }
}

/// CVTMC on byte slices: each source record expanded and padded with
/// blanks to the record length, until the source ends (CC 0: a record the source does not hold
/// to its end-of-record SCB is not converted) or the next record does not fit (CC 1).
pub(crate) fn cvtmc(ctl: &mut CvtmcCtl, src: &[u8], rcv: &mut [u8]) -> Result<u8, ConvStop> {
    if rcv.is_empty() || src.is_empty() {
        return Err(Spec("CVTMC: R(14) or R(15) is 0".into()));
    }
    if ctl.modifier > 1 {
        return Err(Spec(format!("CVTMC: invalid algorithm modifier {:02X}", ctl.modifier)));
    }
    if ctl.rec_len == 0 {
        return Err(Spec("CVTMC: result record length 0".into()));
    }
    offsets("CVTMC", ctl.rcv_off, rcv.len(), ctl.src_off, src.len())?;
    let len = ctl.rec_len as usize;
    let (mut pos, mut rcv_off) = (ctl.src_off, ctl.rcv_off);
    let cc = 'run: loop {
        // The record control byte is ignored, the subrecord control byte kept for modifier 01.
        let Some(&srcb) = src.get(pos + 1) else {
            break 0;
        };
        let mut out: Vec<u8> = Vec::new();
        let mut p = pos + 2;
        loop {
            let Some(&scb) = src.get(p) else {
                break 'run 0;
            };
            let at = p;
            p += 1;
            if scb == 0 {
                break;
            }
            if scb & 0x80 == 0 {
                // An SCB with bit 0 = 0 other than the end-of-record 00 has no defined meaning.
                return Err(Check(format!("CVTMC: SCB {scb:02X} at source offset {at:04X} (undefined)")));
            }
            if scb & 0x40 != 0 {
                let n = (scb & 0x3F) as usize;
                if n == 0 {
                    return Err(Conv(format!("SCB {scb:02X} at source offset {at:04X} has count 0")));
                }
                let Some(s) = src.get(p..p + n) else {
                    break 'run 0;
                };
                out.extend_from_slice(s);
                p += n;
            } else {
                let n = (scb & 0x1F) as usize;
                if n == 0 {
                    return Err(Conv(format!("SCB {scb:02X} at source offset {at:04X} has count 0")));
                }
                let c = if scb & 0x20 != 0 {
                    let Some(&c) = src.get(p) else {
                        break 'run 0;
                    };
                    p += 1;
                    c
                } else {
                    BLANK
                };
                out.extend(std::iter::repeat(c).take(n));
            }
            if out.len() > len {
                return Err(Length(format!("CVTMC: the record at source offset {pos:04X} is longer than {len}")));
            }
        }
        out.resize(len, BLANK);
        if ctl.modifier == 1 {
            // Inferred: the moved subrecord control byte precedes the record's characters.
            out.insert(0, srcb);
        }
        if out.len() > rcv.len() - rcv_off {
            break 1;
        }
        rcv[rcv_off..rcv_off + out.len()].copy_from_slice(&out);
        rcv_off += out.len();
        pos = p;
    };
    ctl.rcv_off = rcv_off;
    ctl.src_off = pos;
    Ok(cc)
}

#[cfg(test)]
mod tests {
    use super::super::character::{cvtsc, CvtscCtl};
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len() / 2).map(|k| u8::from_str_radix(&s[2 * k..2 * k + 2], 16).unwrap()).collect()
    }

    /// A pseudo-random byte string with runs, from a small alphabet (blanks, a prime character,
    /// a few others) so every compression kind occurs.
    fn sample(seed: u32, n: usize) -> Vec<u8> {
        let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
        let mut v = Vec::with_capacity(n);
        while v.len() < n {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let c = [0x40u8, 0x00, 0xC1, 0xC2, 0xF0, 0x15][(x % 6) as usize];
            let r = 1 + (x >> 8) as usize % if x & 0x80 != 0 { 80 } else { 3 };
            v.extend(std::iter::repeat(c).take(r.min(n - v.len())));
        }
        v
    }

    fn cvtcs_ctl(modifier: u8, rec_len: u8, rs: u8, prime: u8) -> CvtcsCtl {
        let mut c = [0u8; 15];
        c[4] = modifier;
        c[5] = rec_len;
        c[12] = rs;
        c[13] = prime;
        CvtcsCtl::parse(&c)
    }

    /// Record processing with compression and spanning, 2-byte data fields between 2-byte
    /// gaps, a partial record of 2 bytes pending.
    /// Controls 0000 0000 D0 03 0002 0001 0002 11 AC 02, source AC 5454 ACF1 5454 F1F1,
    /// R(14) 5, R(15) 9; after: receiver 82 0111 C3F1, controls 0005 0009 D0 03 0002 0000
    /// 0002 11 AC 00, CC 0.
    #[test]
    fn cvtcs_record_spanning_with_gaps() {
        let mut c = CvtcsCtl::parse(&hex("0000 0000 D0 03 0002 0001 0002 11 AC 02"));
        let mut rcv = [0xEEu8; 5];
        assert_eq!(cvtcs(&mut c, &hex("AC 5454 ACF1 5454 F1F1"), &mut rcv), Ok(0));
        assert_eq!(rcv.to_vec(), hex("82 0111 C3F1"));
        assert_eq!(c.bytes().to_vec(), hex("0005 0009 D0 03 0002 0000 0002 11 AC 00"));
    }

    /// String processing: each compression kind; runs over 63 split; a short run of the prime
    /// character or two duplicates stay nonduplicate.
    #[test]
    fn cvtcs_string_compression() {
        let mut c = cvtcs_ctl(0x80, 0, 0, 0x40);
        let src = [&[0xC1, 0x40, 0xC2, 0xC2][..], &[0x40; 5], &[0xF0; 3], &[0xF1; 70]].concat();
        let mut rcv = [0xEEu8; 32];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(0));
        let want = hex("04 C140C2C2 85 C3F0 FFF1 C7F1");
        assert_eq!(&rcv[..want.len()], &want[..]);
        assert_eq!((c.rcv_off, c.src_off), (want.len(), src.len()));
        // modifier 00 in string processing compresses too (compression is always performed)
        let mut c0 = cvtcs_ctl(0x00, 0, 0, 0x40);
        let mut rcv0 = [0xEEu8; 32];
        assert_eq!(cvtcs(&mut c0, &src, &mut rcv0), Ok(0));
        assert_eq!(rcv0, rcv);
    }

    /// Receiver overrun in string processing: a nonduplicate string is cut to fit, a duplicate
    /// string is placed only whole (at most one byte left over); the next invocation goes on.
    #[test]
    fn cvtcs_string_overrun_and_resume() {
        let src = hex("C1C2C3C4 F0F0F0F0 C5");
        // 3 bytes: the nondup string cut to 2 characters
        let mut c = cvtcs_ctl(0x80, 0, 0, 0x40);
        let mut rcv = [0xEEu8; 3];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(1));
        assert_eq!((rcv.to_vec(), c.rcv_off, c.src_off), (hex("02C1C2"), 3, 2));
        // 6 bytes: the nondup whole (5), the duplicate (2) does not fit: one byte left
        let mut c = cvtcs_ctl(0x80, 0, 0, 0x40);
        let mut rcv = [0xEEu8; 9];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv[..6]), Ok(1));
        assert_eq!((c.rcv_off, c.src_off), (5, 4));
        // ... a larger receiver then takes the rest
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(0));
        assert_eq!(rcv.to_vec(), hex("04C1C2C3C4 C4F0 01C5"));
        assert_eq!((c.rcv_off, c.src_off), (9, 9));
        // the receiver exactly full as the source ends: source exhausted
        let mut c = cvtcs_ctl(0x80, 0, 0, 0x40);
        assert_eq!(cvtcs(&mut c, &hex("4040"), &mut [0u8; 1]), Ok(0));
    }

    /// CVTCS's string output is what CVTSC's string decompression reads back.
    #[test]
    fn cvtcs_string_round_trips_through_cvtsc() {
        for seed in 0..40 {
            let src = sample(seed, 1 + seed as usize * 13);
            let prime = [0x40, 0x00][seed as usize % 2];
            let mut c = cvtcs_ctl(0x80, 0, 0, prime);
            let mut sna = vec![0u8; src.len() + src.len() / 63 + 2];
            assert_eq!(cvtcs(&mut c, &src, &mut sna), Ok(0));
            let mut back = vec![0u8; src.len()];
            let mut d = CvtscCtl::parse(&[0, 0, 0, 0, 0x80, 0, 0, prime, 0, 0, 0, 0, 0, 0]);
            assert_eq!(cvtsc(&mut d, &sna[..c.rcv_off], &mut back, &[0; 64]), Ok(0));
            assert_eq!(back, src, "seed {seed}");
        }
    }

    /// Record processing: the RS, trailing blanks truncated, a null record its RS alone, an RS
    /// of 40 truncated away with a blank record; no spanning: a record that does not fit is
    /// left for the next invocation.
    #[test]
    fn cvtcs_record_truncation() {
        let src = hex("C1C24040 40404040 C3C4C540");
        let mut c = cvtcs_ctl(0x40, 4, 0x1E, 0);
        let mut rcv = [0xEEu8; 16];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(0));
        assert_eq!(&rcv[..8], &hex("1EC1C2 1E 1EC3C4C5")[..]);
        assert_eq!((c.rcv_off, c.src_off), (8, 12));
        let mut c = cvtcs_ctl(0x40, 4, 0x40, 0);
        let mut rcv = [0xEEu8; 16];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(0));
        assert_eq!(&rcv[..7], &hex("40C1C2 40C3C4C5")[..]);
        // not enough room for the third record: CC 1, the controls after the second
        let mut c = cvtcs_ctl(0x40, 4, 0x1E, 0);
        let mut rcv = [0xEEu8; 6];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(1));
        assert_eq!((c.rcv_off, c.src_off), (4, 8));
        // a partial last source record is not converted
        let mut c = cvtcs_ctl(0x40, 4, 0x1E, 0);
        assert_eq!(cvtcs(&mut c, &src[..10], &mut [0u8; 16]), Ok(0));
        assert_eq!((c.rcv_off, c.src_off), (4, 8));
    }

    /// Record processing round trip: CVTCS (compressed, RS) then CVTSC (decompressed, RS
    /// moved, blank padding) gives back RS + record for every record.
    #[test]
    fn cvtcs_records_round_trip_through_cvtsc() {
        for seed in 0..30 {
            let rec = 1 + seed as usize % 40;
            let src: Vec<u8> = sample(seed, rec * 7).into_iter().map(|b| if b < 0x40 { 0xC9 } else { b }).collect();
            let mut c = cvtcs_ctl(0xC0, rec as u8, 0x15, 0x40);
            let mut sna = vec![0u8; src.len() * 2 + 16];
            assert_eq!(cvtcs(&mut c, &src, &mut sna), Ok(0), "seed {seed}");
            let mut back = vec![0u8; src.len() + 7];
            let mut d = CvtscCtl::parse(&[0, 0, 0, 0, 0xC8, rec as u8, 0x15, 0x40, 0, 0, 0, 0, 0, 0]);
            assert_eq!(cvtsc(&mut d, &sna[..c.rcv_off], &mut back, &[0; 64]), Ok(0));
            // the last record is padded only up to the next RS: complete it
            let mut want = Vec::new();
            for r in src.chunks(rec) {
                want.push(0x15);
                want.extend_from_slice(r);
            }
            let got = &back[..d.rcv_off];
            assert_eq!(got, &want[..got.len()], "seed {seed}");
            assert!(want[got.len()..].iter().all(|&b| b == 0x40), "seed {seed}");
        }
    }

    /// Data transparency: RS 35 count data, a null record without TRN control; with
    /// compression the TRN control is in a nonduplicate string; CVTSC reads it back.
    #[test]
    fn cvtcs_transparency() {
        let src = hex("15C1 4040 4040 4040 F0F0");
        let mut c = cvtcs_ctl(0x60, 2, 0x1E, 0x40);
        let mut rcv = [0xEEu8; 16];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(0));
        assert_eq!(&rcv[..13], &hex("1E3502 15C1 1E 1E 1E 1E3502F0F0")[..]);
        let src = hex("F0F0F0F0 F0404040");
        let mut c = cvtcs_ctl(0xE0, 8, 0x1E, 0x40);
        let mut rcv = [0xEEu8; 16];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(0));
        assert_eq!(&rcv[..6], &hex("031E3505 C5F0")[..]);
        let mut back = [0xEEu8; 16];
        let mut d = CvtscCtl::parse(&[0, 0, 0, 0, 0xF8, 8, 0x1E, 0x40, 0, 0, 0, 0, 0, 0]);
        assert_eq!(cvtsc(&mut d, &rcv[..6], &mut back, &[0; 64]), Ok(0));
        assert_eq!(&back[..6], &hex("1EF0F0F0F0F0")[..]);
    }

    /// Record spanning: as much of a record as fits, the unconverted count; the rest goes on
    /// without an RS; with transparency the TRN count describes only the data placed and the
    /// rest gets its own TRN control.
    #[test]
    fn cvtcs_spanning() {
        let src = hex("C1C2C3C4C5C6");
        let mut c = cvtcs_ctl(0x50, 6, 0x1E, 0);
        let mut rcv = [0xEEu8; 4];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(1));
        assert_eq!((rcv.to_vec(), c.rcv_off, c.src_off, c.unconv), (hex("1EC1C2C3"), 4, 3, 3));
        let (mut c2, mut rcv2) = (c.clone(), [0xEEu8; 8]);
        c2.rcv_off = 0;
        assert_eq!(cvtcs(&mut c2, &src, &mut rcv2), Ok(0));
        assert_eq!((&rcv2[..3], c2.src_off, c2.unconv), (&hex("C4C5C6")[..], 6, 0));
        // transparent: 1E 35 02 C1C2 (TRN count 2 of 6), then 35 04 C3..C6
        let mut c = cvtcs_ctl(0x70, 6, 0x1E, 0);
        let mut rcv = [0xEEu8; 5];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(1));
        assert_eq!((rcv.to_vec(), c.src_off, c.unconv), (hex("1E3502C1C2"), 2, 4));
        let (mut c2, mut rcv2) = (c.clone(), [0xEEu8; 8]);
        c2.rcv_off = 0;
        assert_eq!(cvtcs(&mut c2, &src, &mut rcv2), Ok(0));
        assert_eq!(&rcv2[..6], &hex("3504C3C4C5C6")[..]);
        // transparent, 1-3 bytes left: the RS alone
        let mut c = cvtcs_ctl(0x70, 6, 0x1E, 0);
        let mut rcv = [0xEEu8; 3];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(1));
        assert_eq!((c.rcv_off, rcv[0], c.src_off, c.unconv), (1, 0x1E, 0, 6));
        // compressed and transparent, 2-5 bytes left: a nondup string of the RS alone
        let mut c = cvtcs_ctl(0xF0, 6, 0x1E, 0);
        let mut rcv = [0xEEu8; 5];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(1));
        assert_eq!((c.rcv_off, &rcv[..2], c.unconv), (2, &hex("011E")[..], 6));
        // compressed and transparent, room for some: the TRN count adjusted
        let mut c = cvtcs_ctl(0xF0, 6, 0x1E, 0);
        let mut rcv = [0xEEu8; 7];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(1));
        assert_eq!((rcv.to_vec(), c.src_off, c.unconv), (hex("061E3503C1C2C3"), 3, 3));
    }

    /// Record spanning with transparency, no compression: a record that fills the receiver
    /// exactly, then a record with no room left at all: nothing placed for it, CC 1.
    #[test]
    fn cvtcs_spanning_transparent_with_the_receiver_full() {
        let src = hex("C1C2 C3C4");
        let mut c = cvtcs_ctl(0x70, 2, 0x1E, 0);
        let mut rcv = [0xEEu8; 5];
        assert_eq!(cvtcs(&mut c, &src, &mut rcv), Ok(1));
        assert_eq!((rcv.to_vec(), c.rcv_off, c.src_off, c.unconv), (hex("1E3502C1C2"), 5, 2, 0));
    }

    /// The specification exceptions, all found before anything is stored.
    #[test]
    fn cvtcs_specification() {
        let spec = |c: &mut CvtcsCtl, src: &[u8], rl: usize| matches!(cvtcs(c, src, &mut vec![0; rl]), Err(Spec(_)));
        assert!(spec(&mut cvtcs_ctl(0x80, 0, 0, 0), &[1], 0)); // R(14) = 0
        assert!(spec(&mut cvtcs_ctl(0x80, 0, 0, 0), &[], 4)); // R(15) = 0
        assert!(spec(&mut cvtcs_ctl(0xA0, 4, 0, 0), &[1], 4)); // bits 1-2 = 01
        assert!(spec(&mut cvtcs_ctl(0x90, 4, 0, 0), &[1], 4)); // spanning in string processing
        assert!(spec(&mut cvtcs_ctl(0x88, 4, 0, 0), &[1], 4)); // bits 4-7
        assert!(spec(&mut cvtcs_ctl(0x40, 0, 0, 0), &[1], 4)); // record length 0
        let mut c = cvtcs_ctl(0x50, 2, 0, 0);
        c.unconv = 3;
        assert!(spec(&mut c, &[1], 4)); // unconverted > record length (spanning)
        let mut c = cvtcs_ctl(0x40, 2, 0, 0);
        c.unconv = 3;
        assert_eq!(cvtcs(&mut c, &[1, 2], &mut [0; 4]), Ok(0), "not input without spanning");
        let mut c = cvtcs_ctl(0x80, 0, 0, 0);
        c.rcv_off = 4;
        assert!(spec(&mut c, &[1], 4)); // receiver offset = its length
        let mut c = cvtcs_ctl(0x80, 0, 0, 0);
        c.src_off = 2;
        assert!(spec(&mut c, &[1], 4)); // source offset beyond the source
    }

    fn cvtcm_ctl(modifier: u8, rec_len: u8, rcb: u8) -> CvtcmCtl {
        let mut c = [0u8; 13];
        c[4] = modifier;
        c[5] = rec_len;
        c[12] = rcb;
        CvtcmCtl::parse(&c)
    }

    /// Two 16-byte records, full compression, RCB F0; receiver F080 A611 C7E3C5E2E3E3C5E2 A3E3 00 F080 82 A822 00, offsets 0015 and 0020, CC 0.
    #[test]
    fn cvtcm_two_records_full_compression() {
        let src = hex("111111111111 E3C5E2E3E3C5E2E3E3E3 4040 2222222222222222 404040404040");
        let mut c = CvtcmCtl::parse(&hex("0000 0000 00 10 0000 0000 0000 F0"));
        let mut rcv = [0xEEu8; 0x20];
        assert_eq!(cvtcm(&mut c, &src, &mut rcv), Ok(0));
        assert_eq!(&rcv[..0x15], &hex("F080 A611 C7E3C5E2E3E3C5E2 A3E3 00 F080 82 A822 00")[..]);
        assert_eq!((c.rcv_off, c.src_off), (0x15, 0x20));
    }

    /// Truncation only: everything before the trailing blanks one unidentical string (pieces
    /// of up to 63); a blank record is one blank then end of record; overrun and gaps.
    #[test]
    fn cvtcm_truncation_blank_records_overrun_gaps() {
        let mut c = cvtcm_ctl(1, 4, 0xF1);
        let mut rcv = [0xEEu8; 32];
        assert_eq!(cvtcm(&mut c, &hex("C1C1C140 40404040"), &mut rcv), Ok(0));
        assert_eq!(&rcv[..12], &hex("F180 C3C1C1C1 00 F180 C140 00")[..]);
        let long = [0xC1u8; 70];
        let mut c = cvtcm_ctl(1, 70, 0xF1);
        assert_eq!(cvtcm(&mut c, &long, &mut [0u8; 80]), Ok(0));
        assert_eq!(c.rcv_off, 2 + 64 + 8 + 1);
        // a record that does not fit: CC 1, the controls after the last whole record
        let mut c = cvtcm_ctl(0, 4, 0xF1);
        assert_eq!(cvtcm(&mut c, &hex("C1C2C3C4 C5C6C7C8"), &mut [0u8; 10]), Ok(1));
        assert_eq!((c.rcv_off, c.src_off), (8, 4));
        // 2-byte data fields between 1-byte gaps
        let mut c = cvtcm_ctl(0, 3, 0xF1);
        c.field = 2;
        c.gap_off = 2;
        c.gap_len = 1;
        let mut rcv = [0xEEu8; 16];
        assert_eq!(cvtcm(&mut c, &hex("C1C2 FF C3C4 FF C5"), &mut rcv), Ok(0));
        assert_eq!(&rcv[..7], &hex("F180 C3C1C2C3 00")[..]);
        assert_eq!((c.src_off, c.gap_off), (4, 1));
    }

    fn cvtmc_ctl(modifier: u8, rec_len: u8) -> CvtmcCtl {
        CvtmcCtl::parse(&[0, 0, 0, 0, modifier, rec_len])
    }

    /// Two MRJE records, record length 16: the records expanded and the second padded with blanks; offsets 0020 and 0014, CC 0.
    #[test]
    fn cvtmc_two_records() {
        let src = hex("F080 A811 C8E3C5E2E3E3C5E2E3 00 FF80 84 A822 00");
        let mut c = cvtmc_ctl(0, 0x10);
        let mut rcv = [0xEEu8; 0x20];
        assert_eq!(cvtmc(&mut c, &src, &mut rcv), Ok(0));
        let want = hex("1111111111111111 E3C5E2E3E3C5E2E3 40404040 2222222222222222 40404040");
        assert_eq!(rcv.to_vec(), want);
        assert_eq!(c.bytes().to_vec(), hex("0020 0014 00 10"));
        // modifier 01: the subrecord control byte moved in front of each record
        let mut c = cvtmc_ctl(1, 0x10);
        let mut rcv = [0xEEu8; 0x22];
        assert_eq!(cvtmc(&mut c, &src, &mut rcv), Ok(0));
        assert_eq!((rcv[0], rcv[0x11], c.rcv_off), (0x80, 0x80, 0x22));
    }

    /// CVTCM then CVTMC gives the source records back.
    #[test]
    fn mrje_round_trip() {
        for seed in 0..40 {
            let rec = 1 + seed as usize * 3 % 120;
            let src = sample(seed, rec * 5);
            for m in [0, 1] {
                let mut c = cvtcm_ctl(m, rec as u8, 0xF0);
                let mut mrje = vec![0u8; src.len() * 2 + 32];
                assert_eq!(cvtcm(&mut c, &src, &mut mrje), Ok(0));
                let mut d = cvtmc_ctl(0, rec as u8);
                let mut back = vec![0u8; src.len()];
                assert_eq!(cvtmc(&mut d, &mrje[..c.rcv_off], &mut back), Ok(0), "seed {seed}");
                assert_eq!(back, src, "seed {seed} modifier {m}");
            }
        }
    }

    /// CVTMC's ends and exceptions: a record the source does not hold to its end is not
    /// converted; overrun; count 0 (conversion); a record longer than the record length
    /// (length conformance); an SCB with bit 0 = 0 other than 00 stops; the specification
    /// checks.
    #[test]
    fn cvtmc_ends_and_exceptions() {
        let mut c = cvtmc_ctl(0, 4);
        let mut rcv = [0xEEu8; 16];
        assert_eq!(cvtmc(&mut c, &hex("F080 C2C1C2 00 F080 C3C1"), &mut rcv), Ok(0));
        assert_eq!((c.rcv_off, c.src_off), (4, 6));
        let mut c = cvtmc_ctl(0, 4);
        assert_eq!(cvtmc(&mut c, &hex("F080 C2C1C2 00 F080 00"), &mut [0u8; 6]), Ok(1));
        assert_eq!((c.rcv_off, c.src_off), (4, 6));
        for scb in [0x80u8, 0xA0, 0xC0] {
            assert!(matches!(cvtmc(&mut cvtmc_ctl(0, 4), &[0xF0, 0x80, scb, 0xC1, 0], &mut [0; 8]), Err(Conv(_))));
        }
        assert!(matches!(cvtmc(&mut cvtmc_ctl(0, 4), &hex("F080 85 00"), &mut [0; 8]), Err(Length(_))));
        assert!(matches!(cvtmc(&mut cvtmc_ctl(0, 4), &hex("F080 05 00"), &mut [0; 8]), Err(Check(_))));
        let spec = |c: &mut CvtmcCtl, src: &[u8], rl: usize| matches!(cvtmc(c, src, &mut vec![0; rl]), Err(Spec(_)));
        assert!(spec(&mut cvtmc_ctl(0, 4), &[0], 0));
        assert!(spec(&mut cvtmc_ctl(0, 4), &[], 4));
        assert!(spec(&mut cvtmc_ctl(2, 4), &[0], 4));
        assert!(spec(&mut cvtmc_ctl(0, 0), &[0], 4));
        let mut c = cvtmc_ctl(0, 4);
        c.rcv_off = 4;
        assert!(spec(&mut c, &[0], 4));
    }

    #[test]
    fn cvtcm_specification() {
        let spec = |c: &mut CvtcmCtl, src: &[u8], rl: usize| matches!(cvtcm(c, src, &mut vec![0; rl]), Err(Spec(_)));
        assert!(spec(&mut cvtcm_ctl(0, 4, 0), &[0], 0));
        assert!(spec(&mut cvtcm_ctl(0, 4, 0), &[], 4));
        assert!(spec(&mut cvtcm_ctl(2, 4, 0), &[0], 4));
        assert!(spec(&mut cvtcm_ctl(0, 0, 0), &[0], 4));
        let mut c = cvtcm_ctl(0, 4, 0);
        c.src_off = 2;
        assert!(spec(&mut c, &[0], 4));
    }
}
