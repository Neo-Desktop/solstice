//! The LZ1 decompressor of the load source's compressed objects.
//!
//! A compressed object on the install medium carries a 16-byte wrapper:
//!
//! ```text
//!     +0x00  compressed length
//!     +0x04  uncompressed length
//!     +0x08  block count
//!     +0x0c  reserved
//! ```
//!
//! then that many contiguous blocks, each starting with a 12-byte block header:
//!
//! ```text
//!     +0x00  magic 0x03000080
//!     +0x04  offset to the end of the block's compressed data
//!     +0x08  uncompressed length
//!     +0x0c  bitstream
//! ```
//!
//! The bitstream is read most-significant bit first.  Each token starts with one flag bit:
//!
//! ```text
//!     0 -> literal: the next 8 bits are an output byte
//!     1 -> match:   a prefix-coded length, then a 1-bit distance selector
//!                   (1 = 7-bit distance, 0 = 11-bit distance)
//! ```
//!
//! The length's prefix code: peek 14 bits and count the leading zeros; with k leading zeros the
//! field is 2k+2 bits wide, and the field *including* its leading zeros is the value.  A length
//! of 0xff ends the stream.

use std::fmt;

pub const MAGIC: u32 = 0x0300_0080;
pub const END_OF_STREAM: u64 = 0xff;

/// A block header's length: no block is shorter.
const BLOCK_HEADER: usize = 0x0c;

/// The most memory set aside by a declared length, before anything is decoded: past it the output
/// grows as it is made.
const RESERVE_MAX: usize = 1 << 20;

/// Why a compressed object does not decode.
#[derive(Clone, Debug, PartialEq)]
pub struct Lz1Error(pub String);

impl fmt::Display for Lz1Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Lz1Error {}

/// A most-significant-bit-first reader over a byte string: (byte pointer, bit offset).
struct BitReader<'a> {
    data: &'a [u8],
    byte: usize,
    bit: u32,
}

impl BitReader<'_> {
    /// The next `width` bits (at most 57), without taking them; past the end reads as zeros.
    fn peek(&self, width: u32) -> u64 {
        let mut chunk = [0u8; 8];
        if self.byte < self.data.len() {
            let have = (self.data.len() - self.byte).min(8);
            chunk[..have].copy_from_slice(&self.data[self.byte..self.byte + have]);
        }
        (u64::from_be_bytes(chunk) << self.bit) >> (64 - width)
    }

    fn read(&mut self, width: u32) -> u64 {
        let v = self.peek(width);
        let t = self.bit + width;
        self.byte += (t >> 3) as usize;
        self.bit = t & 7;
        v
    }
}

