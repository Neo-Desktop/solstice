//! The tape image containers, SIMH's `.tap` and AWSTAPE's `.aws`, and the one walk over their
//! records ([`Walker`]) that the tape unit and every reader of a tape's files share.
//!
//! **SIMH's `.tap`** (*SIMH Magtape Representation and Handling*):
//!
//! ```text
//! u32 LE length | data | one pad byte when the length is odd | u32 LE length
//! ```
//!
//! A tape mark is a lone zero word; [`END_OF_MEDIUM`] ends the image.  The high byte of a
//! length word is error flags, masked off ([`LENGTH_MASK`]); any other marker is refused.  Some
//! images leave the pad byte out.  The first record of odd length tells which, by where the
//! word that closes it is, and every later one must agree ([`Framing`]).  Some carry filler
//! after the tape's end of volume (two tape marks or more in a row), left by the capture: the
//! tape holds nothing past its end of volume, so bytes there that are no record end the walk.
//!
//! **AWSTAPE's `.aws`**, the P/390's, as the Hercules emulator's `tapedev.h` and `awstape.c`
//! document it.  A record is one or more chunks, each behind a 6-byte header:
//!
//! ```text
//! u16 LE this chunk's length | u16 LE the previous chunk's length | flags | 00
//! ```
//!
//! Flag [`NEW`] opens a record and [`END`] closes it (both on a record in one chunk); [`MARK`]
//! is a tape mark, a header of length 0.  A chunk holds at most [`CHUNK`] bytes, so a longer
//! record is several.  Nothing pads an odd length and no word ends the image: the end of the
//! file is the end of data.
//!
//! Which of the two a file is, its name says ([`is_aws`]): an image is never guessed at.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The length bits of a SIMH length word; the high byte is error flags.
pub const LENGTH_MASK: u32 = 0x00FF_FFFF;

/// SIMH's end-of-medium word.
pub const END_OF_MEDIUM: u32 = 0xFFFF_FFFF;

/// A first length word above this is not a `.tap` image at all.
const PLAUSIBLE_FIRST_RECORD: u32 = 16 * 1024 * 1024;

/// A chunk header: 6 bytes.
pub const HEADER: usize = 6;

/// The most one chunk carries: its length is a halfword.
pub const CHUNK: usize = 0xFFFF;

/// The first flag byte: the chunk opens a record.
pub const NEW: u8 = 0x80;
/// The first flag byte: a tape mark.
pub const MARK: u8 = 0x40;
/// The first flag byte: the chunk closes a record.
pub const END: u8 = 0x20;

/// Whether a path names an AWSTAPE image: its extension is `aws`, in either case.  Any other
/// name is a SIMH `.tap`.
pub fn is_aws(path: &Path) -> bool {
    path.extension().is_some_and(|x| x.eq_ignore_ascii_case("aws"))
}

/// A chunk header, decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// This chunk's length.
    pub len: u16,
    /// The previous chunk's length: 0 at the beginning of tape and after a tape mark.
    pub prev: u16,
    /// The first flag byte.
    pub flags: u8,
    /// The second flag byte, which the format leaves 0.
    pub flags2: u8,
}

impl Header {
    pub fn decode(b: &[u8; HEADER]) -> Header {
        Header { len: u16::from_le_bytes([b[0], b[1]]), prev: u16::from_le_bytes([b[2], b[3]]), flags: b[4], flags2: b[5] }
    }

    pub fn encode(len: u16, prev: u16, flags: u8) -> [u8; HEADER] {
        let (l, p) = (len.to_le_bytes(), prev.to_le_bytes());
        [l[0], l[1], p[0], p[1], flags, 0]
    }

    pub fn is_mark(&self) -> bool {
        self.flags & MARK != 0
    }

    /// Whether the header carries flag bits the format does not define: then the file is not
    /// an AWSTAPE image (a SIMH image's length word, say, read as one).
    pub fn undecoded(&self) -> bool {
        self.flags & !(NEW | MARK | END) != 0 || self.flags2 != 0
    }
}

/// How an image frames its records: SIMH's `.tap`, with or without the pad byte an
/// odd-length record gets, or AWSTAPE's chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// SIMH's: one pad byte after an odd-length record's data.
    Padded,
    /// SIMH's without the pad byte.
    Unpadded,
    /// AWSTAPE: 6-byte chunk headers, no pad, no trailer.
    Aws,
}

