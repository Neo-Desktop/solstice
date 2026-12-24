//! A SCSI disk target over a store of 520-byte sectors.
//!
//! A sector is an 8-byte header and 512 bytes of data.  The target transfers blocks of 512
//! bytes (the data alone; a write leaves the header as it was) or of 520 (the whole sector),
//! as MODE SELECT sets the block length; it starts at 512, and a reset of the SCSI bus sets it
//! back to 512 and drops the sense.  Block numbers are sector numbers.
//!
//! A 520-byte block goes whole, its header first, as the sector lies in the store; how a run of
//! them is laid out toward the card's storage is the controller's ([`crate::scsi`]).

use crate::scsi::{sense_reply, Flow, Reply, Sense, Status, Target};

pub const SECTOR: usize = 520;
pub const HEADER: usize = 8;

/// The store could not do it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreError(pub String);

/// Where a disk's sectors are kept.
pub trait BlockStore {
    fn sectors(&self) -> u64;
    fn read(&mut self, lba: u64, into: &mut [u8; SECTOR]) -> Result<(), StoreError>;
    fn write(&mut self, lba: u64, from: &[u8; SECTOR]) -> Result<(), StoreError>;
    /// Every sector zeros (FORMAT UNIT): by default each sector that is not zeros already is
    /// written so.
    fn format(&mut self) -> Result<(), StoreError> {
        let mut sector = [0u8; SECTOR];
        for lba in 0..self.sectors() {
            self.read(lba, &mut sector)?;
            if sector.iter().any(|&b| b != 0) {
                self.write(lba, &[0; SECTOR])?;
            }
        }
        Ok(())
    }
}

/// Sectors in memory; a sector never written reads zeros.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryStore {
    sectors: u64,
    written: std::collections::BTreeMap<u64, Box<[u8; SECTOR]>>,
}

impl MemoryStore {
    pub fn new(sectors: u64) -> MemoryStore {
        MemoryStore { sectors, written: Default::default() }
    }
}

impl BlockStore for MemoryStore {
    fn sectors(&self) -> u64 {
        self.sectors
    }
    fn read(&mut self, lba: u64, into: &mut [u8; SECTOR]) -> Result<(), StoreError> {
        *into = self.written.get(&lba).map_or([0; SECTOR], |s| **s);
        Ok(())
    }
    fn write(&mut self, lba: u64, from: &[u8; SECTOR]) -> Result<(), StoreError> {
        self.written.insert(lba, Box::new(*from));
        Ok(())
    }
    fn format(&mut self) -> Result<(), StoreError> {
        self.written.clear();
        Ok(())
    }
}

/// The block length the target transfers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockLength {
    /// The data alone.
    Data,
    /// The whole sector, header first.
    Sector,
}

impl BlockLength {
    pub fn bytes(self) -> usize {
        match self {
            BlockLength::Data => SECTOR - HEADER,
            BlockLength::Sector => SECTOR,
        }
    }

    fn of(bytes: u32) -> Option<BlockLength> {
        match bytes {
            512 => Some(BlockLength::Data),
            520 => Some(BlockLength::Sector),
            _ => None,
        }
    }
}

/// What the target says it is (INQUIRY): space-padded text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub vendor: [u8; 8],
    pub product: [u8; 16],
    pub revision: [u8; 4],
    /// The vendor-specific bytes after the revision (36-43 of the INQUIRY data).
    pub specific: [u8; 8],
}

impl Identity {
    /// From text, cut or padded with spaces.
    pub fn new(vendor: &str, product: &str, revision: &str) -> Identity {
        fn pad<const N: usize>(s: &str) -> [u8; N] {
            let mut a = [b' '; N];
            for (k, b) in s.bytes().take(N).enumerate() {
                a[k] = b;
            }
            a
        }
        Identity { vendor: pad(vendor), product: pad(product), revision: pad(revision), specific: [b' '; 8] }
    }

