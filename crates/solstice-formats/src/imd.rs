//! ImageDisk (`.imd`), the container a floppy-disk archiver writes a diskette into, track by
//! track, and the raw image the machine reads: the sectors laid end to end in cylinder, head
//! and sector-number order.
//!
//! The file is a text header (`IMD v.vv: date`, a comment) ended by X'1A', then one record a
//! track:
//!
//! | | |
//! |---|---|
//! | mode | 0-2 FM, 3-5 MFM, at 500, 300 or 250 kbps |
//! | cylinder | |
//! | head | bits 0-3; bit 7 set: a cylinder map follows the sector map, bit 6: a head map |
//! | sectors | the count on the track |
//! | size | the sector size as a code, 128 << code; X'FF': each sector its own size (not taken) |
//! | sector map | the sector number of each sector, in the order it was read |
//! | cylinder map, head map | each sector's own cylinder and head, when the flags say so (kept, and written back) |
//! | the sectors | each a type byte, then its data: 0 none; 1, 3, 5, 7 the bytes, as read, deleted, in error, deleted and in error; 2, 4, 6, 8 the same, every byte alike, the one byte |
//!
//! The raw image puts the tracks in cylinder and head order and each track's sectors in
//! sector-number order, whatever order they were read in, each the track's size: a sector the
//! archiver could not read is zeros.  A track that names a sector number twice keeps the last
//! one read.  IBM's 8-inch diskettes read this way have their formats 1 (26 x 128 everywhere)
//! and 2D (cylinder 0 head 0 26 x 128, head 1 26 x 256, the other cylinders 15 x 512), and
//! the image's size says which.
//!
//! The file is also written: [`Image::encode`] gives back the bytes it was parsed from, and
//! [`Image::write_sector`] puts a sector's new data into it, in place when the sector is stored
//! in full ([`Stored::InPlace`]) or by growing its record when it was stored as one byte or not
//! read ([`Stored::Grown`]), when the whole file is written again.  A written sector is stored
//! as plain data (type 1).  [`blank`] makes a new diskette in one of IBM's formats, every sector
//! stored in full, so every write to it is in place.

use std::collections::BTreeMap;

/// The text the file opens with.
pub const SIGNATURE: &[u8] = b"IMD ";

/// Whether `bytes` open as an ImageDisk file.
pub fn is_imd(bytes: &[u8]) -> bool {
    bytes.starts_with(SIGNATURE)
}

/// One sector record as the file stores it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Its number, from the track's sector map.
    pub number: u8,
    /// Its type: 0 not read; 1, 3, 5, 7 the bytes (as read, deleted, in error, deleted and in
    /// error); 2, 4, 6, 8 the same, every byte alike.
    pub kind: u8,
    /// What follows the type byte: nothing, the one byte, or the sector's bytes.
    pub stored: Vec<u8>,
}

impl Record {
    /// Whether the record holds the sector's bytes in full (types 1, 3, 5, 7).
    pub fn full(&self) -> bool {
        matches!(self.kind, 1 | 3 | 5 | 7)
    }

    /// The sector's bytes, `size` of them; `None`: not read.
    pub fn data(&self, size: usize) -> Option<Vec<u8>> {
        match self.kind {
            0 => None,
            k if k % 2 == 0 => Some(vec![self.stored[0]; size]),
            _ => Some(self.stored.clone()),
        }
    }
}

/// One track as the archiver read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub mode: u8,
    pub cylinder: u8,
    pub head: u8,
    /// The sector size as the file codes it, 128 << code.
    pub size_code: u8,
    /// Bytes a sector.
    pub sector_size: usize,
    /// Each sector's own cylinder and head, when the file gives them (kept to write them back).
    pub cylinder_map: Option<Vec<u8>>,
    pub head_map: Option<Vec<u8>>,
    /// The sector records in the order they were read.
    pub records: Vec<Record>,
}

impl Track {
    /// Each sector by its number, the last read of a number named twice; `None`: not read.
    pub fn sectors(&self) -> BTreeMap<u8, Option<Vec<u8>>> {
        self.records.iter().map(|r| (r.number, r.data(self.sector_size))).collect()
    }