impl Framing {
    /// The bytes between an `n`-byte record's data and its trailing length word.
    pub fn pad(self, n: u32) -> u32 {
        match self {
            Framing::Padded => n & 1,
            Framing::Unpadded | Framing::Aws => 0,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Framing::Padded => "SIMH",
            Framing::Unpadded => "SIMH, unpadded",
            Framing::Aws => "AWSTAPE",
        }
    }
}

/// A data record of an image as walked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The file offset of the record's first length word or chunk header.
    pub at: u64,
    /// The file offset and length of each piece of its data, in order: one on a SIMH image,
    /// one for each chunk on an AWSTAPE one.
    pub chunks: Vec<(u64, u32)>,
}

impl Block {
    /// The record's length: its chunks' together.
    pub fn len(&self) -> u64 {
        self.chunks.iter().map(|(_, n)| u64::from(*n)).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// (offset of the data, length) of a record that lies in one piece, as every block a save
    /// tape carries does, being under 64 KB.  One in several chunks is refused, naming `path`.
    pub fn whole(&self, path: &Path) -> io::Result<(u64, u64)> {
        match self.chunks.as_slice() {
            [(off, n)] => Ok((*off, u64::from(*n))),
            _ => Err(invalid(format!(
                "{}: the record at offset {:#x} is in {} chunks ({} bytes), longer than any block a save tape carries",
                path.display(),
                self.at,
                self.chunks.len(),
                self.len()
            ))),
        }
    }
}

/// One record of an image as walked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    Data(Block),
    /// A tape mark: the file offset of its word or header.
    Mark(u64),
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// The walk over an image's records, in the container its name gives, each checked as it is
/// reached.  An image whose records do not chain is refused there (`InvalidData`, naming the
/// file and the offset), and the walk is over.  A reader of one file stops where that file
/// ends, so what lies past it is neither read nor judged.  An empty file is a blank tape.
#[derive(Debug)]
pub struct Walker {
    r: BufReader<File>,
    path: PathBuf,
    size: u64,
    at: u64,
    aws: bool,
    /// Whether a SIMH image pads, once a record of odd length has told.
    padded: Option<bool>,
    /// The tape marks in a row just walked: two or more are an end of volume.
    marks: u32,
    done: bool,
}

impl Walker {
    pub fn open(path: &Path) -> io::Result<Walker> {
        let f = File::open(path)?;
        let size = f.metadata()?.len();
        Ok(Walker {
            r: BufReader::with_capacity(64 * 1024, f),
            path: path.to_path_buf(),
            size,
            at: 0,
            aws: is_aws(path),
            padded: None,
            marks: 0,
            done: false,
        })
    }

    /// The offset just past the last record walked.
    pub fn end(&self) -> u64 {
        self.at
    }

    /// The framing, as far as the walk has gone: a SIMH image with no odd-length record so far
    /// counts as padded, the form the format documents.
    pub fn framing(&self) -> Framing {
        match (self.aws, self.padded) {
            (true, _) => Framing::Aws,
            (false, Some(false)) => Framing::Unpadded,
            (false, _) => Framing::Padded,
        }
    }