    /// The same, with these vendor-specific bytes (cut or padded with spaces).
    pub fn with_specific(mut self, specific: &str) -> Identity {
        self.specific = [b' '; 8];
        for (k, b) in specific.bytes().take(8).enumerate() {
            self.specific[k] = b;
        }
        self
    }
}

pub struct Disk {
    store: Box<dyn BlockStore>,
    identity: Identity,
    block: BlockLength,
    sense: Sense,
}

/// VERIFY's byte-check bit.
const BYTCHK: u8 = 0x02;
const MEDIUM_ERROR: Sense = Sense { key: 3, flags: 0, information: None, asc: 0x11, ascq: 0 };
const OUT_OF_RANGE: Sense = Sense { key: 5, flags: 0, information: None, asc: 0x21, ascq: 0 };
/// The initiator gave fewer bytes than the command covers: aborted, a data phase error.
const SHORT_DATA: Sense = Sense { key: 0x0B, flags: 0, information: None, asc: 0x4B, ascq: 0 };
const BAD_PARAMETER: Sense = Sense { key: 5, flags: 0, information: None, asc: 0x26, ascq: 0 };

impl Disk {
    pub fn new(store: Box<dyn BlockStore>, identity: Identity) -> Disk {
        Disk { store, identity, block: BlockLength::Data, sense: Sense::default() }
    }

    pub fn block_length(&self) -> BlockLength {
        self.block
    }

    pub fn store_mut(&mut self) -> &mut dyn BlockStore {
        self.store.as_mut()
    }

    fn check(&mut self, sense: Sense) -> Reply {
        self.sense = sense;
        Reply { status: Status::CheckCondition, data: Vec::new() }
    }