    /// The bytes the track's record takes in the file.
    fn encoded_len(&self) -> usize {
        let n = self.records.len();
        5 + n + self.cylinder_map.as_ref().map_or(0, |_| n) + self.head_map.as_ref().map_or(0, |_| n) + self.records.iter().map(|r| 1 + r.stored.len()).sum::<usize>()
    }

    fn encode(&self, out: &mut Vec<u8>) {
        let head = self.head | if self.cylinder_map.is_some() { 0x80 } else { 0 } | if self.head_map.is_some() { 0x40 } else { 0 };
        out.extend_from_slice(&[self.mode, self.cylinder, head, self.records.len() as u8, self.size_code]);
        out.extend(self.records.iter().map(|r| r.number));
        for map in [&self.cylinder_map, &self.head_map].into_iter().flatten() {
            out.extend_from_slice(map);
        }
        for r in &self.records {
            out.push(r.kind);
            out.extend_from_slice(&r.stored);
        }
    }
}

/// An ImageDisk file, parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// The text header, without its X'1A'.
    pub header: Vec<u8>,
    /// The tracks in the order the file holds them.
    pub tracks: Vec<Track>,
}

/// Where a sector's new data went ([`Image::write_sector`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stored {
    /// Over its record where it stands: `bytes` (the type byte, then the data) at offset `at`
    /// of the file; nothing else in the file moves.
    InPlace { at: usize, bytes: Vec<u8> },
    /// Its record grew (it was stored as one byte, or not read): the file is written again whole.
    Grown,
}

impl Image {
    /// The file `bytes`, parsed.
    pub fn parse(bytes: &[u8]) -> Result<Image, String> {
        if !is_imd(bytes) {
            return Err("not an ImageDisk file: it does not open with \"IMD \"".to_string());
        }
        let end = bytes.iter().position(|&b| b == 0x1A).ok_or("not an ImageDisk file: the header has no end (X'1A')")?;
        let header = bytes[..end].to_vec();
        let mut at = end + 1;
        let mut tracks: Vec<Track> = Vec::new();
        while at < bytes.len() {
            let n = tracks.len() + 1;
            let ends = |what: &str| format!("track record {n}: the file ends in its {what}");
            let head5 = bytes.get(at..at + 5).ok_or_else(|| ends("header"))?;
            at += 5;
            let (mode, cylinder, head_byte, count, size_code) = (head5[0], head5[1], head5[2], head5[3] as usize, head5[4]);
            if mode > 5 {
                return Err(format!("track record {n}: mode {mode} is none of 0-5"));
            }
            if size_code == 0xFF {
                return Err(format!("track record {n}: sectors of their own sizes are not taken"));
            }
            if size_code > 6 {
                return Err(format!("track record {n}: sector size code {size_code} is none of 0-6"));
            }
            let sector_size = 128usize << size_code;
            let head = head_byte & 0x3F;
            let mut map = |what: &str| -> Result<Vec<u8>, String> {
                let m = bytes.get(at..at + count).ok_or_else(|| ends(what))?.to_vec();
                at += count;
                Ok(m)
            };
            let numbers = map("sector map")?;
            let cylinder_map = if head_byte & 0x80 != 0 { Some(map("cylinder map")?) } else { None };
            let head_map = if head_byte & 0x40 != 0 { Some(map("head map")?) } else { None };
            let mut records = Vec::with_capacity(count);
            for number in numbers {
                let kind = *bytes.get(at).ok_or_else(|| ends("sector records"))?;
                at += 1;
                let len = match kind {
                    0 => 0,
                    1 | 3 | 5 | 7 => sector_size,
                    2 | 4 | 6 | 8 => 1,
                    other => return Err(format!("track record {n} (cylinder {cylinder} head {head}): sector type {other} is none of 0-8")),
                };
                let stored = bytes.get(at..at + len).ok_or_else(|| ends("sector data"))?.to_vec();
                at += len;
                records.push(Record { number, kind, stored });
            }
            tracks.push(Track { mode, cylinder, head, size_code, sector_size, cylinder_map, head_map, records });
        }
        Ok(Image { header, tracks })
    }

