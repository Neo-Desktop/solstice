//! The OS/400 V3R2 install tape (CISC), read without a machine: its first file, QFILEIML, and
//! the IML loads in it.
//!
//! **What is on it**:
//! the tape's first file QFILEIML opens with an **IMD1** block (block 0; `+0x0C` u16 = the tape
//! block of the load directory, 2), a copyright block, and the **load directory** (block 2):
//! a header word (`count & 0xFFFFFF` entries) and from `+0x20` entries of 0x20
//! bytes, `u32 load id, u32 first tape block, u32 length in 512-byte pages`.  Each load starts a
//! new block and runs in the file's blocks from there; its length is `pages x 512`.  The loads a
//! D IPL places in main store are three: **80700800** (the VLIC
//! pre-paging bundle), **80700810** (the CAT/MCA page) and **80700820** (the HMC overlay's 64 KB).
//!
//! **The container** is SIMH's `.tap` (`solstice-devices`' tape unit reads the same):
//! `u32 LE length | data | a pad byte when odd | u32 LE length`, a zero word a tape mark; or,
//! for an image named `.aws`, AWSTAPE's ([`solstice_formats::tape`]), each block one chunk.  A
//! labelled tape opens `VOL1 HDR1 HDR2 *` (80-byte records, code page 037): the data of file 1
//! starts after the first tape mark; an unlabelled one starts at record 0.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};

use solstice_devices::dasd::Store;
use std::path::Path;

use solstice_formats::tape as aws;

/// The loads a D IPL places: (id, what).
pub const IML_LOADS: [(u32, &str); 3] = [
    (0x8070_0800, "the VLIC pre-paging bundle (to real 0x60000)"),
    (0x8070_0810, "the CAT/MCA page (to real 0)"),
    (0x8070_0820, "the HMC overlay area (to real 0x10000)"),
];

/// `VOL1` in code page 037.
const VOL1: [u8; 4] = [0xE5, 0xD6, 0xD3, 0xF1];
/// `IMD1` in code page 037.
const IMD1: [u8; 4] = [0xC9, 0xD4, 0xC4, 0xF1];

fn invalid(path: &Path, why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{}: {why}", path.display()))
}

/// One entry of QFILEIML's load directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Load {
    pub id: u32,
    /// The tape block (within QFILEIML) the load starts at.
    pub block: u32,
    /// Its length in 512-byte pages.
    pages: u32,
}

impl Load {
    pub fn len(&self) -> usize {
        self.pages as usize * 512
    }
    pub fn is_empty(&self) -> bool {
        self.pages == 0
    }
}

/// QFILEIML as read from the tape: its blocks (offset and length in the `.tap`), the load
/// directory, and whether the tape carried labels.
pub struct ImlFile {
    file: BufReader<File>,
    path: std::path::PathBuf,
    /// `(file offset of the data, length)` of each block of QFILEIML.
    blocks: Vec<(u64, usize)>,
    pub loads: Vec<Load>,
    pub labelled: bool,
    /// The volume serial, when labelled.
    pub volume: Option<String>,
}