    /// (block, count) of a READ or WRITE, six or ten bytes long.
    fn extent(cdb: &[u8; 10]) -> (u64, u64) {
        if cdb[0] & 0xE0 == 0x20 {
            (u64::from(u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]])), u64::from(u16::from_be_bytes([cdb[7], cdb[8]])))
        } else {
            (u64::from(u32::from_be_bytes([0, cdb[1] & 0x1F, cdb[2], cdb[3]])), if cdb[4] == 0 { 256 } else { u64::from(cdb[4]) })
        }
    }

    fn read(&mut self, cdb: &[u8; 10]) -> Reply {
        let (lba, count) = Self::extent(cdb);
        if lba + count > self.store.sectors() {
            return self.check(OUT_OF_RANGE);
        }
        let mut data = Vec::with_capacity(count as usize * self.block.bytes());
        let mut sector = [0u8; SECTOR];
        for k in 0..count {
            if self.store.read(lba + k, &mut sector).is_err() {
                return self.check(MEDIUM_ERROR);
            }
            // a 512-byte block is the data alone: the header stays on the medium
            let from = if self.block == BlockLength::Sector { 0 } else { HEADER };
            data.extend_from_slice(&sector[from..]);
        }
        Reply::good(data)
    }

    fn write(&mut self, cdb: &[u8; 10], out: &[u8]) -> Reply {
        let (lba, count) = Self::extent(cdb);
        if lba + count > self.store.sectors() {
            return self.check(OUT_OF_RANGE);
        }
        let n = count as usize;
        // fewer bytes than the blocks take: nothing is written (no zeros made up for the rest)
        if out.len() < self.block.bytes() * n {
            return self.check(SHORT_DATA);
        }
        let take = |from: usize, len: usize| -> Vec<u8> { out[from..from + len].to_vec() };
        let mut sector = [0u8; SECTOR];
        for k in 0..n {
            let done = match self.block {
                BlockLength::Data => self.store.read(lba + k as u64, &mut sector).and_then(|_| {
                    sector[HEADER..].copy_from_slice(&take((SECTOR - HEADER) * k, SECTOR - HEADER));
                    self.store.write(lba + k as u64, &sector)
                }),
                BlockLength::Sector => {
                    sector.copy_from_slice(&take(SECTOR * k, SECTOR));
                    self.store.write(lba + k as u64, &sector)
                }
            };
            if done.is_err() {
                return self.check(MEDIUM_ERROR);
            }
        }
        Reply::good(Vec::new())
    }

    /// VERIFY with its byte check: the blocks sent against the medium's, block by block;
    /// the first that differs ends it with MISCOMPARE, its block number in the sense.
    fn compare(&mut self, cdb: &[u8; 10], out: &[u8]) -> Reply {
        let (lba, count) = Self::extent(cdb);
        if lba + count > self.store.sectors() {
            return self.check(OUT_OF_RANGE);
        }
        let len = self.block.bytes();
        let from = if self.block == BlockLength::Sector { 0 } else { HEADER };
        let mut sector = [0u8; SECTOR];
        for k in 0..count {
            if self.store.read(lba + k, &mut sector).is_err() {
                return self.check(MEDIUM_ERROR);
            }
            let sent = out.get(k as usize * len..(k as usize + 1) * len).unwrap_or(&[]);
            if sent != &sector[from..] {
                return self.check(Sense { key: 0x0E, flags: 0, information: Some((lba + k) as i32), asc: 0x1D, ascq: 0 });
            }
        }
        Reply::good(Vec::new())
    }

    fn inquiry(&self, allocation: u8) -> Reply {
        let mut d = vec![0u8; INQUIRY_LEN];
        d[2] = 1;
        d[4] = (INQUIRY_LEN - 5) as u8;
        d[8..16].copy_from_slice(&self.identity.vendor);
        d[16..32].copy_from_slice(&self.identity.product);
        d[32..36].copy_from_slice(&self.identity.revision);
        d[36..44].copy_from_slice(&self.identity.specific);
        d.truncate(usize::from(allocation));
        Reply::good(d)
    }

    /// MODE SENSE(6): the header, one block descriptor (every sector, the block length) and
    /// page 0 of eight zero bytes.
    fn mode_sense(&self, allocation: u8) -> Reply {
        let blocks = self.store.sectors().min(0xFF_FFFF) as u32;
        let mut d = vec![0x15, 0, 0, 8, 0];
        d.extend_from_slice(&blocks.to_be_bytes()[1..]);
        d.push(0);
        d.extend_from_slice(&(self.block.bytes() as u32).to_be_bytes()[1..]);
        d.extend_from_slice(&[0x00, 8, 0, 0, 0, 0, 0, 0, 0, 0]);
        d.truncate(usize::from(allocation));
        Reply::good(d)
    }

    /// MODE SELECT(6): a block descriptor's length sets the block length.
    fn mode_select(&mut self, cdb: &[u8; 10], out: &[u8]) -> Reply {
        let out = &out[..usize::from(cdb[4]).min(out.len())];
        if out.len() >= 12 && out[3] >= 8 {
            match BlockLength::of(u32::from_be_bytes([0, out[9], out[10], out[11]])) {
                Some(b) => self.block = b,
                None => return self.check(BAD_PARAMETER),
            }
        }
        Reply::good(Vec::new())
    }
}

/// The INQUIRY data's length: OS/400 V2R1's 2507 code asks for 0x88 bytes after a microcode
/// download and takes fewer for the unit failing (what the unit holds past its identity is not
/// known: zeros, a stand-in's choice).
const INQUIRY_LEN: usize = 0x88;

/// The unit's vendor command that takes its microcode (OS/400 V2R1's 2507 code sends it for the
/// system's microcode download request, where V1R1's sends WRITE BUFFER): taken, as that is.
const DOWNLOAD: u8 = 0xC0;