    /// The next SIMH record; `None` at the end of the file, at the end-of-medium word, or at
    /// bytes that are no record after an end of volume: filler some captures leave there.
    /// Anywhere else such bytes refuse the image.
    fn simh(&mut self) -> io::Result<Option<Record>> {
        let end_of_volume = self.marks >= 2;
        match self.simh_record() {
            Ok(r) => {
                self.marks = if matches!(r, Some(Record::Mark(_))) { self.marks + 1 } else { 0 };
                Ok(r)
            }
            Err(e) if end_of_volume && e.kind() == io::ErrorKind::InvalidData => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The next SIMH record, or the refusal of what is there instead.
    fn simh_record(&mut self) -> io::Result<Option<Record>> {
        let (at, size) = (self.at, self.size);
        let refuse = |what: String| Err(invalid(format!("{}: {what}", self.path.display())));
        if at >= size {
            return Ok(None);
        }
        if size - at < 4 {
            return refuse(format!("{} stray byte(s) after the last record at offset {at}", size - at));
        }
        let mut w = [0u8; 4];
        self.r.read_exact(&mut w)?;
        let word = u32::from_le_bytes(w);
        if word == 0 {
            self.at += 4;
            return Ok(Some(Record::Mark(at)));
        }
        if word == END_OF_MEDIUM {
            return Ok(None);
        }
        if at == 0 && word > PLAUSIBLE_FIRST_RECORD {
            return refuse(format!("first length word {word:#010x} is not a record length: not a SIMH .tap image"));
        }
        let n = word & LENGTH_MASK;
        if n == 0 {
            return refuse(format!("undecoded SIMH marker {word:#010x} at offset {at}"));
        }
        let past_end = || format!("the {n}-byte record at offset {at} runs past the end of the file ({size} bytes): not a SIMH .tap image, or a truncated one");
        let left = size - at - 4;
        if left < u64::from(n) + 4 {
            return refuse(past_end());
        }
        self.r.seek_relative(i64::from(n))?;
        // what follows the data: the closing word, behind a pad byte if the image pads
        let mut tail = [0u8; 5];
        let got = (left - u64::from(n)).min(4 + u64::from(n & 1)) as usize;
        self.r.read_exact(&mut tail[..got])?;
        let closing = |pad: usize| (pad + 4 <= got).then(|| u32::from_le_bytes([tail[pad], tail[pad + 1], tail[pad + 2], tail[pad + 3]]));
        let pads: &[usize] = match (n & 1, self.padded) {
            (0, _) | (_, Some(false)) => &[0],
            (_, Some(true)) => &[1],
            (_, None) => &[1, 0],
        };
        let Some(&pad) = pads.iter().find(|p| closing(**p).is_some_and(|t| t & LENGTH_MASK == n)) else {
            return match closing(pads[0]) {
                None => refuse(past_end()),
                Some(t) => refuse(format!("the record at offset {at} has header length {n} but trailer {t:#010x}")),
            };
        };
        if n & 1 == 1 {
            self.padded = Some(pad == 1);
        }
        self.r.seek_relative((pad + 4) as i64 - got as i64)?;
        self.at = at + 4 + u64::from(n) + pad as u64 + 4;
        Ok(Some(Record::Data(Block { at, chunks: vec![(at + 4, n)] })))
    }

    /// The next AWSTAPE record, its chunks gathered and every flag accounted for; `None` at the
    /// end of the file.
    fn aws(&mut self) -> io::Result<Option<Record>> {
        let size = self.size;
        // A record begun and not yet closed: its chunks so far.
        let mut open: Option<Block> = None;
        while self.at < size {
            let at = self.at;
            let refuse = |at: u64, what: String| {
                Err(invalid(format!("{}: {what} at offset {at}: not an AWSTAPE .aws image, or a truncated one", self.path.display())))
            };
            if size - at < HEADER as u64 {
                return refuse(at, format!("{} stray byte(s) after the last chunk", size - at));
            }
            let mut h = [0u8; HEADER];
            self.r.read_exact(&mut h)?;
            let h = Header::decode(&h);
            if h.undecoded() {
                return refuse(at, format!("undecoded chunk flags {:02X}{:02X}", h.flags, h.flags2));
            }
            let n = u64::from(h.len);
            let data = at + HEADER as u64;
            if data + n > size {
                return refuse(at, format!("the {n}-byte chunk runs past the end of the file ({size} bytes)"));
            }
            if h.is_mark() {
                if let Some(b) = open {
                    return refuse(at, format!("a tape mark cuts the record begun at offset {}", b.at));
                }
                if n != 0 {
                    return refuse(at, format!("a tape mark carrying {n} bytes"));
                }
                self.at = data;
                return Ok(Some(Record::Mark(at)));
            }
            let mut b = match (open.take(), h.flags & NEW != 0) {
                (None, false) => return refuse(at, format!("the chunk (flags {:02X}) continues a record none began", h.flags)),
                (Some(b), true) => return refuse(at, format!("the chunk begins a record while the one begun at offset {} is open", b.at)),
                (None, true) => Block { at, chunks: Vec::new() },
                (Some(b), false) => b,
            };
            b.chunks.push((data, u32::from(h.len)));
            if h.flags & END != 0 && b.is_empty() {
                return refuse(b.at, "an empty record".to_string());
            }
            self.r.seek_relative(n as i64)?;
            self.at = data + n;
            if h.flags & END != 0 {
                return Ok(Some(Record::Data(b)));
            }
            open = Some(b);
        }
        match open {
            Some(b) => Err(invalid(format!(
                "{}: the record begun here is never closed at offset {}: not an AWSTAPE .aws image, or a truncated one",
                self.path.display(),
                b.at
            ))),
            None => Ok(None),
        }
    }
}

impl Iterator for Walker {
    type Item = io::Result<Record>;

    fn next(&mut self) -> Option<io::Result<Record>> {
        if self.done {
            return None;
        }
        let r = if self.aws { self.aws() } else { self.simh() }.transpose();
        self.done = !matches!(r, Some(Ok(_)));
        r
    }
}

/// `n` bytes of the image file `f` from `off`: a record's data where [`Block::whole`] put it.
pub fn read_data(f: &mut (impl Read + Seek), off: u64, n: usize) -> io::Result<Vec<u8>> {
    let mut v = vec![0u8; n];
    f.seek(SeekFrom::Start(off))?;
    f.read_exact(&mut v)?;
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole walk of `bytes` as an image of that extension: its records, where they end,
    /// and the framing.
    fn walked(tag: &str, ext: &str, bytes: &[u8]) -> io::Result<(Vec<Record>, u64, Framing)> {
        let p = std::env::temp_dir().join(format!("solstice-formats-tape-{tag}-{}.{ext}", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        let mut w = Walker::open(&p).unwrap();
        let records: io::Result<Vec<Record>> = w.by_ref().collect();
        assert!(w.next().is_none(), "nothing follows the end, or a refusal");
        std::fs::remove_file(&p).unwrap();
        Ok((records?, w.end(), w.framing()))
    }

    fn data(at: u64, chunks: &[(u64, u32)]) -> Record {
        Record::Data(Block { at, chunks: chunks.to_vec() })
    }

    /// A SIMH record, with the pad byte or without.
    fn simh(data: &[u8], padded: bool) -> Vec<u8> {
        let n = (data.len() as u32).to_le_bytes();
        let pad = if padded { data.len() % 2 } else { 0 };
        [&n[..], data, &[0u8; 1][..pad], &n[..]].concat()
    }

    #[test]
    fn the_first_odd_record_tells_a_simh_images_framing() {
        for (padded, framing) in [(true, Framing::Padded), (false, Framing::Unpadded)] {
            let p = u64::from(padded);
            let t = [simh(&[1; 4], padded), simh(&[2; 3], padded), vec![0; 4], simh(&[3; 5], padded)].concat();
            let want = vec![data(0, &[(4, 4)]), data(12, &[(16, 3)]), Record::Mark(23 + p), data(27 + p, &[(31 + p, 5)])];
            assert_eq!(walked("odd", "tap", &t).unwrap(), (want.clone(), t.len() as u64, framing));
            // the end-of-medium word ends the walk, whatever follows it
            let end = t.len() as u64;
            assert_eq!(walked("eom", "tap", &[&t[..], &[0xFF; 4], &[7; 9]].concat()).unwrap(), (want, end, framing));
        }
        assert_eq!(walked("even", "tap", &simh(&[1; 4], true)).unwrap().2, Framing::Padded, "nothing tells: the documented form");
        assert_eq!(walked("blank", "tap", &[]).unwrap(), (vec![], 0, Framing::Padded));
        // a flagged length word is its length
        let mut flagged = simh(&[1; 2], true);
        flagged.extend_from_slice(&[2, 0, 0, 0x80, 9, 9, 2, 0, 0, 0x80]);
        assert_eq!(walked("flags", "tap", &flagged).unwrap().0[1], data(10, &[(14, 2)]));
    }

    #[test]
    fn a_simh_image_that_does_not_chain_is_refused_naming_the_offset() {
        let refused = |bytes: &[u8], says: &str| {
            let e = walked("bad", "tap", bytes).unwrap_err();
            assert!(e.kind() == io::ErrorKind::InvalidData && e.to_string().contains(says), "{e}");
        };
        refused(&[simh(&[1; 3], true), simh(&[2; 3], false)].concat(), "3-byte record at offset 12 runs past the end");
        refused(&[simh(&[1; 3], false), simh(&[2; 3], true)].concat(), "record at offset 11 has header length 3 but trailer 0x00000300");
        refused(&[2, 0, 0, 0, 1, 1, 3, 0, 0, 0], "header length 2 but trailer 0x00000003");
        refused(&[9, 0, 0, 0, 1, 2], "runs past the end of the file (6 bytes)");
        refused(&[0, 0, 0, 0, 0, 0, 0, 0x80], "undecoded SIMH marker 0x80000000 at offset 4");
        refused(&[0, 0, 0, 0, 1], "1 stray byte(s) after the last record at offset 4");
        refused(&[0, 0, 0, 9], "not a SIMH .tap image");
    }

    /// Filler after an end of volume ends the walk at the marks, padded image or not; after a
    /// single mark, or inside a file, the same bytes refuse the image.
    #[test]
    fn filler_after_an_end_of_volume_ends_the_walk() {
        let filler = [0xFF, 0xFF, 0, 0].repeat(61); // a "65,535-byte record" past the end
        for (padded, framing) in [(true, Framing::Padded), (false, Framing::Unpadded)] {
            let p = u64::from(padded);
            let tape = [simh(&[1; 3], padded), vec![0; 8]].concat();
            let want = vec![data(0, &[(4, 3)]), Record::Mark(11 + p), Record::Mark(15 + p)];
            for junk in [&filler[..], &[1, 2, 3], &[0, 0, 0, 0x80]] {
                let got = walked("filler", "tap", &[&tape[..], junk].concat()).unwrap();
                assert_eq!(got, (want.clone(), tape.len() as u64, framing), "{junk:?}");
            }
            // an empty file's two marks are an end of volume too, and records still follow them
            let more = [&tape[..], &simh(&[2; 4], padded)[..]].concat();
            assert_eq!(walked("more", "tap", &more).unwrap().0.len(), 4);
            // one mark is the end of a file, not of the volume
            let one = [&simh(&[1; 3], padded)[..], &[0; 4], &filler[..]].concat();
            let e = walked("one", "tap", &one).unwrap_err();
            assert!(e.to_string().contains("65535-byte record") && e.to_string().contains("runs past the end"), "{e}");
        }
    }

    /// A reader that stops before the damage never meets it.
    #[test]
    fn the_walk_judges_no_further_than_it_is_taken() {
        let p = std::env::temp_dir().join(format!("solstice-formats-tape-lazy-{}.tap", std::process::id()));
        std::fs::write(&p, [&simh(&[1; 3], false)[..], &[0; 4], &[0xFF, 0xFF, 0, 0, 1]].concat()).unwrap();
        let mut w = Walker::open(&p).unwrap();
        assert_eq!(w.next().unwrap().unwrap(), data(0, &[(4, 3)]));
        assert_eq!(w.next().unwrap().unwrap(), Record::Mark(11));
        assert_eq!((w.end(), w.framing()), (15, Framing::Unpadded));
        assert!(w.next().unwrap().is_err() && w.next().is_none());
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_walk_gathers_a_chunked_record_and_refuses_a_broken_chain() {
        let mut t = Header::encode(3, 0, NEW | END).to_vec();
        t.extend_from_slice(&[1, 2, 3]);
        t.extend_from_slice(&Header::encode(0, 3, MARK));
        t.extend_from_slice(&Header::encode(2, 0, NEW));
        t.extend_from_slice(&[4, 5]);
        t.extend_from_slice(&Header::encode(1, 2, END));
        t.push(6);
        let two = [(6 + 3 + 6 + 6, 2), (6 + 3 + 6 + 6 + 2 + 6, 1)];
        assert_eq!(walked("aws", "aws", &t).unwrap(), (vec![data(0, &[(6, 3)]), Record::Mark(9), data(15, &two)], t.len() as u64, Framing::Aws));
        let two = Block { at: 15, chunks: two.to_vec() };
        assert_eq!(two.len(), 3);
        assert!(two.whole(Path::new("x.aws")).unwrap_err().to_string().contains("x.aws: the record at offset 0xf is in 2 chunks (3 bytes)"));
        assert_eq!(Block { at: 0, chunks: vec![(6, 3)] }.whole(Path::new("x.aws")).unwrap(), (6, 3));
        t.truncate(t.len() - 1);
        let e = walked("aws-cut", "aws", &t).unwrap_err();
        assert!(e.kind() == io::ErrorKind::InvalidData && e.to_string().contains("runs past the end of the file (29 bytes) at offset 23"), "{e}");
        assert_eq!(walked("aws-blank", "aws", &[]).unwrap(), (vec![], 0, Framing::Aws));
    }

    #[test]
    fn a_header_round_trips_and_an_undefined_flag_is_told() {
        let h = Header::decode(&Header::encode(80, 0, NEW | END));
        assert_eq!(h, Header { len: 80, prev: 0, flags: NEW | END, flags2: 0 });
        assert!(!h.is_mark() && !h.undecoded());
        let m = Header::decode(&Header::encode(0, 80, MARK));
        assert!(m.is_mark() && m.len == 0 && m.prev == 80);
        // a SIMH image's first length word (80) and the EBCDIC "VO" of its VOL1 label, as a header
        assert!(Header::decode(&[0x50, 0, 0, 0, 0xE5, 0xD6]).undecoded());
        assert!(Header::decode(&[1, 0, 0, 0, NEW, 1]).undecoded(), "the second flag byte is always 0");
    }

    #[test]
    fn the_name_decides() {
        assert!(is_aws(Path::new("/m/rpg.aws")) && is_aws(Path::new("RPG.AWS")));
        assert!(!is_aws(Path::new("/m/savsys.tap")) && !is_aws(Path::new("aws")) && !is_aws(Path::new("x.aws.gz")));
    }
}