fn word(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

impl ImlFile {
    /// Read the tape at `path`: its first file's blocks, IMD1 and the load directory.
    pub fn open(path: &Path) -> io::Result<ImlFile> {
        let f = File::open(path)?;
        let mut size = f.metadata()?.len();
        let mut r = BufReader::with_capacity(1 << 16, f);
        // walk the records to the end of the first data file
        let mut at = 0u64;
        let mut records: Vec<Option<(u64, usize)>> = Vec::new(); // None = a tape mark
        let mut first80: Option<Vec<u8>> = None;
        let mut marks_seen = 0;
        let mut labelled = None;
        if aws::is_aws(path) {
            // the AWSTAPE walk, every block one chunk
            for rec in aws::walk(path)?.0 {
                match rec {
                    aws::Record::Mark(_) => {
                        records.push(None);
                        marks_seen += 1;
                        match labelled {
                            Some(true) if marks_seen >= 2 => break,
                            Some(false) => break,
                            _ => {}
                        }
                    }
                    aws::Record::Data(c) => {
                        let (off, n) = c.whole().ok_or_else(|| {
                            invalid(path, format!("the record at offset {} is in {} chunks ({} bytes), longer than any block QFILEIML has", c.at(), c.0.len(), c.len()))
                        })?;
                        if records.is_empty() {
                            let mut head = vec![0u8; (n as usize).min(80)];
                            r.seek(SeekFrom::Start(off))?;
                            r.read_exact(&mut head)?;
                            labelled = Some(n == 80 && head[..4] == VOL1);
                            first80 = Some(head);
                        }
                        records.push(Some((off, n as usize)));
                    }
                }
            }
            size = 0; // walked
        }
        while at + 4 <= size {
            let w = word(&mut r)?;
            if w == 0 {
                records.push(None);
                at += 4;
                marks_seen += 1;
                // a labelled tape: data after the first mark, and it ends at the second
                match labelled {
                    Some(true) if marks_seen >= 2 => break,
                    Some(false) => break,
                    _ => continue,
                }
            }
            if w == 0xFFFF_FFFF {
                break;
            }
            let n = (w & 0x00FF_FFFF) as usize;
            if n == 0 || at + 8 + n as u64 > size {
                return Err(invalid(path, format!("not a SIMH .tap image (record word {w:#010x} at offset {at})")));
            }
            if records.is_empty() {
                let mut head = vec![0u8; n.min(80)];
                r.read_exact(&mut head)?;
                labelled = Some(n == 80 && head[..4] == VOL1);
                first80 = Some(head);
                r.seek_relative((n - n.min(80)) as i64 + (n & 1) as i64)?;
            } else {
                r.seek_relative(n as i64 + (n & 1) as i64)?;
            }
            let tail = word(&mut r)?;
            if tail & 0x00FF_FFFF != n as u32 {
                return Err(invalid(path, format!("the record at offset {at} has header length {n} and trailer {tail:#x}")));
            }
            records.push(Some((at + 4, n)));
            at += 8 + n as u64 + (n & 1) as u64;
        }
        let labelled = labelled.unwrap_or(false);
        let data: Vec<(u64, usize)> = if labelled {
            records.iter().skip_while(|r| r.is_some()).skip(1).take_while(|r| r.is_some()).map(|r| r.unwrap()).collect()
        } else {
            records.iter().take_while(|r| r.is_some()).map(|r| r.unwrap()).collect()
        };
        let volume = if labelled {
            first80.as_ref().map(|h| ebcdic(&h[4..10]).trim_end().to_string())
        } else {
            None
        };
        let mut me = ImlFile { file: r, path: path.to_path_buf(), blocks: data, loads: Vec::new(), labelled, volume };
        let imd1 = me.block(0)?;
        if imd1.len() < 0x10 || imd1[..4] != IMD1 {
            return Err(invalid(path, "the first file's block 0 is not IMD1: not a V3R2 install tape's QFILEIML".into()));
        }
        let dirblk = u16::from_be_bytes([imd1[0x0C], imd1[0x0D]]) as usize;
        let dir = me.block(dirblk)?;
        if dir.len() < 0x20 {
            return Err(invalid(path, format!("QFILEIML block {dirblk}, the load directory, is {} bytes", dir.len())));
        }
        let be = |b: &[u8], o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let n = (be(&dir, 0) & 0x00FF_FFFF) as usize;
        if 0x20 + 0x20 * n > dir.len() {
            return Err(invalid(path, format!("the load directory names {n} entries and holds {}", (dir.len() - 0x20) / 0x20)));
        }
        me.loads = (0..n)
            .map(|k| {
                let e = 0x20 + 0x20 * k;
                Load { id: be(&dir, e), block: be(&dir, e + 4), pages: be(&dir, e + 8) }
            })
            .collect();
        Ok(me)
    }

    /// QFILEIML's block `k`.
    pub fn block(&mut self, k: usize) -> io::Result<Vec<u8>> {
        let (off, n) = *self
            .blocks
            .get(k)
            .ok_or_else(|| invalid(&self.path, format!("QFILEIML has {} blocks, not {}", self.blocks.len(), k + 1)))?;
        self.file.seek(SeekFrom::Start(off))?;
        let mut v = vec![0u8; n];
        self.file.read_exact(&mut v)?;
        Ok(v)
    }

    /// QFILEIML's blocks.
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// The load `id`: its blocks from the first, cut at `pages x 512` (the loads tile
    /// the file, each ending in a short block).
    pub fn load(&mut self, id: u32) -> io::Result<Vec<u8>> {
        let l = *self.loads.iter().find(|l| l.id == id).ok_or_else(|| invalid(&self.path, format!("no load {id:08X} in QFILEIML's directory")))?;
        let mut v = Vec::with_capacity(l.len());
        let mut k = l.block as usize;
        while v.len() < l.len() {
            v.extend(self.block(k)?);
            k += 1;
        }
        v.truncate(l.len());
        Ok(v)
    }
}

/// The restored load source's IPL directory (a CISC load-source disk, 520-byte sectors: 8 header
/// bytes, 512 data): the SP's view of a disk IPL.  **IMD1** is SID 0x4300's page 0, which
/// Restore LIC writes last also to **sector 0**, a byte-identical copy -- the SP probably reads
/// it there, as it reads block 0 of a tape; a disk whose restore stopped before that has it only
/// at [`DISK_IMD1_SECTOR`] (directory page 0x9F00 + 0x40).  `+0x0A` u8 the directory's length
/// in pages, `+0x0C` u16 its sector (0x9F41).  The directory: a header word (`count &
/// 0xFFFFFF`), then
/// from `+0x20` entries of 0x20 bytes: `u32 LID, u32 sector, u32 pages, u32 flags` (bit 31 =
/// the load is LZ1-compressed: 80700801's bytes decompress, 80700800's do not carry
/// the bit), then the 6-byte virtual address the load belongs at; the A/B twins differ in LID
/// bit 0x8000 (the licensed internal code ORs SP 0x0A8A's bit in).
pub struct DiskIplDirectory {
    file: Store,
    path: std::path::PathBuf,
    /// The sector IMD1 was read at (0, or [`DISK_IMD1_SECTOR`]).
    pub imd1_sector: u64,
    /// The directory's sector and pages.
    pub at: (u64, u32),
    pub entries: Vec<DiskLoad>,
}

/// One entry of the disk's IPL directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskLoad {
    pub lid: u32,
    pub sector: u32,
    pub pages: u32,
    /// +0x0C: bit 31 = compressed.
    pub flags: u32,
    /// +0x10: the 48-bit virtual address (SID << 16 + offset).
    pub va: u64,
}