/// One match token: (length, distance), or `None` at the end of the stream.
fn decode_string(br: &mut BitReader<'_>) -> Option<(usize, usize)> {
    let k = (br.peek(14) as u32).leading_zeros() - 18; // leading zeros inside the 14-bit peek
    let length = br.read(2 * k + 2);
    if length == END_OF_STREAM {
        return None;
    }
    let distance = if br.read(1) == 1 { br.read(7) } else { br.read(11) };
    Some((length as usize, distance as usize))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    let b = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// (magic, offset to the block's end, uncompressed length) of the block header at `off`.
fn block_header(data: &[u8], off: usize) -> Result<(usize, usize), Lz1Error> {
    match (be32(data, off), be32(data, off + 4), be32(data, off + 8)) {
        (Some(MAGIC), Some(extent), Some(ulen)) => Ok((extent as usize, ulen as usize)),
        (Some(magic), Some(_), Some(_)) => Err(Lz1Error(format!("bad block header magic {magic:#x} at {off:#x}"))),
        _ => Err(Lz1Error(format!("the block header at {off:#x} is cut short"))),
    }
}

/// Decode one block.  `off` points at its block header; at most `limit` bytes are produced.
/// Returns (bytes, declared length).  The stream ends where `data` does, however far the block
/// says it runs.
pub fn decode(data: &[u8], off: usize, limit: Option<usize>) -> Result<(Vec<u8>, usize), Lz1Error> {
    let (extent, ulen) = block_header(data, off)?;
    let want = limit.map_or(ulen, |l| l.min(ulen));
    let end = off.saturating_add(extent).min(data.len());
    let mut br = BitReader { data, byte: off + BLOCK_HEADER, bit: 0 };
    let mut out = Vec::with_capacity(want.min(RESERVE_MAX));
    while out.len() < want && br.byte < end {
        if br.read(1) == 0 {
            out.push(br.read(8) as u8);
            continue;
        }
        let Some((length, distance)) = decode_string(&mut br) else { break };
        if distance == 0 || distance > out.len() {
            return Err(Lz1Error(format!("bad distance {distance} at output offset {}", out.len())));
        }
        let n = length.min(want - out.len());
        let src = out.len() - distance;
        if n <= distance {
            out.extend_from_within(src..src + n);
        } else {
            for i in 0..n {
                out.push(out[src + i]); // byte at a time: overlapping runs expand
            }
        }
    }
    Ok((out, ulen))
}

/// Decompress a whole load-source object: wrapper, then one or more blocks.
/// Returns (data, declared uncompressed length).
pub fn decode_object(blob: &[u8]) -> Result<(Vec<u8>, usize), Lz1Error> {
    let (ulen, nblocks) = match (be32(blob, 4), be32(blob, 8), be32(blob, 12)) {
        (Some(ulen), Some(nblocks), Some(_)) => (ulen as usize, nblocks as usize),
        _ => return Err(Lz1Error("the object's wrapper is cut short".into())),
    };
    let mut out = Vec::with_capacity(ulen.min(RESERVE_MAX));
    let mut off = 0x10;
    for _ in 0..nblocks.max(1) {
        if off + BLOCK_HEADER > blob.len() {
            break;
        }
        let (extent, blk_ulen) = block_header(blob, off)?;
        if extent < BLOCK_HEADER {
            // the next block would be this one again
            return Err(Lz1Error(format!("block at {off:#x} is {extent} bytes long, less than its own header")));
        }
        let (chunk, _) = decode(blob, off, None)?;
        if chunk.len() != blk_ulen {
            return Err(Lz1Error(format!(
                "block at {off:#x} gave {} bytes, header says {blk_ulen}",
                chunk.len()
            )));
        }
        out.extend_from_slice(&chunk);
        off += extent;
    }
    Ok((out, ulen))
}

/// Decompress a CISC load: the same wrapper and blocks, but
/// the wrapper's block count is zero (V3R2's 80700801, `0004AC36 0009BA00 0 0`, 20
/// blocks of 0x8000 and one of 0x3A00), so the blocks run until the declared length is made.
pub fn decode_to_length(blob: &[u8]) -> Result<Vec<u8>, Lz1Error> {
    let ulen = be32(blob, 4).ok_or_else(|| Lz1Error("the object's wrapper is cut short".into()))? as usize;
    let mut out = Vec::with_capacity(ulen.min(RESERVE_MAX));
    let mut off = 0x10;
    while out.len() < ulen {
        let (extent, blk_ulen) = block_header(blob, off)?;
        let (chunk, _) = decode(blob, off, None)?;
        if chunk.len() != blk_ulen || extent < BLOCK_HEADER {
            return Err(Lz1Error(format!("block at {off:#x} gave {} bytes, header says {blk_ulen}", chunk.len())));
        }
        out.extend_from_slice(&chunk);
        off += extent;
    }
    if out.len() != ulen {
        return Err(Lz1Error(format!("the blocks give {} bytes, the wrapper says {ulen}", out.len())));
    }
    Ok(out)
}

/// The encoder the tests build streams with: literals only, and matches where a test asks.
#[cfg(test)]
pub(crate) mod testing {
    use super::MAGIC;

    #[derive(Default)]
    pub struct BitWriter {
        bytes: Vec<u8>,
        bits: u32,
    }

    impl BitWriter {
        pub fn put(&mut self, value: u64, width: u32) {
            for i in (0..width).rev() {
                if self.bits % 8 == 0 {
                    self.bytes.push(0);
                }
                if (value >> i) & 1 == 1 {
                    *self.bytes.last_mut().unwrap() |= 0x80 >> (self.bits % 8);
                }
                self.bits += 1;
            }
        }

        pub fn literal(&mut self, byte: u8) {
            self.put(0, 1);
            self.put(byte as u64, 8);
        }

        /// A match of `length` (2..) bytes at `distance` back.
        pub fn matched(&mut self, length: u64, distance: u64) {
            self.put(1, 1);
            self.length(length);
            if distance < 128 {
                self.put(1, 1);
                self.put(distance, 7);
            } else {
                self.put(0, 1);
                self.put(distance, 11);
            }
        }

        fn length(&mut self, length: u64) {
            // A field of 2k+2 bits whose value has exactly k leading zeros in it.
            let k = (0..7).find(|k| length < 1 << (k + 2)).expect("a length the code holds");
            self.put(length, 2 * k + 2);
        }

        pub fn end(&mut self) {
            self.put(1, 1);
            self.length(0xff);
        }

        pub fn bytes(self) -> Vec<u8> {
            self.bytes
        }
    }

    /// A block: its header, then `stream`.
    pub fn block(stream: &[u8], ulen: usize) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&MAGIC.to_be_bytes());
        b.extend_from_slice(&((12 + stream.len()) as u32).to_be_bytes());
        b.extend_from_slice(&(ulen as u32).to_be_bytes());
        b.extend_from_slice(stream);
        b
    }

    /// An object: the wrapper, then `blocks`.
    pub fn object(blocks: &[Vec<u8>], ulen: usize) -> Vec<u8> {
        let body: Vec<u8> = blocks.concat();
        let mut o = Vec::new();
        o.extend_from_slice(&(body.len() as u32).to_be_bytes());
        o.extend_from_slice(&(ulen as u32).to_be_bytes());
        o.extend_from_slice(&(blocks.len() as u32).to_be_bytes());
        o.extend_from_slice(&[0; 4]);
        o.extend_from_slice(&body);
        o
    }

    /// `data` as one block of literals, ended.
    pub fn literal_block(data: &[u8]) -> Vec<u8> {
        let mut w = BitWriter::default();
        for b in data {
            w.literal(*b);
        }
        w.end();
        block(&w.bytes(), data.len())
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn literals_come_out_as_written() {
        let blob = object(&[literal_block(b"the load source")], 15);
        assert_eq!(decode_object(&blob).unwrap(), (b"the load source".to_vec(), 15));
    }

    #[test]
    fn a_match_copies_from_the_output_and_an_overlapping_one_expands() {
        let mut w = BitWriter::default();
        for b in b"abc" {
            w.literal(*b);
        }
        w.matched(3, 3); // "abc" again
        w.matched(6, 1); // the last byte, six times
        w.matched(200, 9); // a length the widest field holds
        w.end();
        let mut want = b"abcabc".to_vec();
        want.extend_from_slice(b"cccccc");
        for _ in 0..200 {
            want.push(want[want.len() - 9]);
        }
        let blob = object(&[block(&w.bytes(), want.len())], want.len());
        assert_eq!(decode_object(&blob).unwrap().0, want);
    }

    #[test]
    fn a_far_match_uses_the_eleven_bit_distance() {
        let mut w = BitWriter::default();
        let head: Vec<u8> = (0..300u32).map(|i| (i * 7) as u8).collect();
        for b in &head {
            w.literal(*b);
        }
        w.matched(10, 300);
        w.end();
        let mut want = head.clone();
        want.extend_from_slice(&head[..10]);
        let blob = object(&[block(&w.bytes(), want.len())], want.len());
        assert_eq!(decode_object(&blob).unwrap().0, want);
    }

    #[test]
    fn blocks_follow_one_another_and_a_limit_stops_a_block_early() {
        let blob = object(&[literal_block(b"first "), literal_block(b"second")], 12);
        assert_eq!(decode_object(&blob).unwrap(), (b"first second".to_vec(), 12));
        assert_eq!(decode(&blob, 0x10, Some(3)).unwrap(), (b"fir".to_vec(), 6));
    }

    #[test]
    fn what_does_not_decode_says_why() {
        let mut blob = object(&[literal_block(b"abc")], 3);
        blob[0x10] = 0x04;
        assert!(decode_object(&blob).unwrap_err().0.contains("bad block header magic 0x4000080 at 0x10"));

        let mut w = BitWriter::default();
        w.literal(b'a');
        w.matched(2, 5);
        w.end();
        let far = object(&[block(&w.bytes(), 3)], 3);
        assert_eq!(decode_object(&far).unwrap_err().0, "bad distance 5 at output offset 1");

        let short = object(&[literal_block(b"ab")], 9);
        let mut lying = short.clone();
        lying[0x10 + 8..0x10 + 12].copy_from_slice(&9u32.to_be_bytes());
        assert!(decode_object(&lying).unwrap_err().0.contains("gave 2 bytes, header says 9"));
        assert!(decode_object(&short[..10]).unwrap_err().0.contains("cut short"));
    }

    /// Lengths far past what the object holds: a block that says it runs on gives what its bytes
    /// hold, not zeros read past them, and one shorter than its own header is refused, not read
    /// again for as many blocks as the wrapper counts.
    #[test]
    fn lengths_the_object_does_not_hold_are_refused() {
        let object = |wrapper: [u32; 4], block: [u32; 3]| -> Vec<u8> { wrapper.iter().chain(&block).flat_map(|w| w.to_be_bytes()).collect() };
        let long = object([0, u32::MAX, 1, 0], [MAGIC, u32::MAX, u32::MAX]);
        assert!(decode_object(&long).unwrap_err().0.contains("gave 0 bytes, header says 4294967295"));
        assert!(decode_to_length(&long).unwrap_err().0.contains("gave 0 bytes"));
        assert_eq!(decode(&long, 0x10, None).unwrap(), (Vec::new(), u32::MAX as usize));

        let still = object([0, 0, u32::MAX, 0], [MAGIC, 0, 0]);
        assert!(decode_object(&still).unwrap_err().0.contains("less than its own header"));
        let still = object([0, 1, 0, 0], [MAGIC, 0, 0]);
        assert!(decode_to_length(&still).is_err());
    }
}
