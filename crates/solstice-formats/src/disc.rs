//! The file system a 2048-byte-block disc image is recorded in, and its volume identifier.
//!
//! Two are known, both announced from block 16 on:
//!
//! * **ISO 9660**: the primary volume descriptor at block 16, `CD001` at +1, the volume
//!   identifier at +40..+72 (space padded).
//! * **UDF**: a volume recognition sequence from block 16 -- `BEA01`, then `NSR02` or `NSR03`,
//!   then `TEA01`, each at +1 -- with no ISO 9660 descriptor before it.  The anchor volume
//!   descriptor pointer at block 256 (tag 2) gives the main volume descriptor sequence (extent
//!   length at +16, location at +20); its primary volume descriptor (tag 1) carries the volume
//!   identifier as a 32-byte dstring at +24.
//!
//! A disc recorded in both (an ISO 9660 / UDF bridge) is read as ISO 9660.

use std::io::{self, ErrorKind, Read, Seek, SeekFrom};

/// The logical block size of both file systems.
pub const BLOCK: u64 = 2048;

/// The first block of the volume recognition area.
pub const RECOGNITION_LBA: u64 = 16;

/// UDF's anchor volume descriptor pointer.
pub const UDF_ANCHOR_LBA: u64 = 256;

/// How far the volume recognition sequence is followed.
const RECOGNITION_BLOCKS: u64 = 32;

/// How many blocks of the main volume descriptor sequence are looked through for its primary
/// volume descriptor.
const VDS_BLOCKS: u64 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Iso9660,
    Udf,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Iso9660 => "ISO 9660",
            Format::Udf => "UDF",
        }
    }

    /// The file name ending an image in this format is given.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Iso9660 => ".iso",
            Format::Udf => ".udf",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub format: Format,
    /// The volume identifier, trimmed; empty when the disc records none.
    pub id: String,
}

/// Block `lba` of `f`, zeros past its end.
fn block<F: Read + Seek>(f: &mut F, lba: u64) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; BLOCK as usize];
    f.seek(SeekFrom::Start(lba * BLOCK))?;
    let mut got = 0;
    while got < buf.len() {
        match f.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(buf)
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u64 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as u64
}

/// A UDF dstring: compression id 8 (one byte a character) or 16 (UCS-2, big-endian), the
/// recorded length in its last byte.
fn dstring(d: &[u8]) -> String {
    let Some((&used, body)) = d.split_last() else { return String::new() };
    let used = (used as usize).min(d.len() - 1);
    if used == 0 {
        return String::new();
    }
    let chars = &body[1..used];
    let text: String = match body[0] {
        8 => chars.iter().map(|&b| b as char).collect(),
        16 => char::decode_utf16(chars.chunks_exact(2).map(|p| u16::from_be_bytes([p[0], p[1]])))
            .map(|c| c.unwrap_or('\u{fffd}'))
            .collect(),
        _ => String::new(),
    };
    text.trim_end_matches('\0').trim().to_string()
}

/// The UDF volume identifier: the main volume descriptor sequence's primary volume descriptor,
/// found from the anchor.  Empty when the anchor or the descriptor is not where it should be.
fn udf_volume_id<F: Read + Seek>(f: &mut F) -> io::Result<String> {
    let anchor = block(f, UDF_ANCHOR_LBA)?;
    if le16(&anchor, 0) != 2 {
        return Ok(String::new());
    }
    let (length, location) = (le32(&anchor, 16), le32(&anchor, 20));
    for lba in location..location + (length / BLOCK).min(VDS_BLOCKS) {
        let d = block(f, lba)?;
        match le16(&d, 0) {
            1 => return Ok(dstring(&d[24..56])),
            8 | 0 => break, // the terminating descriptor, or nothing recorded
            _ => {}
        }
    }
    Ok(String::new())
}