impl DiskLoad {
    pub fn compressed(&self) -> bool {
        self.flags & 0x8000_0000 != 0
    }
}

/// The sector of the load source's IMD1 (SID 0x4300, directory page 0x9F00, + 0x40).
pub const DISK_IMD1_SECTOR: u64 = 0x9F40;
/// The load source's sector: 8 header bytes, then 512 data.
pub const DISK_SECTOR: u64 = 520;

impl DiskIplDirectory {
    /// The directory of the load-source image at `path`: IMD1 at sector 0, else at
    /// [`DISK_IMD1_SECTOR`].
    pub fn open(path: &Path) -> io::Result<DiskIplDirectory> {
        let mut d = DiskIplDirectory { file: Store::open(path, false)?, path: path.to_path_buf(), imd1_sector: 0, at: (0, 0), entries: Vec::new() };
        let mut imd1 = d.pages(0, 1)?;
        if imd1[..4] != IMD1 {
            d.imd1_sector = DISK_IMD1_SECTOR;
            imd1 = d.pages(DISK_IMD1_SECTOR, 1)?;
        }
        if imd1[..4] != IMD1 {
            return Err(invalid(path, format!("no IMD1 at sector 0 or {DISK_IMD1_SECTOR:#x}: the disk holds no restored licensed internal code")));
        }
        let (n, at) = (imd1[0x0A] as u32, u16::from_be_bytes([imd1[0x0C], imd1[0x0D]]) as u64);
        d.at = (at, n);
        let dir = d.pages(at, n)?;
        if dir.len() < 0x20 {
            return Err(invalid(path, format!("the IPL directory at sector {at:#x} is {n} pages: IMD1 names no directory")));
        }
        let count = (u32::from_be_bytes([dir[0], dir[1], dir[2], dir[3]]) & 0xFF_FFFF) as usize;
        if 0x20 * (count + 1) > dir.len() {
            return Err(invalid(path, format!("the IPL directory at sector {at:#x} counts {count} entries in {n} pages")));
        }
        let w = |o: usize| u32::from_be_bytes([dir[o], dir[o + 1], dir[o + 2], dir[o + 3]]);
        d.entries = (1..=count)
            .map(|k| {
                let e = 0x20 * k;
                let va = u64::from_be_bytes([0, 0, dir[e + 0x10], dir[e + 0x11], dir[e + 0x12], dir[e + 0x13], dir[e + 0x14], dir[e + 0x15]]);
                DiskLoad { lid: w(e), sector: w(e + 4), pages: w(e + 8), flags: w(e + 0x0C), va }
            })
            .collect();
        Ok(d)
    }