impl Target for Disk {
    fn bus_reset(&mut self) {
        self.block = BlockLength::Data;
        self.sense = Sense::default();
    }
    fn flow(&self, cdb: &[u8; 10]) -> Flow {
        match cdb[0] {
            0x03 | 0x08 | 0x12 | 0x1A | 0x25 | 0x28 | 0x3C => Flow::In,
            0x07 | 0x0A | 0x15 | 0x2A | 0x2E | 0x3B | DOWNLOAD => Flow::Out,
            // FORMAT UNIT with its parameter list (FmtData); VERIFY with its byte check (BytChk)
            0x04 if cdb[1] & 0x10 != 0 => Flow::Out,
            // SEND DIAGNOSTIC with a parameter list
            0x1D if cdb[3] | cdb[4] != 0 => Flow::Out,
            0x2F if cdb[1] & BYTCHK != 0 => Flow::Out,
            _ => Flow::None,
        }
    }

    fn execute(&mut self, cdb: &[u8; 10], out: &[u8]) -> Reply {
        if cdb[0] != 0x03 {
            self.sense = Sense::default();
        }
        match cdb[0] {
            // TEST UNIT READY, REZERO, RESERVE, RELEASE, START/STOP, SEND DIAGNOSTIC, SEEK
            0x00 | 0x01 | 0x16 | 0x17 | 0x1B | 0x1D | 0x2B => Reply::good(Vec::new()),
            // VERIFY: without its byte check a check of the medium, which an image always
            // passes (WRITE AND VERIFY, 0x2E, is a write whose verify part is the same: its byte
            // check would compare what was just written with itself); with it, the data sent
            // compared with the medium
            0x2F if cdb[1] & BYTCHK != 0 => self.compare(cdb, out),
            0x2F => {
                let (lba, count) = Self::extent(cdb);
                if lba + count > self.store.sectors() {
                    return self.check(OUT_OF_RANGE);
                }
                Reply::good(Vec::new())
            }
            0x03 => {
                let r = sense_reply(&self.sense, cdb[4]);
                self.sense = Sense::default();
                r
            }
            0x08 | 0x28 => self.read(cdb),
            0x0A | 0x2A | 0x2E => self.write(cdb, out),
            // FORMAT UNIT: every sector zeros; the defect list sent with it is taken, none kept
            // (a stand-in's choice: the medium has no defects)
            0x04 => match self.store.format() {
                Ok(()) => Reply::good(Vec::new()),
                Err(_) => self.check(MEDIUM_ERROR),
            },
            // REASSIGN BLOCKS: the medium has spare sectors enough (a stand-in's choice)
            0x07 => Reply::good(Vec::new()),
            // WRITE BUFFER (the unit's own microcode, say): taken; READ BUFFER: zeros
            0x3B | DOWNLOAD => Reply::good(Vec::new()),
            0x3C => Reply::good(vec![0; u32::from_be_bytes([0, cdb[6], cdb[7], cdb[8]]) as usize]),
            0x12 => self.inquiry(cdb[4]),
            0x15 => self.mode_select(cdb, out),
            0x1A => self.mode_sense(cdb[4]),
            0x25 => {
                let mut d = (self.store.sectors().saturating_sub(1) as u32).to_be_bytes().to_vec();
                d.extend_from_slice(&(self.block.bytes() as u32).to_be_bytes());
                Reply::good(d)
            }
            _ => self.check(Sense::ILLEGAL_REQUEST),
        }
    }
    fn save(&self, w: &mut solstice_formats::state::Writer) {
        w.bool(self.block == BlockLength::Sector);
        w.put(&self.sense);
    }
    fn load(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.block = if r.bool()? { BlockLength::Sector } else { BlockLength::Data };
        self.sense = r.get()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk() -> Disk {
        let mut store = MemoryStore::new(16);
        let mut s = [0u8; SECTOR];
        for (k, b) in s.iter_mut().enumerate() {
            *b = k as u8;
        }
        store.write(3, &s).unwrap();
        Disk::new(Box::new(store), Identity::new("VENDOR", "DISK", "1"))
    }

    fn cdb(b: &[u8]) -> [u8; 10] {
        let mut c = [0; 10];
        c[..b.len()].copy_from_slice(b);
        c
    }

    #[test]
    fn reads_in_512_byte_blocks_drop_the_header_and_in_520_keep_it() {
        let mut d = disk();
        let r = d.execute(&cdb(&[0x28, 0, 0, 0, 0, 3, 0, 0, 1, 0]), &[]);
        assert_eq!((r.status, r.data.len(), r.data[0]), (Status::Good, 512, 8));
        let mut select = vec![0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 2, 8];
        assert_eq!(d.execute(&cdb(&[0x15, 0, 0, 0, 12, 0]), &select).status, Status::Good);
        assert_eq!(d.block_length(), BlockLength::Sector);
        let r = d.execute(&cdb(&[0x08, 0, 0, 3, 1, 0]), &[]);
        assert_eq!((r.data.len(), r.data[0], r.data[8]), (520, 0, 8), "the header, then the data: the sector whole");
        select[11] = 0x10;
        assert_eq!(d.execute(&cdb(&[0x15, 0, 0, 0, 12, 0]), &select).status, Status::CheckCondition);
        let sense = d.execute(&cdb(&[0x03, 0, 0, 0, 18, 0]), &[]);
        assert_eq!((sense.data[2], sense.data[12]), (5, 0x26));
    }

    #[test]
    fn a_bus_reset_sets_the_block_length_back_to_512() {
        let mut d = disk();
        d.execute(&cdb(&[0x15, 0, 0, 0, 12, 0]), &[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 2, 8]);
        assert_eq!(d.block_length(), BlockLength::Sector);
        d.bus_reset();
        assert_eq!(d.block_length(), BlockLength::Data);
        let r = d.execute(&cdb(&[0x28, 0, 0, 0, 0, 3, 0, 0, 1, 0]), &[]);
        assert_eq!((r.status, r.data.len()), (Status::Good, 512), "the data alone again");
    }

    #[test]
    fn a_run_of_520_byte_blocks_goes_whole_both_ways() {
        let mut d = disk();
        d.execute(&cdb(&[0x15, 0, 0, 0, 12, 0]), &[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 2, 8]);
        let r = d.execute(&cdb(&[0x28, 0, 0, 0, 0, 3, 0, 0, 3, 0]), &[]);
        assert_eq!(r.data.len(), 3 * SECTOR);
        for k in 0..3 {
            let mut x = [0u8; SECTOR];
            d.store_mut().read(3 + k as u64, &mut x).unwrap();
            assert_eq!(&r.data[SECTOR * k..SECTOR * (k + 1)], &x[..], "sector {k} whole, as it lies");
        }
        // written back elsewhere, by WRITE and by WRITE AND VERIFY, the same blocks
        let mut d2 = disk();
        d2.execute(&cdb(&[0x15, 0, 0, 0, 12, 0]), &[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 2, 8]);
        assert_eq!(d2.flow(&cdb(&[0x2E, 0, 0, 0, 0, 7, 0, 0, 3, 0])), Flow::Out);
        d2.execute(&cdb(&[0x2E, 0, 0, 0, 0, 7, 0, 0, 3, 0]), &r.data);
        d2.execute(&cdb(&[0x2A, 0, 0, 0, 0, 10, 0, 0, 3, 0]), &r.data);
        for k in 0..3 {
            let mut x = [0u8; SECTOR];
            d.store_mut().read(3 + k as u64, &mut x).unwrap();
            for at in [7, 10] {
                let mut got = [0u8; SECTOR];
                d2.store_mut().read(at + k as u64, &mut got).unwrap();
                assert_eq!(got, x, "sector {k} at {at}");
            }
        }
    }

    #[test]
    fn writes_go_to_the_store_in_either_block_length() {
        let mut d = disk();
        d.execute(&cdb(&[0x2A, 0, 0, 0, 0, 3, 0, 0, 1, 0]), &[0xEE; 512]);
        let mut s = [0u8; SECTOR];
        d.store_mut().read(3, &mut s).unwrap();
        assert_eq!((s[0], s[7], s[8], s[519]), (0, 7, 0xEE, 0xEE), "the header kept");
        d.execute(&cdb(&[0x15, 0, 0, 0, 12, 0]), &[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 2, 8]);
        d.execute(&cdb(&[0x0A, 0, 0, 5, 1, 0]), &[0x11; 520]);
        d.store_mut().read(5, &mut s).unwrap();
        assert_eq!((s[0], s[519]), (0x11, 0x11));
        // fewer bytes than the block takes: refused, nothing written
        assert_eq!(d.execute(&cdb(&[0x0A, 0, 0, 5, 1, 0]), &[0x22; 100]).status, Status::CheckCondition);
        d.store_mut().read(5, &mut s).unwrap();
        assert_eq!((s[0], s[519]), (0x11, 0x11));
    }

    #[test]
    fn format_unit_takes_its_defect_list_and_leaves_every_sector_zeros() {
        let mut d = disk();
        let fmt = [0x04, 0x18, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(d.flow(&fmt), Flow::Out, "FmtData: a parameter list follows");
        assert_eq!(d.flow(&[0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0]), Flow::None);
        assert_eq!(d.execute(&fmt, &[0, 0, 0, 0]).status, Status::Good);
        let r = d.execute(&[0x08, 0, 0, 3, 1, 0, 0, 0, 0, 0], &[]);
        assert!(r.data.iter().all(|&b| b == 0), "sector 3 is zeros");
        assert_eq!(d.execute(&[0x3B, 0x05, 0, 0, 0, 0, 0, 0x80, 0, 0], &[1; 0x80]).status, Status::Good, "WRITE BUFFER taken");
    }

    #[test]
    fn verify_checks_the_medium_and_with_its_byte_check_compares_the_data_sent() {
        let mut d = disk();
        assert_eq!(d.flow(&[0x2F, 0, 0, 0, 0, 0, 0, 0, 2, 0]), Flow::None);
        assert_eq!(d.execute(&[0x2F, 0, 0, 0, 0, 0, 0, 0, 2, 0], &[]).status, Status::Good, "a medium check");
        let bytchk = [0x2F, BYTCHK, 0, 0, 0, 1, 0, 0, 1, 0];
        assert_eq!(d.flow(&bytchk), Flow::Out);
        let mut medium = d.execute(&[0x28, 0, 0, 0, 0, 1, 0, 0, 1, 0], &[]).data;
        assert_eq!(d.execute(&bytchk, &medium).status, Status::Good, "the same data");
        medium[7] ^= 1;
        assert_eq!(d.execute(&bytchk, &medium).status, Status::CheckCondition);
        let s = d.execute(&[0x03, 0, 0, 0, 18, 0, 0, 0, 0, 0], &[]).data;
        assert_eq!((s[2] & 0x0F, s[12], i32::from_be_bytes([s[3], s[4], s[5], s[6]])), (0x0E, 0x1D, 1), "MISCOMPARE at block 1");
    }

    #[test]
    fn inquiry_mode_sense_and_what_the_disk_does_not_do() {
        let mut d = disk();
        let r = d.execute(&cdb(&[0x12, 0, 0, 0, 36, 0]), &[]);
        assert_eq!((&r.data[8..14], r.data[0]), (&b"VENDOR"[..], 0));
        assert_eq!(d.execute(&cdb(&[0x12, 0, 0, 0, 2, 0]), &[]).data.len(), 2);
        let r = d.execute(&cdb(&[0x1A, 0, 0, 0, 0xFF, 0]), &[]);
        assert_eq!((r.data.len(), &r.data[5..8], &r.data[9..12]), (22, &[0, 0, 16][..], &[0, 2, 0][..]));
        assert_eq!(d.execute(&cdb(&[0x28, 0, 0, 0, 0, 15, 0, 0, 2, 0]), &[]).status, Status::CheckCondition);
        assert_eq!(d.execute(&cdb(&[0xC1]), &[]).status, Status::CheckCondition);
        assert_eq!(d.execute(&cdb(&[0xC0, 0, 0, 0, 0, 0, 0, 0, 0x3D, 0]), &[0; 16]).status, Status::Good, "the microcode download is taken");
    }
}
