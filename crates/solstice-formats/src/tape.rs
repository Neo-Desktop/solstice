//! The AWSTAPE tape image container (`.aws`): the P/390's, as the Hercules emulator's
//! `tapedev.h` and `awstape.c` document it.  A record is one or more chunks, each behind a
//! 6-byte header:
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
//! The tape unit's other container is SIMH's `.tap` (solstice-devices' `tape`); which of the
//! two a file is, its name says ([`is_aws`]): an image is never guessed at.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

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

/// A record of an image as walked: the file offset and length of each of its chunks' data,
/// in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunks(pub Vec<(u64, u16)>);

impl Chunks {
    /// The record's length: its chunks' together.
    pub fn len(&self) -> u64 {
        self.0.iter().map(|(_, n)| u64::from(*n)).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The file offset of the record's first chunk header.
    pub fn at(&self) -> u64 {
        self.0[0].0 - HEADER as u64
    }

    /// (offset of the data, length) when the record is one chunk -- as every block a save
    /// tape carries is, being under 64 KB; `None` for a record in several.
    pub fn whole(&self) -> Option<(u64, u64)> {
        match self.0.as_slice() {
            [(off, n)] => Some((*off, u64::from(*n))),
            _ => None,
        }
    }
}

/// One record of an image as walked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    Data(Chunks),
    /// A tape mark: the file offset of its header.
    Mark(u64),
}

/// Walk an AWSTAPE image once: every chunk's header read, the chunks of a record gathered,
/// every flag accounted for.  Returns the records and the offset just past the last chunk
/// (the end of the file).  An empty file is a blank tape.  An image whose chunks do not
/// chain is refused (`InvalidData`) naming the offset, rather than guessed at.
pub fn walk(path: &Path) -> io::Result<(Vec<Record>, u64)> {
    let f = File::open(path)?;
    let size = f.metadata()?.len();
    let mut r = BufReader::with_capacity(64 * 1024, f);
    let mut records = Vec::new();
    let mut at = 0u64;
    // A record begun and not yet closed: its chunks so far.
    let mut open: Option<Chunks> = None;
    let refuse = |at: u64, what: String| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: {what} at offset {at}: not an AWSTAPE .aws image, or a truncated one", path.display()),
        )
    };
    while at < size {
        if size - at < HEADER as u64 {
            return Err(refuse(at, format!("{} stray byte(s) after the last chunk", size - at)));
        }
        let mut h = [0u8; HEADER];
        r.read_exact(&mut h)?;
        let h = Header::decode(&h);
        if h.undecoded() {
            return Err(refuse(at, format!("undecoded chunk flags {:02X}{:02X}", h.flags, h.flags2)));
        }
        let n = u64::from(h.len);
        let next = at + HEADER as u64 + n;
        if next > size {
            return Err(refuse(at, format!("the {n}-byte chunk runs past the end of the file ({size} bytes)")));
        }
        if h.is_mark() {
            if let Some(c) = open {
                return Err(refuse(at, format!("a tape mark cuts the record begun at offset {}", c.at())));
            }
            if n != 0 {
                return Err(refuse(at, format!("a tape mark carrying {n} bytes")));
            }
            records.push(Record::Mark(at));
        } else {
            let chunk = (at + HEADER as u64, h.len);
            open = match (open, h.flags & NEW != 0) {
                (None, false) => return Err(refuse(at, format!("the chunk (flags {:02X}) continues a record none began", h.flags))),
                (Some(c), true) => return Err(refuse(at, format!("the chunk begins a record while the one begun at offset {} is open", c.at()))),
                (None, true) => Some(Chunks(vec![chunk])),
                (Some(mut c), false) => {
                    c.0.push(chunk);
                    Some(c)
                }
            };
            if h.flags & END != 0 {
                let c = open.take().unwrap_or(Chunks(vec![chunk]));
                if c.is_empty() {
                    return Err(refuse(c.at(), "an empty record".to_string()));
                }
                records.push(Record::Data(c));
            }
        }
        r.seek_relative(n as i64)?;
        at = next;
    }
    if let Some(c) = open {
        return Err(refuse(c.at(), "the record begun here is never closed".to_string()));
    }
    Ok((records, at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_walk_gathers_a_chunked_record_and_refuses_a_broken_chain() {
        let p = std::env::temp_dir().join(format!("solstice-formats-tape-{}.aws", std::process::id()));
        let mut t = Header::encode(3, 0, NEW | END).to_vec();
        t.extend_from_slice(&[1, 2, 3]);
        t.extend_from_slice(&Header::encode(0, 3, MARK));
        t.extend_from_slice(&Header::encode(2, 0, NEW));
        t.extend_from_slice(&[4, 5]);
        t.extend_from_slice(&Header::encode(1, 2, END));
        t.push(6);
        std::fs::write(&p, &t).unwrap();
        let (records, end) = walk(&p).unwrap();
        assert_eq!(end, t.len() as u64);
        let two = Chunks(vec![(6 + 3 + 6 + 6, 2), (6 + 3 + 6 + 6 + 2 + 6, 1)]);
        assert_eq!(records, [Record::Data(Chunks(vec![(6, 3)])), Record::Mark(9), Record::Data(two.clone())]);
        assert_eq!((two.len(), two.at(), two.whole()), (3, 15, None));
        assert_eq!(Chunks(vec![(6, 3)]).whole(), Some((6, 3)));
        t.truncate(t.len() - 1);
        std::fs::write(&p, &t).unwrap();
        let e = walk(&p).unwrap_err();
        assert!(e.kind() == io::ErrorKind::InvalidData && e.to_string().contains("runs past the end of the file (29 bytes) at offset 23"), "{e}");
        std::fs::write(&p, b"").unwrap();
        assert_eq!(walk(&p).unwrap(), (vec![], 0));
        std::fs::remove_file(&p).unwrap();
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