    /// The data of `n` sectors from `at` (the image raw or qcow2).
    fn pages(&mut self, at: u64, n: u32) -> io::Result<Vec<u8>> {
        if (at + n as u64) * DISK_SECTOR > self.file.size()? {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("{}: sectors {at:#x}+{n:#x} lie past the disk's end", self.path.display())));
        }
        let mut v = Vec::with_capacity(n as usize * 512);
        let mut s = [0u8; DISK_SECTOR as usize];
        for i in 0..n as u64 {
            self.file.read_at((at + i) * DISK_SECTOR, &mut s)?;
            v.extend_from_slice(&s[8..]);
        }
        Ok(v)
    }

    /// The directory's entry for `lid`.
    pub fn entry(&self, lid: u32) -> io::Result<DiskLoad> {
        self.entries.iter().find(|e| e.lid == lid).copied().ok_or_else(|| invalid(&self.path, format!("no load {lid:08X} in the disk's IPL directory")))
    }

    /// The load `lid` as it lies: its sectors' data.
    pub fn load(&mut self, lid: u32) -> io::Result<Vec<u8>> {
        let e = self.entry(lid)?;
        self.pages(e.sector as u64, e.pages)
    }

    /// The load `lid` as it goes to storage: decompressed (LZ1) when its entry says so.
    pub fn load_expanded(&mut self, lid: u32) -> io::Result<Vec<u8>> {
        let e = self.entry(lid)?;
        let raw = self.pages(e.sector as u64, e.pages)?;
        if !e.compressed() {
            return Ok(raw);
        }
        crate::lz1::decode_to_length(&raw).map_err(|why| invalid(&self.path, format!("load {lid:08X} (compressed): {why}")))
    }
}