    /// The file's bytes: what [`Image::parse`] read, with the writes since.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.header.len() + 1 + self.tracks.iter().map(Track::encoded_len).sum::<usize>());
        out.extend_from_slice(&self.header);
        out.push(0x1A);
        for t in &self.tracks {
            t.encode(&mut out);
        }
        out
    }

    /// The tracks in cylinder and head order.
    fn ordered(&self) -> Vec<&Track> {
        let mut t: Vec<&Track> = self.tracks.iter().collect();
        t.sort_by_key(|t| (t.cylinder, t.head));
        t
    }

    /// The raw image: every track's sectors in sector-number order, in cylinder and head
    /// order; an unread sector is zeros.
    pub fn raw(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for t in self.ordered() {
            for data in t.sectors().into_values() {
                match data {
                    Some(d) => out.extend_from_slice(&d),
                    None => out.resize(out.len() + t.sector_size, 0),
                }
            }
        }
        out
    }

    /// How many sectors the archiver could not read.
    pub fn unread(&self) -> usize {
        self.tracks.iter().map(|t| t.sectors().values().filter(|s| s.is_none()).count()).sum()
    }

    /// `data` as sector `number` of `cylinder`, `head` (the last record of that number, the one
    /// the raw image shows), stored as plain data (type 1).  Refused when the file has no such
    /// sector or `data` is not the sector's size.
    pub fn write_sector(&mut self, cylinder: u8, head: u8, number: u8, data: &[u8]) -> Result<Stored, String> {
        let ti = self.tracks.iter().rposition(|t| t.cylinder == cylinder && t.head == head).ok_or_else(|| format!("the ImageDisk file has no track for cylinder {cylinder} head {head}"))?;
        let t = &self.tracks[ti];
        let ri = t.records.iter().rposition(|r| r.number == number).ok_or_else(|| format!("the ImageDisk file has no sector {number} on cylinder {cylinder} head {head}"))?;
        if data.len() != t.sector_size {
            return Err(format!("{} bytes for sector {number} of cylinder {cylinder} head {head}, whose sectors are {} bytes", data.len(), t.sector_size));
        }
        let in_place = t.records[ri].full();
        let at = in_place.then(|| self.record_offset(ti, ri));
        self.tracks[ti].records[ri] = Record { number, kind: 1, stored: data.to_vec() };
        Ok(match at {
            Some(at) => Stored::InPlace { at, bytes: [&[1u8][..], data].concat() },
            None => Stored::Grown,
        })
    }

    /// The offset in the file of record `ri` of track `ti`: its type byte.
    fn record_offset(&self, ti: usize, ri: usize) -> usize {
        let before: usize = self.tracks[..ti].iter().map(Track::encoded_len).sum();
        let t = &self.tracks[ti];
        let n = t.records.len();
        let maps = n + t.cylinder_map.as_ref().map_or(0, |_| n) + t.head_map.as_ref().map_or(0, |_| n);
        self.header.len() + 1 + before + 5 + maps + t.records[..ri].iter().map(|r| 1 + r.stored.len()).sum::<usize>()
    }
}

/// `bytes`, an ImageDisk file, as the raw image the machine reads.
pub fn to_raw(bytes: &[u8]) -> Result<Vec<u8>, String> {
    Image::parse(bytes).map(|i| i.raw())
}

/// One of IBM's 8-inch diskette formats, as a blank diskette is made in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Format 1: 26 sectors of 128 on every track, single density.
    One,
    /// Format 2D: cylinder 0 head 0 26 x 128 (single density), head 1 26 x 256, and the data
    /// cylinders 1-76 in sectors of 256 (26 a track), 512 (15) or 1024 (8).
    TwoD256,
    TwoD512,
    TwoD1K,
}

impl Format {
    pub const ALL: [Format; 4] = [Format::One, Format::TwoD256, Format::TwoD512, Format::TwoD1K];