/// The volume on the disc image `f`, or `None` when neither an ISO 9660 descriptor nor a UDF
/// recognition sequence begins at block 16.
pub fn volume<F: Read + Seek>(f: &mut F) -> io::Result<Option<Volume>> {
    let first = block(f, RECOGNITION_LBA)?;
    if &first[1..6] == b"CD001" {
        let text: String = first[40..72].iter().map(|&b| if b.is_ascii() { b as char } else { '\u{fffd}' }).collect();
        return Ok(Some(Volume { format: Format::Iso9660, id: text.trim_end_matches([' ', '\0']).trim().to_string() }));
    }
    let mut nsr = false;
    for lba in RECOGNITION_LBA..RECOGNITION_LBA + RECOGNITION_BLOCKS {
        let d = if lba == RECOGNITION_LBA { first.clone() } else { block(f, lba)? };
        match &d[1..6] {
            b"BEA01" | b"BOOT2" | b"CD001" | b"CDW02" => {}
            b"NSR02" | b"NSR03" => nsr = true,
            b"TEA01" => break,
            _ => break,
        }
    }
    if !nsr {
        return Ok(None);
    }
    Ok(Some(Volume { format: Format::Udf, id: udf_volume_id(f)? }))
}

/// A UDF image for tests: `blocks` blocks (at least 258) whose primary volume descriptor names
/// `volume` -- the recognition sequence at 16..19, the main volume descriptor sequence at
/// 32..34, the anchor at 256.
pub fn udf_image(blocks: usize, volume: &str) -> Vec<u8> {
    let b = BLOCK as usize;
    let mut image = vec![0u8; blocks.max(258) * b];
    for (i, id) in [b"BEA01", b"NSR03", b"TEA01"].iter().enumerate() {
        image[(16 + i) * b + 1..(16 + i) * b + 6].copy_from_slice(*id);
    }
    let anchor = 256 * b;
    image[anchor..anchor + 2].copy_from_slice(&2u16.to_le_bytes());
    image[anchor + 16..anchor + 20].copy_from_slice(&(3 * BLOCK as u32).to_le_bytes());
    image[anchor + 20..anchor + 24].copy_from_slice(&32u32.to_le_bytes());
    let pvd = 33 * b; // after an implementation-use descriptor
    image[32 * b..32 * b + 2].copy_from_slice(&4u16.to_le_bytes());
    image[pvd..pvd + 2].copy_from_slice(&1u16.to_le_bytes());
    image[pvd + 24] = 8;
    image[pvd + 25..pvd + 25 + volume.len()].copy_from_slice(volume.as_bytes());
    image[pvd + 55] = volume.len() as u8 + 1;
    image[34 * b..34 * b + 2].copy_from_slice(&8u16.to_le_bytes());
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn an_iso_9660_disc_is_known_by_its_primary_volume_descriptor() {
        let mut image = vec![0u8; 18 * BLOCK as usize];
        let pvd = 16 * BLOCK as usize;
        image[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
        image[pvd + 40..pvd + 72].copy_from_slice(format!("{:<32}", "B2924_01").as_bytes());
        let v = volume(&mut Cursor::new(image)).unwrap();
        assert_eq!(v, Some(Volume { format: Format::Iso9660, id: "B2924_01".to_string() }));
    }

    #[test]
    fn a_udf_disc_is_known_by_its_recognition_sequence_and_named_by_its_primary_volume_descriptor() {
        let v = volume(&mut Cursor::new(udf_image(300, "UDFVOL01"))).unwrap();
        assert_eq!(v, Some(Volume { format: Format::Udf, id: "UDFVOL01".to_string() }));
    }

    #[test]
    fn a_udf_disc_without_an_anchor_is_still_udf_with_no_name() {
        let mut image = udf_image(300, "X");
        image[256 * BLOCK as usize] = 0;
        let v = volume(&mut Cursor::new(image)).unwrap().unwrap();
        assert_eq!((v.format, v.id.as_str()), (Format::Udf, ""));
    }

    #[test]
    fn a_recognition_sequence_without_an_nsr_descriptor_is_not_a_disc() {
        let mut image = udf_image(300, "X");
        image[17 * BLOCK as usize + 1..17 * BLOCK as usize + 6].copy_from_slice(b"XXXXX");
        assert_eq!(volume(&mut Cursor::new(image)).unwrap(), None);
        assert_eq!(volume(&mut Cursor::new(vec![0u8; 4096])).unwrap(), None, "a short file reads as zeros");
    }

    #[test]
    fn a_ucs2_dstring_decodes() {
        let mut d = [0u8; 32];
        d[0] = 16;
        d[1..9].copy_from_slice(&[0, b'V', 0, b'O', 0, b'L', 0, b'1']);
        d[31] = 9;
        assert_eq!(dstring(&d), "VOL1");
    }
}