/// Code page 037 to text, for the volume serial (digits, capitals and the blank).
fn ebcdic(b: &[u8]) -> String {
    b.iter()
        .map(|&c| match c {
            0xC1..=0xC9 => (b'A' + (c - 0xC1)) as char,
            0xD1..=0xD9 => (b'J' + (c - 0xD1)) as char,
            0xE2..=0xE9 => (b'S' + (c - 0xE2)) as char,
            0xF0..=0xF9 => (b'0' + (c - 0xF0)) as char,
            _ => ' ',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn rec(out: &mut Vec<u8>, data: &[u8]) {
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        if data.len() & 1 == 1 {
            out.push(0);
        }
        out.extend((data.len() as u32).to_le_bytes());
    }

    /// A labelled tape whose QFILEIML holds IMD1, a copyright block, the directory and two loads.
    #[test]
    fn the_loads_are_read_from_a_labelled_tape() {
        let mut t = Vec::new();
        let mut vol1 = VOL1.to_vec();
        vol1.extend([0xE5, 0xF3, 0xD9, 0xF2, 0x40, 0x40]);
        vol1.resize(80, 0x40);
        rec(&mut t, &vol1);
        rec(&mut t, &[0x40; 80]);
        rec(&mut t, &[0x40; 80]);
        t.extend([0; 4]);
        let mut imd1 = IMD1.to_vec();
        imd1.resize(0x200, 0);
        imd1[0x0C..0x0E].copy_from_slice(&2u16.to_be_bytes());
        rec(&mut t, &imd1);
        rec(&mut t, &[0x40; 0x1FF]);
        let mut dir = vec![0u8; 0x60];
        dir[0..4].copy_from_slice(&0x8000_0002u32.to_be_bytes());
        for (k, (id, blk, pages)) in [(0x8070_0810u32, 3u32, 1u32), (0x8070_0800, 4, 3)].iter().enumerate() {
            let e = 0x20 + 0x20 * k;
            dir[e..e + 4].copy_from_slice(&id.to_be_bytes());
            dir[e + 4..e + 8].copy_from_slice(&blk.to_be_bytes());
            dir[e + 8..e + 12].copy_from_slice(&pages.to_be_bytes());
        }
        rec(&mut t, &dir);
        rec(&mut t, &[0x11; 0x200]);
        rec(&mut t, &[0x22; 0x400]);
        rec(&mut t, &[0x33; 0x200]);
        t.extend([0; 4]);
        rec(&mut t, &[0x40; 80]);
        let p = std::env::temp_dir().join(format!("solstice-v3r2-{}.tap", std::process::id()));
        std::fs::File::create(&p).unwrap().write_all(&t).unwrap();
        let mut f = ImlFile::open(&p).unwrap();
        assert!(f.labelled);
        assert_eq!(f.volume.as_deref(), Some("V3R2"));
        assert_eq!(f.block_count(), 6);
        assert_eq!(f.load(0x8070_0810).unwrap(), vec![0x11; 0x200]);
        let b = f.load(0x8070_0800).unwrap();
        assert_eq!((b.len(), b[0x3FF], b[0x400], b[0x5FF]), (0x600, 0x22, 0x33, 0x33));
        assert!(f.load(0x8070_0820).is_err());
        std::fs::remove_file(&p).unwrap();
    }

    /// The same tape as an AWSTAPE image, every record one chunk: the same loads.
    #[test]
    fn the_loads_are_read_from_a_labelled_awstape_image() {
        use solstice_formats::tape::{Header, END, MARK, NEW};
        let mut t = Vec::new();
        let mut prev = 0u16;
        let mut rec = |t: &mut Vec<u8>, data: &[u8]| {
            t.extend(Header::encode(data.len() as u16, prev, NEW | END));
            t.extend(data);
            prev = data.len() as u16;
        };
        let mut vol1 = VOL1.to_vec();
        vol1.extend([0xE5, 0xF3, 0xD9, 0xF2, 0x40, 0x40]);
        vol1.resize(80, 0x40);
        rec(&mut t, &vol1);
        rec(&mut t, &[0x40; 80]);
        t.extend(Header::encode(0, 80, MARK));
        let rec = |t: &mut Vec<u8>, data: &[u8], prev: u16| {
            t.extend(Header::encode(data.len() as u16, prev, NEW | END));
            t.extend(data);
        };
        let mut imd1 = IMD1.to_vec();
        imd1.resize(0x200, 0);
        imd1[0x0C..0x0E].copy_from_slice(&2u16.to_be_bytes());
        rec(&mut t, &imd1, 0);
        rec(&mut t, &[0x40; 0x1FF], 0x200);
        let mut dir = vec![0u8; 0x60];
        dir[0..4].copy_from_slice(&0x8000_0001u32.to_be_bytes());
        dir[0x20..0x24].copy_from_slice(&0x8070_0810u32.to_be_bytes());
        dir[0x24..0x28].copy_from_slice(&3u32.to_be_bytes());
        dir[0x28..0x2C].copy_from_slice(&1u32.to_be_bytes());
        rec(&mut t, &dir, 0x1FF);
        rec(&mut t, &[0x11; 0x200], 0x60);
        t.extend(Header::encode(0, 0x200, MARK));
        rec(&mut t, &[0x40; 80], 0);
        let p = std::env::temp_dir().join(format!("solstice-v3r2-{}.aws", std::process::id()));
        std::fs::File::create(&p).unwrap().write_all(&t).unwrap();
        let mut f = ImlFile::open(&p).unwrap();
        assert!(f.labelled);
        assert_eq!((f.volume.as_deref(), f.block_count()), (Some("V3R2"), 4));
        assert_eq!(f.load(0x8070_0810).unwrap(), vec![0x11; 0x200]);
        assert!(f.load(0x8070_0800).is_err());
        // a record in two chunks is refused
        let mut two = t[..t.len() - 92].to_vec(); // without the closing mark and the trailing label
        two.extend(Header::encode(1, 0x200, NEW));
        two.push(1);
        two.extend(Header::encode(1, 1, END));
        two.push(2);
        std::fs::File::create(&p).unwrap().write_all(&two).unwrap();
        let e = ImlFile::open(&p).err().expect("a record in two chunks is refused");
        assert!(e.to_string().contains("is in 2 chunks (2 bytes)"), "{e}");
        std::fs::remove_file(&p).unwrap();
    }

    /// A load-source image with IMD1 at 0x9F40, a one-page directory at 0x9F41 and two loads.
    #[test]
    fn the_disk_directory_finds_the_loads_by_lid() {
        let mut img = vec![0u8; 0x9F50 * 520];
        let page = |img: &mut Vec<u8>, at: usize, data: &[u8]| img[at * 520 + 8..at * 520 + 8 + data.len()].copy_from_slice(data);
        let mut imd1 = IMD1.to_vec();
        imd1.resize(0x10, 0);
        imd1[0x0A] = 1;
        imd1[0x0C..0x0E].copy_from_slice(&0x9F41u16.to_be_bytes());
        page(&mut img, 0x9F40, &imd1);
        let mut dir = vec![0u8; 0x60];
        dir[0..4].copy_from_slice(&0x8000_0002u32.to_be_bytes());
        for (k, (id, at, n)) in [(0x8070_0900u32, 0x9F42u32, 2u32), (0x8070_8900, 0x9F44, 1)].iter().enumerate() {
            let e = 0x20 + 0x20 * k;
            dir[e..e + 4].copy_from_slice(&id.to_be_bytes());
            dir[e + 4..e + 8].copy_from_slice(&at.to_be_bytes());
            dir[e + 8..e + 12].copy_from_slice(&n.to_be_bytes());
        }
        page(&mut img, 0x9F41, &dir);
        page(&mut img, 0x9F42, &[0x11; 512]);
        page(&mut img, 0x9F43, &[0x22; 512]);
        page(&mut img, 0x9F44, &[0x33; 512]);
        let p = std::env::temp_dir().join(format!("solstice-v3r2-disk-{}.img", std::process::id()));
        std::fs::File::create(&p).unwrap().write_all(&img).unwrap();
        let mut d = DiskIplDirectory::open(&p).unwrap();
        assert_eq!((d.entries.len(), d.imd1_sector, d.at), (2, DISK_IMD1_SECTOR, (0x9F41, 1)));
        let a = d.load(0x8070_0900).unwrap();
        assert_eq!((a.len(), a[0], a[512]), (1024, 0x11, 0x22));
        assert_eq!(d.load(0x8070_8900).unwrap(), vec![0x33; 512]);
        assert!(d.load(0x8070_0800).is_err());
        // the same disk as a qcow2 image reads the same
        let q = p.with_extension("qcow2");
        let _ = std::fs::remove_file(&q);
        let mut s = Store::create(&q, img.len() as u64, solstice_devices::dasd::Format::Qcow2).unwrap();
        s.write_at(0, &img).unwrap();
        drop(s);
        let mut dq = DiskIplDirectory::open(&q).unwrap();
        assert_eq!((dq.entries.len(), dq.imd1_sector, dq.at), (2, DISK_IMD1_SECTOR, (0x9F41, 1)));
        assert_eq!(dq.load(0x8070_0900).unwrap(), a);
        std::fs::remove_file(&q).unwrap();
        // an IMD1 that names a directory of no pages is refused, not a panic
        img[0x9F40 * 520 + 8 + 0x0A] = 0;
        std::fs::File::create(&p).unwrap().write_all(&img).unwrap();
        assert!(DiskIplDirectory::open(&p).err().unwrap().to_string().contains("names no directory"));
        std::fs::remove_file(&p).unwrap();
        assert!(DiskIplDirectory::open(Path::new("/nonexistent")).is_err());
    }

    /// A directory whose IMD1 names pages past the disk's end is refused, naming them.
    #[test]
    fn a_directory_past_the_disks_end_is_refused() {
        let mut img = vec![0u8; 0x10 * 520];
        let mut imd1 = IMD1.to_vec();
        imd1.resize(0x10, 0);
        imd1[0x0A] = 4;
        imd1[0x0C..0x0E].copy_from_slice(&0x0Eu16.to_be_bytes());
        img[8..8 + imd1.len()].copy_from_slice(&imd1);
        let p = std::env::temp_dir().join(format!("solstice-v3r2-past-{}.img", std::process::id()));
        std::fs::File::create(&p).unwrap().write_all(&img).unwrap();
        let e = DiskIplDirectory::open(&p).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
        assert!(e.to_string().ends_with("sectors 0xe+0x4 lie past the disk's end"), "{e}");
        // a disk shorter than one sector: IMD1 itself lies past it
        std::fs::File::create(&p).unwrap().write_all(&img[..100]).unwrap();
        assert!(DiskIplDirectory::open(&p).err().unwrap().to_string().ends_with("sectors 0x0+0x1 lie past the disk's end"));
        std::fs::remove_file(&p).unwrap();
    }

    /// After a finished restore IMD1 is also at sector 0, which the SP reads first; a load whose
    /// entry carries flag bit 31 is LZ1-compressed (a CISC wrapper: block count 0) and expands
    /// to the length its wrapper declares.
    #[test]
    fn imd1_at_sector_0_and_a_compressed_load() {
        let mut img = vec![0u8; 0x9F50 * 520];
        let page = |img: &mut Vec<u8>, at: usize, data: &[u8]| img[at * 520 + 8..at * 520 + 8 + data.len()].copy_from_slice(data);
        let mut imd1 = IMD1.to_vec();
        imd1.resize(0x10, 0);
        imd1[0x0A] = 1;
        imd1[0x0C..0x0E].copy_from_slice(&0x9F41u16.to_be_bytes());
        page(&mut img, 0, &imd1);
        // one LZ1 block of 4 literal bytes 'ABCD' then the end code (built bit by bit)
        let mut bits: Vec<u8> = Vec::new();
        for b in [0x41u8, 0x42, 0x43, 0x44] {
            bits.push(0);
            bits.extend((0..8).rev().map(|i| (b >> i) & 1));
        }
        bits.push(1);
        bits.extend([0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1]); // k = 3 leading zeros: 8 bits 0xFF
        let mut stream = vec![0u8; (bits.len() + 7) / 8];
        for (i, b) in bits.iter().enumerate() {
            stream[i / 8] |= b << (7 - i % 8);
        }
        let mut blob = Vec::new();
        blob.extend(((0x10 + 12 + stream.len()) as u32).to_be_bytes());
        blob.extend(4u32.to_be_bytes());
        blob.extend([0u8; 8]);
        blob.extend(crate::lz1::MAGIC.to_be_bytes());
        blob.extend(((12 + stream.len()) as u32).to_be_bytes());
        blob.extend(4u32.to_be_bytes());
        blob.extend(&stream);
        page(&mut img, 0x9F42, &blob);
        let mut dir = vec![0u8; 0x40];
        dir[0..4].copy_from_slice(&0x8000_0001u32.to_be_bytes());
        dir[0x20..0x24].copy_from_slice(&0x8070_0801u32.to_be_bytes());
        dir[0x24..0x28].copy_from_slice(&0x9F42u32.to_be_bytes());
        dir[0x28..0x2C].copy_from_slice(&1u32.to_be_bytes());
        dir[0x2C..0x30].copy_from_slice(&0x8000_0000u32.to_be_bytes());
        dir[0x30..0x36].copy_from_slice(&[0, 1, 6, 0, 4, 0]);
        page(&mut img, 0x9F41, &dir);
        let p = std::env::temp_dir().join(format!("solstice-v3r2-lz1-{}.img", std::process::id()));
        std::fs::File::create(&p).unwrap().write_all(&img).unwrap();
        let mut d = DiskIplDirectory::open(&p).unwrap();
        assert_eq!(d.imd1_sector, 0);
        let e = d.entry(0x8070_0801).unwrap();
        assert!(e.compressed() && e.va == 0x0001_0600_0400);
        assert_eq!(d.load(0x8070_0801).unwrap().len(), 512);
        assert_eq!(d.load_expanded(0x8070_0801).unwrap(), b"ABCD");
        std::fs::remove_file(&p).unwrap();
    }
}