    /// Its name on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Format::One => "1",
            Format::TwoD256 => "2d-256",
            Format::TwoD512 => "2d-512",
            Format::TwoD1K => "2d-1k",
        }
    }

    /// The format named `name` ([`Format::name`]).
    pub fn named(name: &str) -> Option<Format> {
        Format::ALL.into_iter().find(|f| f.name().eq_ignore_ascii_case(name))
    }

    /// Mode, sectors and size code of `cylinder`, `head`: single density (mode 0, FM at 500 kbps)
    /// on format 1 and on 2D's cylinder 0 head 0, double (mode 3, MFM at 500 kbps) elsewhere.
    fn track(self, cylinder: u8, head: u8) -> (u8, u8, u8) {
        match (self, cylinder, head) {
            (Format::One, ..) | (_, 0, 0) => (0, 26, 0),
            (_, 0, _) | (Format::TwoD256, ..) => (3, 26, 1),
            (Format::TwoD512, ..) => (3, 15, 2),
            (Format::TwoD1K, ..) => (3, 8, 3),
        }
    }
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// A blank diskette in `format`: 77 cylinders of 2 heads, every sector zeros and stored in full,
/// under the header `header` (`IMD 1.18: DD/MM/YYYY HH:MM:SS` and a comment, as ImageDisk writes
/// it).
pub fn blank(format: Format, header: &str) -> Image {
    let mut tracks = Vec::with_capacity(77 * 2);
    for cylinder in 0..77u8 {
        for head in 0..2u8 {
            let (mode, count, size_code) = format.track(cylinder, head);
            let sector_size = 128usize << size_code;
            let records = (1..=count).map(|number| Record { number, kind: 1, stored: vec![0; sector_size] }).collect();
            tracks.push(Track { mode, cylinder, head, size_code, sector_size, cylinder_map: None, head_map: None, records });
        }
    }
    Image { header: header.as_bytes().to_vec(), tracks }
}

