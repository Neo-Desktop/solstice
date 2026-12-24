//! The tape-archive container (POSIX ustar) a machine's snapshot and its problem package are
//! written in, written and read here so that any host's `tar` opens them and the machine needs
//! no archiver of its own.
//!
//! Only what the machine writes is read back: regular files and directories, a name of up to
//! 255 bytes (split at a `/` into the header's prefix and name fields), a member under 8 GiB.
//! A member's mode and modification time are written as given; the owner is 0/0 with no names.
//! The archive ends with the two zero blocks the format requires.

use std::io::{self, Read, Write};

/// The format's block.
pub const BLOCK: usize = 512;
/// The largest member the size field's eleven octal digits can say: 8 GiB - 1.
pub const MAX_MEMBER: u64 = (1 << 33) - 1;

/// What one member is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// Any other type flag, read and skipped.
    Other(u8),
}

/// One member's header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub name: String,
    pub size: u64,
    pub mode: u32,
    /// Seconds since the epoch.
    pub mtime: u64,
    pub kind: Kind,
}

fn invalid(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// The octal field `v` in `n` bytes: `n - 1` digits and a NUL.
fn octal(field: &mut [u8], v: u64) -> io::Result<()> {
    let digits = field.len() - 1;
    let s = format!("{v:0digits$o}");
    if s.len() > digits {
        return Err(invalid(format!("{v} does not fit a {digits}-digit tar field")));
    }
    field[..digits].copy_from_slice(s.as_bytes());
    field[digits] = 0;
    Ok(())
}

/// Split `name` into the header's (prefix, name): the name field holds 100 bytes, the prefix
/// 155, joined by a `/` that is in neither.
fn split_name(name: &str) -> io::Result<(&str, &str)> {
    let b = name.as_bytes();
    if b.is_empty() || b.contains(&0) {
        return Err(invalid(format!("tar member name {name:?} is empty or holds a NUL")));
    }
    if b.len() <= 100 {
        return Ok(("", name));
    }
    // the last '/' that leaves at most 100 bytes after it and at most 155 before it
    for (i, &c) in b.iter().enumerate().rev() {
        if c == b'/' && b.len() - i - 1 <= 100 && i <= 155 && i > 0 && i + 1 < b.len() {
            return Ok((&name[..i], &name[i + 1..]));
        }
    }
    Err(invalid(format!("tar member name {name:?} is too long for ustar")))
}

/// One ustar header block.
pub fn header_block(h: &Header) -> io::Result<[u8; BLOCK]> {
    if h.size > MAX_MEMBER {
        return Err(invalid(format!("tar member {} is {} bytes, over ustar's {MAX_MEMBER}", h.name, h.size)));
    }
    let mut b = [0u8; BLOCK];
    let (prefix, name) = split_name(&h.name)?;
    b[..name.len()].copy_from_slice(name.as_bytes());
    octal(&mut b[100..108], u64::from(h.mode & 0o7777))?;
    octal(&mut b[108..116], 0)?;
    octal(&mut b[116..124], 0)?;
    octal(&mut b[124..136], if h.kind == Kind::File { h.size } else { 0 })?;
    octal(&mut b[136..148], h.mtime)?;
    b[156] = match h.kind {
        Kind::File => b'0',
        Kind::Dir => b'5',
        Kind::Other(c) => c,
    };
    b[257..263].copy_from_slice(b"ustar\0");
    b[263..265].copy_from_slice(b"00");
    b[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    // the checksum: every byte summed with the field itself read as spaces; six digits, NUL, space
    b[148..156].copy_from_slice(b"        ");
    let sum: u32 = b.iter().map(|&c| u32::from(c)).sum();
    octal(&mut b[148..155], u64::from(sum))?;
    b[155] = b' ';
    Ok(b)
}

fn field_str(f: &[u8]) -> String {
    let end = f.iter().position(|&c| c == 0).unwrap_or(f.len());
    String::from_utf8_lossy(&f[..end]).into_owned()
}

fn field_octal(f: &[u8], what: &str) -> io::Result<u64> {
    let s = field_str(f);
    let t = s.trim_matches(|c: char| c == ' ' || c == '\0');
    if t.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(t, 8).map_err(|_| invalid(format!("tar header's {what} field {s:?} is not octal")))
}

/// Parse a header block; `None` for a zero block (the archive's end).
pub fn parse_header(b: &[u8; BLOCK]) -> io::Result<Option<Header>> {
    if b.iter().all(|&c| c == 0) {
        return Ok(None);
    }
    let want = field_octal(&b[148..156], "checksum")?;
    let sum: u64 = b.iter().enumerate().map(|(i, &c)| if (148..156).contains(&i) { 32 } else { u64::from(c) }).sum();
    if sum != want {
        return Err(invalid(format!("tar header checksum {want:o} but the block sums to {sum:o}")));
    }
    let name = field_str(&b[..100]);
    let prefix = if &b[257..262] == b"ustar" { field_str(&b[345..500]) } else { String::new() };
    let name = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
    let kind = match b[156] {
        b'0' | 0 => Kind::File,
        b'5' => Kind::Dir,
        c => Kind::Other(c),
    };
    Ok(Some(Header {
        name,
        size: field_octal(&b[124..136], "size")?,
        mode: field_octal(&b[100..108], "mode")? as u32,
        mtime: field_octal(&b[136..148], "mtime")?,
        kind,
    }))
}

fn padding(size: u64) -> usize {
    ((BLOCK as u64 - size % BLOCK as u64) % BLOCK as u64) as usize
}

/// A ustar archive being written to `W`.
pub struct Writer<W: Write> {
    w: W,
    /// Bytes written so far.
    pub written: u64,
}

impl<W: Write> Writer<W> {
    pub fn new(w: W) -> Self {
        Writer { w, written: 0 }
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.w.write_all(b)?;
        self.written += b.len() as u64;
        Ok(())
    }

    /// A directory member (`name` without its trailing `/`).
    pub fn dir(&mut self, name: &str, mode: u32, mtime: u64) -> io::Result<()> {
        let name = format!("{}/", name.trim_end_matches('/'));
        let b = header_block(&Header { name, size: 0, mode, mtime, kind: Kind::Dir })?;
        self.put(&b)
    }

    /// A regular file member holding `data`.
    pub fn file(&mut self, name: &str, mode: u32, mtime: u64, data: &[u8]) -> io::Result<()> {
        let b = header_block(&Header { name: name.to_string(), size: data.len() as u64, mode, mtime, kind: Kind::File })?;
        self.put(&b)?;
        self.put(data)?;
        self.put(&[0u8; BLOCK][..padding(data.len() as u64)])
    }

    /// A regular file member of `size` bytes read from `src`; fewer bytes than that is an error.
    pub fn file_from(&mut self, name: &str, mode: u32, mtime: u64, size: u64, src: &mut dyn Read) -> io::Result<()> {
        let b = header_block(&Header { name: name.to_string(), size, mode, mtime, kind: Kind::File })?;
        self.put(&b)?;
        let mut left = size;
        let mut buf = vec![0u8; 1 << 16];
        while left > 0 {
            let n = (buf.len() as u64).min(left) as usize;
            src.read_exact(&mut buf[..n])?;
            self.put(&buf[..n])?;
            left -= n as u64;
        }
        self.put(&[0u8; BLOCK][..padding(size)])
    }

    /// The two zero blocks that end the archive; the writer back.
    pub fn finish(mut self) -> io::Result<W> {
        self.put(&[0u8; 2 * BLOCK])?;
        self.w.flush()?;
        Ok(self.w)
    }
}

/// A ustar archive being read from `R`, one member at a time.
pub struct Reader<R: Read> {
    r: R,
    /// The current member's unread data and padding.
    left: u64,
    pad: usize,
    done: bool,
}

impl<R: Read> Reader<R> {
    pub fn new(r: R) -> Self {
        Reader { r, left: 0, pad: 0, done: false }
    }

    fn skip(&mut self, mut n: u64) -> io::Result<()> {
        let mut buf = [0u8; 8192];
        while n > 0 {
            let k = (buf.len() as u64).min(n) as usize;
            self.r.read_exact(&mut buf[..k])?;
            n -= k as u64;
        }
        Ok(())
    }

    /// The next member's header, skipping whatever of the last one was not read; `None` at the
    /// archive's end.
    pub fn next_header(&mut self) -> io::Result<Option<Header>> {
        if self.done {
            return Ok(None);
        }
        let rest = self.left + self.pad as u64;
        self.skip(rest)?;
        self.left = 0;
        self.pad = 0;
        let mut b = [0u8; BLOCK];
        self.r.read_exact(&mut b)?;
        match parse_header(&b)? {
            None => {
                self.done = true;
                Ok(None)
            }
            Some(h) => {
                if h.kind == Kind::File || matches!(h.kind, Kind::Other(_)) {
                    self.left = h.size;
                    self.pad = padding(h.size);
                }
                Ok(Some(h))
            }
        }
    }

    /// The current member's data, whole.  The header's size is not taken on trust: the memory
    /// grows with what the archive holds, and one cut short of its size is an error.
    pub fn read_data(&mut self) -> io::Result<Vec<u8>> {
        let mut v = Vec::with_capacity(self.left.min(1 << 16) as usize);
        self.copy_data(&mut v)?;
        Ok(v)
    }

    /// The current member's data, copied to `out`.
    pub fn copy_data(&mut self, out: &mut dyn Write) -> io::Result<()> {
        let mut buf = vec![0u8; 1 << 16];
        while self.left > 0 {
            let n = (buf.len() as u64).min(self.left) as usize;
            self.r.read_exact(&mut buf[..n])?;
            out.write_all(&buf[..n])?;
            self.left -= n as u64;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut w = Writer::new(Vec::new());
        w.file("README.txt", 0o644, 1_700_000_000, b"first\n").unwrap();
        w.dir("report", 0o755, 1_700_000_000).unwrap();
        w.file("report/state.txt", 0o644, 1_700_000_001, &vec![b'x'; 1000]).unwrap();
        w.file("empty", 0o600, 0, b"").unwrap();
        let long = format!("{}/{}", "d".repeat(120), "f".repeat(90));
        w.file(&long, 0o644, 5, &[1, 2, 3]).unwrap();
        let bin: Vec<u8> = (0..70_000u32).map(|i| (i * 7 % 251) as u8).collect();
        w.file_from("machine.state", 0o644, 9, bin.len() as u64, &mut &bin[..]).unwrap();
        w.finish().unwrap()
    }

    /// What is written reads back member for member: names (a long one split across the prefix),
    /// sizes, modes, times, kinds and the bytes, and the archive is whole blocks.
    #[test]
    fn a_written_archive_reads_back() {
        let t = sample();
        assert_eq!(t.len() % BLOCK, 0);
        let mut r = Reader::new(&t[..]);
        let mut got = Vec::new();
        while let Some(h) = r.next_header().unwrap() {
            let data = r.read_data().unwrap();
            got.push((h, data));
        }
        assert_eq!(got.len(), 6);
        assert_eq!(got[0].0.name, "README.txt");
        assert_eq!(got[0].1, b"first\n");
        assert_eq!(got[1].0.kind, Kind::Dir);
        assert_eq!(got[1].0.name, "report/");
        assert_eq!(got[2].1.len(), 1000);
        assert_eq!(got[2].0.mtime, 1_700_000_001);
        assert_eq!(got[3].0.mode, 0o600);
        assert!(got[3].1.is_empty());
        assert_eq!(got[4].0.name.len(), 211);
        assert_eq!(got[4].1, vec![1, 2, 3]);
        assert_eq!(got[5].1.len(), 70_000);
        assert_eq!(got[5].1[69_999], (69_999u32 * 7 % 251) as u8);
    }

    /// A member skipped unread does not lose the next one; a damaged header is refused.
    #[test]
    fn skipping_and_damage() {
        let t = sample();
        let mut r = Reader::new(&t[..]);
        let mut names = Vec::new();
        while let Some(h) = r.next_header().unwrap() {
            names.push(h.name);
        }
        assert_eq!(names.len(), 6);
        let mut bad = t.clone();
        bad[10] ^= 1;
        assert!(Reader::new(&bad[..]).next_header().is_err());
    }

    /// A header asking for all the size field can say (64 GiB) in an archive that ends after one
    /// block is refused as cut short, without the memory asked for first.
    #[test]
    fn a_size_the_archive_does_not_hold_is_an_error() {
        let mut w = Writer::new(Vec::new());
        w.file("manifest.json", 0o644, 0, b"{}").unwrap();
        let mut t = w.finish().unwrap();
        t[124..136].copy_from_slice(b"777777777777");
        t[148..156].fill(b' ');
        let sum: u32 = t[..BLOCK].iter().map(|c| u32::from(*c)).sum();
        t[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut r = Reader::new(&t[..]);
        assert_eq!(r.next_header().unwrap().unwrap().size, (1 << 36) - 1);
        assert_eq!(r.read_data().unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    /// A name no split fits, and a member over the size field, are refused, not truncated.
    #[test]
    fn refusals() {
        let mut w = Writer::new(Vec::new());
        assert!(w.file(&"x".repeat(101), 0o644, 0, b"").is_err());
        let h = Header { name: "big".into(), size: MAX_MEMBER + 1, mode: 0o644, mtime: 0, kind: Kind::File };
        assert!(header_block(&h).is_err());
    }

    /// The host's own `tar` (when there is one) lists the members in order and extracts each
    /// byte for byte.
    #[test]
    fn the_hosts_tar_reads_it() {
        use solstice_host::tool::Tool;
        if Tool::Tar.command().arg("--version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("solstice-tar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("out")).unwrap();
        let path = dir.join("t.tar");
        std::fs::write(&path, sample()).unwrap();
        let list = Tool::Tar.command().arg("-tf").arg(&path).output().unwrap();
        assert!(list.status.success());
        let names: Vec<String> = String::from_utf8_lossy(&list.stdout).lines().map(str::to_string).collect();
        assert_eq!(names[0], "README.txt");
        assert_eq!(names[5], "machine.state");
        assert_eq!(names.len(), 6);
        let x = Tool::Tar.command().arg("-xf").arg(&path).arg("-C").arg(dir.join("out")).status().unwrap();
        assert!(x.success());
        let t = sample();
        let mut r = Reader::new(&t[..]);
        while let Some(h) = r.next_header().unwrap() {
            let data = r.read_data().unwrap();
            if h.kind == Kind::File {
                assert_eq!(std::fs::read(dir.join("out").join(&h.name)).unwrap(), data, "{}", h.name);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