/// The raw image `raw` (sectors in cylinder, head and sector-number order) as a diskette in
/// `format`, every sector stored in full, under `header`.  Refused when `raw` is not that
/// format's size.
pub fn from_raw(format: Format, raw: &[u8], header: &str) -> Result<Image, String> {
    let mut img = blank(format, header);
    let size: usize = img.tracks.iter().map(|t| t.records.len() * t.sector_size).sum();
    if raw.len() != size {
        return Err(format!("{} bytes are not a diskette in format {format} ({size} bytes)", raw.len()));
    }
    let mut at = 0;
    for t in &mut img.tracks {
        for r in &mut t.records {
            r.stored.copy_from_slice(&raw[at..at + t.sector_size]);
            at += t.sector_size;
        }
    }
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of two tracks: cylinder 0 head 0 with 3 sectors of 128 read out of order (3, 1,
    /// 2) -- 1 a plain read, 2 all one byte, 3 unread -- and cylinder 0 head 1 with 2 sectors
    /// of 256 under a cylinder map and a head map, sector 2 named twice (the last read kept).
    fn synthetic() -> Vec<u8> {
        let mut f = b"IMD 1.17: 01/01/2026 00:00:00\r\nmade up\r\n\x1a".to_vec();
        // track 1: mode 0 (FM 500k), cylinder 0, head 0, 3 sectors, size code 0 (128)
        f.extend_from_slice(&[0, 0, 0, 3, 0]);
        f.extend_from_slice(&[3, 1, 2]); // the sector map
        f.push(0); // sector 3: unread
        f.push(1); // sector 1: the bytes
        f.extend((0..128).map(|i| i as u8));
        f.extend_from_slice(&[2, 0xAB]); // sector 2: all X'AB'
        // track 2: mode 3 (MFM 500k), cylinder 0, head 1 with both maps, 3 sectors (2 named twice), size code 1 (256)
        f.extend_from_slice(&[3, 0, 0xC1, 3, 1]);
        f.extend_from_slice(&[1, 2, 2]); // the sector map
        f.extend_from_slice(&[0, 0, 0]); // the cylinder map
        f.extend_from_slice(&[1, 1, 1]); // the head map
        f.extend_from_slice(&[2, 0x11]); // sector 1: all X'11'
        f.extend_from_slice(&[4, 0x22]); // sector 2, first read: all X'22', deleted
        f.push(3); // sector 2, read again: the bytes, deleted
        f.extend((0..256).map(|i| (i % 7) as u8));
        f
    }

    #[test]
    fn the_tracks_are_read_and_the_raw_image_orders_the_sectors_by_number() {
        let img = Image::parse(&synthetic()).unwrap();
        assert_eq!(img.header, b"IMD 1.17: 01/01/2026 00:00:00\r\nmade up\r\n");
        assert_eq!(img.tracks.len(), 2);
        let t0 = &img.tracks[0];
        let s0 = t0.sectors();
        assert_eq!((t0.mode, t0.cylinder, t0.head, t0.sector_size), (0, 0, 0, 128));
        assert_eq!(s0.keys().copied().collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(s0[&3], None);
        let t1 = &img.tracks[1];
        assert_eq!((t1.mode, t1.cylinder, t1.head, t1.sector_size), (3, 0, 1, 256));
        assert_eq!(t1.sectors().len(), 2, "sector 2 named twice is one sector");
        assert_eq!(img.unread(), 1);
        let raw = img.raw();
        assert_eq!(raw.len(), 3 * 128 + 2 * 256);
        assert_eq!(raw[..128], (0..128).map(|i| i as u8).collect::<Vec<_>>()[..], "sector 1 first");
        assert!(raw[128..256].iter().all(|&b| b == 0xAB), "sector 2 next, filled");
        assert!(raw[256..384].iter().all(|&b| b == 0), "the unread sector 3 is zeros");
        assert!(raw[384..640].iter().all(|&b| b == 0x11));
        assert_eq!(raw[640..896], (0..256).map(|i| (i % 7) as u8).collect::<Vec<_>>()[..], "the last read of sector 2 is kept");
    }

    #[test]
    fn tracks_come_out_in_cylinder_and_head_order_however_they_were_written() {
        let mut f = b"IMD 1.17\x1a".to_vec();
        for (cyl, head, fill) in [(1u8, 0u8, 0xBB), (0, 1, 0xAA), (0, 0, 0x99)] {
            f.extend_from_slice(&[0, cyl, head, 1, 0, 1, 2, fill]);
        }
        let raw = to_raw(&f).unwrap();
        assert_eq!(raw.len(), 3 * 128);
        assert_eq!((raw[0], raw[128], raw[256]), (0x99, 0xAA, 0xBB));
    }

    #[test]
    fn what_is_not_an_imd_file_is_refused_with_the_reason() {
        assert!(Image::parse(b"not it").unwrap_err().contains("does not open"));
        assert!(Image::parse(b"IMD 1.17 no end").unwrap_err().contains("no end"));
        assert!(Image::parse(b"IMD \x1a\x00\x00\x00\x01").unwrap_err().contains("ends in its header"));
        assert!(Image::parse(b"IMD \x1a\x00\x00\x00\x01\xff\x01").unwrap_err().contains("own sizes"));
        assert!(Image::parse(b"IMD \x1a\x00\x00\x00\x01\x00\x01\x09").unwrap_err().contains("sector type 9"));
        assert!(Image::parse(b"IMD \x1a\x00\x00\x00\x01\x00\x01\x01\x00").unwrap_err().contains("ends in its sector data"));
    }

    #[test]
    fn a_parsed_file_encodes_to_the_bytes_it_was_read_from() {
        let f = synthetic();
        assert_eq!(Image::parse(&f).unwrap().encode(), f, "every record, map and duplicate kept");
    }

    #[test]
    fn a_sector_stored_in_full_is_written_in_place_and_a_compressed_one_grows_the_file() {
        let f = synthetic();
        let mut img = Image::parse(&f).unwrap();
        // sector 1 of cylinder 0 head 0 is stored in full: in place, its type byte and data
        let new: Vec<u8> = vec![0x5A; 128];
        let Stored::InPlace { at, bytes } = img.write_sector(0, 0, 1, &new).unwrap() else { panic!("in place") };
        let mut patched = f.clone();
        patched[at..at + bytes.len()].copy_from_slice(&bytes);
        assert_eq!(img.encode(), patched, "in place: the file differs only there");
        assert_eq!(&img.raw()[..128], &new[..]);
        // sector 2 is stored as one byte, sector 3 not read: both grow
        assert_eq!(img.write_sector(0, 0, 2, &[0x01; 128]).unwrap(), Stored::Grown);
        assert_eq!(img.write_sector(0, 0, 3, &[0x02; 128]).unwrap(), Stored::Grown);
        assert_eq!(img.encode().len(), f.len() + 127 + 128);
        let again = Image::parse(&img.encode()).unwrap();
        assert_eq!(again.unread(), 0);
        assert!(again.raw()[128..256].iter().all(|&b| b == 1) && again.raw()[256..384].iter().all(|&b| b == 2));
        // the deleted sector 2 of head 1, its last read: written as plain data, in place
        assert!(matches!(img.write_sector(0, 1, 2, &[0x33; 256]).unwrap(), Stored::InPlace { .. }));
        let t1 = &Image::parse(&img.encode()).unwrap().tracks[1];
        assert_eq!((t1.records[1].kind, t1.records[2].kind), (4, 1), "the first read of sector 2 kept, the last one written");
    }

    #[test]
    fn a_write_the_file_cannot_hold_is_refused_with_the_reason() {
        let mut img = Image::parse(&synthetic()).unwrap();
        assert!(img.write_sector(5, 0, 1, &[0; 128]).unwrap_err().contains("no track for cylinder 5 head 0"));
        assert!(img.write_sector(0, 0, 9, &[0; 128]).unwrap_err().contains("no sector 9"));
        assert!(img.write_sector(0, 0, 1, &[0; 256]).unwrap_err().contains("256 bytes"));
    }

    #[test]
    fn a_blank_diskette_has_ibms_layout_and_takes_every_write_in_place() {
        for (format, size) in [(Format::One, 512_512), (Format::TwoD256, 1_021_696), (Format::TwoD512, 1_177_344), (Format::TwoD1K, 1_255_168)] {
            let mut img = blank(format, "IMD 1.18: 01/01/2026 00:00:00\r\na blank\r\n");
            assert_eq!(img.raw().len(), size, "{format}: the raw image's size");
            assert!(img.raw().iter().all(|&b| b == 0));
            let again = Image::parse(&img.encode()).unwrap();
            assert_eq!(again, img, "{format}: it parses back as made");
            let last = img.tracks.last().unwrap();
            let (n, size) = (last.records.len() as u8, last.sector_size);
            assert!(matches!(img.write_sector(76, 1, n, &vec![7; size]).unwrap(), Stored::InPlace { .. }));
            assert_eq!(Format::named(format.name()), Some(format));
        }
        assert_eq!(Format::named("2D-1K"), Some(Format::TwoD1K));
        let raw: Vec<u8> = (0..1_177_344u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(from_raw(Format::TwoD512, &raw, "IMD 1.18\r\n").unwrap().raw(), raw, "a raw image as a file and back");
        assert!(from_raw(Format::TwoD1K, &raw, "IMD 1.18\r\n").unwrap_err().contains("1177344 bytes"));
        assert_eq!(Format::named("3"), None);
    }

    /// Every ImageDisk file in the directory `SOLSTICE_IMD_DIR` encodes back to its own bytes.
    #[test]
    #[ignore = "needs SOLSTICE_IMD_DIR: a directory of ImageDisk files"]
    fn real_imd_files_encode_back_to_their_bytes() {
        let Ok(dir) = std::env::var("SOLSTICE_IMD_DIR") else {
            eprintln!("SOLSTICE_IMD_DIR not set: skipped");
            return;
        };
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "imd") {
                let f = std::fs::read(&p).unwrap();
                assert!(Image::parse(&f).unwrap().encode() == f, "{}", p.display());
                n += 1;
            }
        }
        assert!(n > 0, "no .imd file in {dir}");
        eprintln!("{n} files encode back to their bytes");
    }

    /// An IBM diskette's ImageDisk file against the raw image made from it by other means:
    /// `SOLSTICE_IMD` names the file, `SOLSTICE_IMD_RAW` the image.
    #[test]
    #[ignore = "needs SOLSTICE_IMD and SOLSTICE_IMD_RAW: an ImageDisk file and its raw image"]
    fn an_ibm_diskettes_imd_file_dumps_to_its_raw_image() {
        let (Ok(imd), Ok(raw)) = (std::env::var("SOLSTICE_IMD"), std::env::var("SOLSTICE_IMD_RAW")) else {
            eprintln!("SOLSTICE_IMD and SOLSTICE_IMD_RAW not set: skipped");
            return;
        };
        let got = to_raw(&std::fs::read(&imd).unwrap()).unwrap();
        let want = std::fs::read(&raw).unwrap();
        assert_eq!(got.len(), want.len(), "the raw image's size");
        assert!(got == want, "the raw image's bytes");
    }
}
