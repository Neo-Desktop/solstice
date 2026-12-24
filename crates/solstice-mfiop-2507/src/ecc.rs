//! The storage's check bits: a byte beside each halfword, and the registers of the logic that
//! makes and checks them.
//!
//! The byte beside a halfword holds six check bits (bits 7-2) and two spare bits (1-0).  The
//! spare bits stand in for one pair of the halfword's 22 other bits, the pair `401005` names:
//! pair `k` (0-7) is data bits `15 - 2k` and `14 - 2k`, pair `k` (8-10) is check bits
//! `7 - 2(k - 8)` and `6 - 2(k - 8)`; any other value names none.  Whatever is written, the
//! named pair is read from the spare bits, so storage with one failing pair of bits can be
//! steered round it.
//!
//! The check bits are a single-error-correcting, double-error-detecting code of the sixteen
//! data bits; a stand-in's choice: which data bits each check bit covers (any such code serves
//! the card's code; the one here gives each data bit three check bits).
//!
//! | register | what |
//! |---|---|
//! | `401001` bits 0-3 (the board's control byte) | bit 3: a write makes the check bits from the data; clear, a write stores `401003` as the halfword's byte.  Bit 1: a read checks the halfword and corrects a single bit in error |
//! | `401003` | the check byte: what a write stores when bit 3 is clear; a read of storage loads it with the halfword's byte |
//! | `401005` | the pair the spare bits stand in for |
//! | `40100D` | bit 0: an error that cannot be corrected was read; bit 1: an error was corrected; each dropped by writing it.  Bit 2 holds what is written: an error read then requests level 7 |
//! | `40100F` | two bits that hold what is written; when either is set a corrected halfword is written back to storage (a stand-in's choice: which of the two does it is not known) |
//! | `401011` | the count of errors corrected (it wraps); it holds what is written |
//!
//! Storage written by the card's devices (not by the processor) has its check bits made from
//! the data.

use crate::NotModelled;
use solstice_cpu_m68k::Size;

pub const CHECK: u32 = 0x40_1003;
pub const STEER: u32 = 0x40_1005;
pub const STATUS: u32 = 0x40_100D;
pub const WRITE_BACK: u32 = 0x40_100F;
pub const COUNT: u32 = 0x40_1011;
pub const REGISTERS: [u32; 5] = [CHECK, STEER, STATUS, WRITE_BACK, COUNT];

/// What `401005` holds at power on: a stand-in's choice of no pair (the card's code reads it
/// only to tell whether it names one).
pub const NO_PAIR: u8 = 0xFF;

/// `401001`: a write makes the check bits.
pub const MODE_MAKE: u8 = 1 << 3;
/// `401001`: a read checks and corrects.
pub const MODE_CHECK: u8 = 1 << 1;

pub const UNCORRECTABLE: u8 = 1 << 0;
pub const CORRECTED: u8 = 1 << 1;
pub const REPORT: u8 = 1 << 2;

/// The check bits each data bit (0-15) is covered by, bit 0 = check bit 2 of the byte.
const COLUMNS: [u8; 16] = [0x07, 0x0B, 0x0D, 0x0E, 0x13, 0x15, 0x16, 0x19, 0x1A, 0x1C, 0x23, 0x25, 0x26, 0x29, 0x2A, 0x2C];

const fn table(high: bool) -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut v = 0;
    while v < 256 {
        let mut c = 0;
        let mut i = 0;
        while i < 8 {
            if v >> i & 1 != 0 {
                c ^= COLUMNS[i + if high { 8 } else { 0 }];
            }
            i += 1;
        }
        t[v] = c;
        v += 1;
    }
    t
}

const LOW: [u8; 256] = table(false);
const HIGH: [u8; 256] = table(true);

/// The six check bits of a halfword.
pub fn code(data: u16) -> u8 {
    LOW[usize::from(data as u8)] ^ HIGH[usize::from(data >> 8)]
}

/// Where the spare bits stand in: the shift of the pair in the data or in the byte.
#[derive(Clone, Copy)]
enum Pair {
    Data(u32),
    Check(u32),
    None,
}

#[derive(Clone, Debug)]
pub struct CheckBits {
    /// The byte register `401003` holds, unless `pending` stands in for it.
    register: u8,
    /// The data of the last halfword a read found with nothing planted: the register holds the
    /// byte the logic makes from it, made only when the register is looked at (it is looked at
    /// seldom, and storage is read all the time).  Not state: [`CheckBits::register`] settles it.
    pending: Option<u16>,
    mode: u8,
    steer: u8,
    status: u8,
    write_back: u8,
    count: u8,
    /// The byte beside each halfword.
    bits: Vec<u8>,
    /// The data each byte was stored with: a halfword found different was written by a device.
    written: Vec<u16>,
    /// A level-7 request not yet taken.
    raised: bool,
    /// Halfwords whose byte is not the one the logic makes from their data, under the steering
    /// that stands ([`CheckBits::make`]): bytes the processor stored with bit 3 of `401001`
    /// clear, or made under other steering.  Not state: derived from the bytes, the data they
    /// were stored with and the steering.
    planted: Vec<bool>,
    /// How many halfwords are planted.  With none, every read finds its byte made from its data:
    /// nothing to correct, count or report, and the register takes the byte the logic makes.
    planted_count: usize,
}

/// Equal when the registers and the bytes are: a pending register equals the byte it makes.
impl PartialEq for CheckBits {
    fn eq(&self, o: &CheckBits) -> bool {
        (self.register(), self.mode, self.steer, self.status, self.write_back, self.count, self.raised)
            == (o.register(), o.mode, o.steer, o.status, o.write_back, o.count, o.raised)
            && self.bits == o.bits
            && self.written == o.written
    }
}

impl Eq for CheckBits {}

impl CheckBits {
    pub fn new(storage_bytes: u32) -> CheckBits {
        let n = storage_bytes as usize / 2;
        // zero data with a zero byte: what the logic makes, with no pair steered
        CheckBits { register: 0, pending: None, mode: 0, steer: NO_PAIR, status: 0, write_back: 0, count: 0, bits: vec![0; n], written: vec![0; n], raised: false, planted: vec![false; n], planted_count: 0 }
    }

    /// The register `401003` as it stands.
    fn register(&self) -> u8 {
        self.pending.map_or(self.register, |d| self.make(d))
    }

    /// The register made from a pending halfword, before what it depends on changes.
    fn settle(&mut self) {
        self.register = self.register();
        self.pending = None;
    }

    /// The low four bits of the board's control byte `401001`.
    pub fn set_mode(&mut self, mode: u8) {
        self.mode = mode & 0x0F;
    }

    /// An error was read while bit 2 of `40100D` was set and the level-7 request is not taken.
    pub fn requesting(&self) -> bool {
        self.raised
    }

    /// The processor took the level-7 request.
    pub fn taken(&mut self) {
        self.raised = false;
    }

    fn pair(&self) -> Pair {
        match self.steer {
            k @ 0..=7 => Pair::Data(14 - 2 * u32::from(k)),
            k @ 8..=10 => Pair::Check(6 - 2 * u32::from(k - 8)),
            _ => Pair::None,
        }
    }

    /// The byte a write that makes the check bits stores beside `data`.
    pub fn make(&self, data: u16) -> u8 {
        let c = code(data) << 2;
        c | match self.pair() {
            Pair::Data(s) => (data >> s) as u8 & 3,
            Pair::Check(s) => c >> s & 3,
            Pair::None => 0,
        }
    }

    /// The data and the six check bits as read, the spare bits standing in for their pair.
    fn as_read(&self, data: u16, byte: u8) -> (u16, u8) {
        match self.pair() {
            Pair::Data(s) => ((data & !(3 << s)) | u16::from(byte & 3) << s, byte >> 2),
            Pair::Check(s) => (data, ((byte & !(3 << s)) | (byte & 3) << s) >> 2),
            Pair::None => (data, byte >> 2),
        }
    }

    fn halfword(ram: &[u8], h: usize) -> u16 {
        u16::from_be_bytes([ram[2 * h], ram[2 * h + 1]])
    }

    /// The byte beside halfword `h`, made afresh if a device has written the data since.
    fn byte(&mut self, ram: &[u8], h: usize) -> u8 {
        let d = Self::halfword(ram, h);
        if self.written[h] != d {
            self.written[h] = d;
            self.bits[h] = self.make(d);
            self.set_planted(h, false);
        }
        self.bits[h]
    }

    /// Every halfword a device wrote since its byte was made gets its byte, made under the
    /// steering that stands: what the logic made as the device wrote it.  Done before the
    /// steering changes, so that a byte made later, when the halfword is first looked at, is
    /// always made under the steering it was written under.
    fn bring_up(&mut self, ram: &[u8]) {
        for h in 0..self.written.len() {
            let d = Self::halfword(ram, h);
            if self.written[h] != d {
                self.written[h] = d;
                self.bits[h] = self.make(d);
            }
        }
    }

    fn set_planted(&mut self, h: usize, planted: bool) {
        if self.planted[h] != planted {
            self.planted[h] = planted;
            if planted {
                self.planted_count += 1;
            } else {
                self.planted_count -= 1;
            }
        }
    }

    /// Which halfwords are planted, counted again over the whole storage (after the steering
    /// changes or a snapshot is loaded).
    fn recount(&mut self) {
        let mut n = 0;
        for h in 0..self.bits.len() {
            let p = self.bits[h] != self.make(self.written[h]);
            self.planted[h] = p;
            n += usize::from(p);
        }
        self.planted_count = n;
    }

    /// A read by the processor of `size` at `addr` (in storage).
    #[inline(always)]
    pub fn read_storage(&mut self, ram: &mut [u8], addr: u32, size: Size) -> u32 {
        if self.planted_count != 0 {
            return self.read_checked(ram, addr, size);
        }
        // every byte is the one the logic makes from its data (a device's write is made afresh
        // too): a checked read finds nothing, and the register takes the last halfword's byte
        // -- the bytes and their record are brought up when next looked at, or before the
        // steering changes
        let a = addr as usize;
        let (value, last) = match size {
            Size::Byte => (u32::from(ram[a]), a / 2),
            Size::Word => (u32::from(u16::from_be_bytes([ram[a], ram[a + 1]])), (a + 1) / 2),
            Size::Long => (u32::from_be_bytes([ram[a], ram[a + 1], ram[a + 2], ram[a + 3]]), (a + 3) / 2),
        };
        self.pending = Some(Self::halfword(ram, last));
        value
    }

    /// A read with a planted halfword somewhere: each halfword read is checked.
    #[inline(never)]
    fn read_checked(&mut self, ram: &mut [u8], addr: u32, size: Size) -> u32 {
        let n = size.bytes();
        self.pending = None;
        let mut value = 0u32;
        let mut h = addr as usize / 2;
        while 2 * h < (addr + n) as usize {
            let byte = self.byte(ram, h);
            self.register = byte;
            let (mut data, check) = self.as_read(Self::halfword(ram, h), byte);
            if self.mode & MODE_CHECK != 0 {
                let syndrome = code(data) ^ check;
                if syndrome != 0 {
                    let bit = COLUMNS.iter().position(|&c| c == syndrome);
                    if bit.is_some() || syndrome.count_ones() == 1 {
                        if let Some(i) = bit {
                            data ^= 1 << i;
                        }
                        self.count = self.count.wrapping_add(1);
                        self.status |= CORRECTED;
                        if self.write_back != 0 {
                            ram[2 * h..2 * h + 2].copy_from_slice(&data.to_be_bytes());
                            self.written[h] = data;
                            self.bits[h] = self.make(data);
                            self.set_planted(h, false);
                        }
                    } else {
                        self.status |= UNCORRECTABLE;
                    }
                    self.raised |= self.status & REPORT != 0;
                }
            }
            for (k, b) in data.to_be_bytes().into_iter().enumerate() {
                let a = (2 * h + k) as u32;
                if (addr..addr + n).contains(&a) {
                    value = value << 8 | u32::from(b);
                }
            }
            h += 1;
        }
        value
    }

    /// `len` bytes from `addr` as a DMA channel fetches them: `false` if a halfword has an error
    /// the check bits cannot correct (then bit 0 of `40100D` is set).  Single errors are
    /// corrected on the way and not counted.
    pub fn fetch(&mut self, ram: &[u8], addr: u32, len: usize) -> bool {
        if len == 0 || self.mode & MODE_CHECK == 0 || self.planted_count == 0 {
            return true;
        }
        let end = (addr as usize + len).min(ram.len());
        for h in addr as usize / 2..(end + 1) / 2 {
            let byte = self.byte(ram, h);
            let (data, check) = self.as_read(Self::halfword(ram, h), byte);
            let syndrome = code(data) ^ check;
            if syndrome != 0 && !COLUMNS.contains(&syndrome) && syndrome.count_ones() != 1 {
                self.status |= UNCORRECTABLE;
                return false;
            }
        }
        true
    }

    /// A write by the processor of `size` at `addr` (in storage).
    pub fn write_storage(&mut self, ram: &mut [u8], addr: u32, size: Size, value: u32) {
        let n = size.bytes();
        if self.mode & MODE_MAKE == 0 {
            // the bytes take the register
            self.settle();
        }
        ram[addr as usize..(addr + n) as usize].copy_from_slice(&value.to_be_bytes()[(4 - n) as usize..]);
        for h in (addr / 2) as usize..=((addr + n - 1) / 2) as usize {
            let d = Self::halfword(ram, h);
            self.written[h] = d;
            let made = self.make(d);
            self.bits[h] = if self.mode & MODE_MAKE != 0 { made } else { self.register };
            self.set_planted(h, self.bits[h] != made);
        }
    }

    pub fn read(&mut self, addr: u32, size: Size) -> Result<u32, NotModelled> {
        if size != Size::Byte {
            return Err(NotModelled);
        }
        match addr {
            CHECK => Ok(u32::from(self.register())),
            STEER => Ok(u32::from(self.steer)),
            STATUS => Ok(u32::from(self.status)),
            WRITE_BACK => Ok(u32::from(self.write_back)),
            COUNT => Ok(u32::from(self.count)),
            _ => Err(NotModelled),
        }
    }

    pub fn write(&mut self, ram: &[u8], addr: u32, size: Size, value: u32) -> Result<(), NotModelled> {
        if size != Size::Byte {
            return Err(NotModelled);
        }
        let v = value as u8;
        match addr {
            CHECK => {
                self.register = v;
                self.pending = None;
            }
            STEER => {
                if self.steer != v {
                    // the pending byte is the one the old steering makes, and so are the bytes
                    // of what the devices wrote under it
                    self.settle();
                    self.bring_up(ram);
                    self.steer = v;
                    // the bytes made under the old steering may not be what the new one makes
                    self.recount();
                }
            }
            STATUS => self.status = (self.status & !v & (UNCORRECTABLE | CORRECTED)) | (v & REPORT),
            WRITE_BACK => self.write_back = v & 3,
            COUNT => self.count = v,
            _ => return Err(NotModelled),
        }
        Ok(())
    }

    pub fn save(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&([self.register(), self.mode, self.steer, self.status, self.write_back, self.count], self.raised));
        w.bytes(&self.bits);
        w.put(&self.written);
    }

    pub fn load(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let regs: [u8; 6];
        (regs, self.raised) = r.get()?;
        [self.register, self.mode, self.steer, self.status, self.write_back, self.count] = regs;
        self.pending = None;
        let bits = r.bytes()?;
        if bits.len() != self.bits.len() {
            return Err(r.error("the check bits are not this storage's size"));
        }
        self.bits.copy_from_slice(bits);
        let written: Vec<u16> = r.get()?;
        if written.len() != self.written.len() {
            return Err(r.error("the check bits are not this storage's size"));
        }
        self.written = written;
        self.recount();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checking() -> (CheckBits, Vec<u8>) {
        let (mut c, ram) = (CheckBits::new(0x100), vec![0; 0x100]);
        c.set_mode(MODE_MAKE | MODE_CHECK);
        c.write(&ram, STEER, Size::Byte, 0xFF).unwrap();
        (c, ram)
    }

    /// The read without per-halfword work (nothing planted) answers as the full one: two
    /// storages take the same processor reads and writes, planted bytes, devices' writes and
    /// steering, one with a halfword planted at its top that nothing touches, so that every
    /// read of it takes the full path.
    #[test]
    fn a_read_with_nothing_planted_answers_as_the_full_read() {
        const LEN: u32 = 0x400;
        let (mut quick, mut full) = (CheckBits::new(LEN), CheckBits::new(LEN));
        let (mut qram, mut fram) = (vec![0u8; LEN as usize], vec![0u8; LEN as usize]);
        // the halfword at the top: its byte not what the logic makes, for as long as the test runs
        full.write(&fram, CHECK, Size::Byte, 0xFF).unwrap();
        full.write_storage(&mut fram, LEN - 2, Size::Word, 0);
        full.write(&fram, CHECK, Size::Byte, 0).unwrap();
        assert_eq!((quick.planted_count, full.planted_count), (0, 1));
        let mut seed = 0x2507_u64;
        let mut next = |m: u32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as u32 % m
        };
        let mut quick_reads = 0;
        for step in 0..60_000 {
            // as the card's start-up: a test that plants bytes and steers, then storage filled
            // with the logic making the bytes, then the card's work
            let testing = step % 6_000 < 2_000;
            if step % 6_000 == 2_000 {
                for (c, ram) in [(&mut quick, &qram), (&mut full, &fram)] {
                    c.set_mode(MODE_MAKE | MODE_CHECK);
                    c.write(ram, STEER, Size::Byte, u32::from(NO_PAIR)).unwrap();
                }
                for a in (0..LEN - 4).step_by(4) {
                    let v = next(u32::MAX);
                    quick.write_storage(&mut qram, a, Size::Long, v);
                    full.write_storage(&mut fram, a, Size::Long, v);
                }
            }
            let addr = next(LEN / 2 - 4) * 2;
            let size = [Size::Byte, Size::Word, Size::Long][next(3) as usize];
            let addr = if size == Size::Byte { addr + next(2) } else { addr };
            let value = next(u32::MAX);
            match next(16) {
                0 => {
                    // the board's control byte: making and checking on or off
                    // mostly as the card runs: making and checking; now and then a test's mode
                    let mode = if testing { [MODE_MAKE | MODE_CHECK, MODE_CHECK, MODE_MAKE, 0][next(4) as usize] } else { [MODE_MAKE | MODE_CHECK, MODE_MAKE][next(2) as usize] };
                    quick.set_mode(mode);
                    full.set_mode(mode);
                }
                1 if testing => {
                    let v = if next(4) == 0 { next(12) as u8 } else { NO_PAIR };
                    quick.write(&qram, STEER, Size::Byte, u32::from(v)).unwrap();
                    full.write(&fram, STEER, Size::Byte, u32::from(v)).unwrap();
                }
                2 => {
                    let v = next(256);
                    quick.write(&qram, CHECK, Size::Byte, v).unwrap();
                    full.write(&fram, CHECK, Size::Byte, v).unwrap();
                }
                3 => {
                    let (r, v) = ([STATUS, WRITE_BACK][next(2) as usize], next(8));
                    quick.write(&qram, r, Size::Byte, v).unwrap();
                    full.write(&fram, r, Size::Byte, v).unwrap();
                }
                4 => {
                    // a device's write, behind the check logic
                    let b = value as u8;
                    qram[addr as usize] = b;
                    fram[addr as usize] = b;
                }
                5..=8 => {
                    quick.write_storage(&mut qram, addr, size, value & size.mask());
                    full.write_storage(&mut fram, addr, size, value & size.mask());
                }
                9 => {
                    // short of the halfword at the top
                    let n = (next(64) as usize).min((LEN - 2 - addr) as usize);
                    assert_eq!(quick.fetch(&qram, addr, n), full.fetch(&fram, addr, n), "step {step}: a DMA fetch");
                }
                _ => {
                    quick_reads += usize::from(quick.planted_count == 0);
                    let (q, f) = (quick.read_storage(&mut qram, addr, size), full.read_storage(&mut fram, addr, size));
                    assert_eq!(q, f, "step {step}: the value read at {addr:#x}");
                }
            }
            for r in REGISTERS {
                assert_eq!(quick.read(r, Size::Byte), full.read(r, Size::Byte), "step {step}: register {r:06x}");
            }
            assert_eq!(quick.requesting(), full.requesting(), "step {step}: the level-7 request");
            assert_eq!(qram[..LEN as usize - 2], fram[..LEN as usize - 2], "step {step}: storage");
            if step % 97 == 0 {
                // the record of the bytes agrees once both are brought up: what a later full read uses
                for h in 0..(LEN / 2 - 1) as usize {
                    assert_eq!(quick.byte(&qram, h), full.byte(&fram, h), "step {step}: the byte of halfword {h}");
                }
            }
        }
        assert!(quick_reads > 1_000, "the quick read was taken: {quick_reads}");
        assert_eq!(full.planted_count, full.planted.iter().filter(|&&p| p).count(), "the count follows the flags");
    }

    /// A device writes a halfword, the processor or a DMA fetch reads it (or nothing does), the
    /// steering changes, and the processor reads it: the read checks the byte made under the
    /// steering the device wrote under, on the quick path as on the full one.
    #[test]
    fn a_devices_halfword_keeps_the_byte_of_the_steering_it_was_written_under() {
        for between in ["a read", "a fetch", "nothing"] {
            let mut results = Vec::new();
            for quick in [true, false] {
                let (mut c, mut ram) = checking();
                c.write(&ram, STATUS, Size::Byte, u32::from(REPORT)).unwrap();
                if !quick {
                    // a planted halfword elsewhere keeps every read on the full path
                    c.write(&ram, CHECK, Size::Byte, 0xFF).unwrap();
                    c.set_mode(MODE_CHECK);
                    c.write_storage(&mut ram, 0xFE, Size::Word, 0);
                    c.set_mode(MODE_MAKE | MODE_CHECK);
                    assert_eq!(c.planted_count, 1);
                } else {
                    assert_eq!(c.planted_count, 0);
                }
                // the device's write, behind the check logic
                ram[0x10..0x12].copy_from_slice(&0xC000u16.to_be_bytes());
                match between {
                    "a read" => assert_eq!(c.read_storage(&mut ram, 0x10, Size::Word), 0xC000),
                    "a fetch" => assert!(c.fetch(&ram, 0x10, 2)),
                    _ => {}
                }
                c.write(&ram, STEER, Size::Byte, 0).unwrap();
                let v = c.read_storage(&mut ram, 0x10, Size::Word);
                results.push((v, c.read(STATUS, Size::Byte).unwrap(), c.requesting()));
            }
            assert_eq!(results[0], results[1], "{between} between: the quick path answers as the full one");
            assert!(results[1].2, "{between} between: the full path reports the error");
        }
    }

    #[test]
    fn the_code_tells_every_single_error_from_every_double_one() {
        let mut syndromes: Vec<u8> = COLUMNS.to_vec();
        syndromes.extend((0..6).map(|k| 1u8 << k));
        syndromes.sort_unstable();
        syndromes.dedup();
        assert_eq!(syndromes.len(), 22, "22 single errors, each its own syndrome");
        assert!(syndromes.iter().all(|s| s.count_ones() % 2 == 1), "so a double error is never taken for a single one");
    }

    #[test]
    fn with_the_check_off_a_written_byte_comes_back_through_the_register() {
        let mut c = CheckBits::new(0x100);
        let mut ram = vec![0u8; 0x100];
        c.write(&ram, CHECK, Size::Byte, 0x5A).unwrap();
        c.write_storage(&mut ram, 0x10, Size::Long, 0x1234_5678);
        c.write(&ram, CHECK, Size::Byte, 0).unwrap();
        c.write(&ram, STEER, Size::Byte, 0xFF).unwrap();
        assert_eq!(c.read_storage(&mut ram, 0x12, Size::Word), 0x5678);
        assert_eq!(c.read(CHECK, Size::Byte), Ok(0x5A));
        assert_eq!(c.read(STATUS, Size::Byte), Ok(0));
    }

    #[test]
    fn a_single_error_is_corrected_counted_and_written_back() {
        let (mut c, mut ram) = checking();
        c.write_storage(&mut ram, 0x20, Size::Word, 0x0001);
        // make a single error: the data with one bit wrong under its own check bits
        c.set_mode(0);
        c.read_storage(&mut ram, 0x20, Size::Word);
        c.write_storage(&mut ram, 0x20, Size::Word, 0x8001);
        c.set_mode(MODE_MAKE | MODE_CHECK);
        c.write(&ram, COUNT, Size::Byte, 0xFF).unwrap();
        assert_eq!(c.read_storage(&mut ram, 0x20, Size::Word), 0x0001);
        assert_eq!((c.read(STATUS, Size::Byte), c.read(COUNT, Size::Byte)), (Ok(u32::from(CORRECTED)), Ok(0)));
        assert!(!c.requesting(), "not reported");
        c.write(&ram, WRITE_BACK, Size::Byte, 3).unwrap();
        c.write(&ram, STATUS, Size::Byte, 0x07).unwrap();
        assert_eq!(c.read(STATUS, Size::Byte), Ok(u32::from(REPORT)));
        assert_eq!(c.read_storage(&mut ram, 0x21, Size::Byte), 0x01);
        assert!(c.requesting(), "reported");
        c.taken();
        assert_eq!(c.read(COUNT, Size::Byte), Ok(1));
        assert_eq!(&ram[0x20..0x22], &[0, 1], "written back");
        c.read_storage(&mut ram, 0x20, Size::Word);
        assert_eq!(c.read(COUNT, Size::Byte), Ok(1), "and so good from then on");
    }

    #[test]
    fn a_double_error_is_reported_and_not_corrected() {
        let (mut c, mut ram) = checking();
        c.write_storage(&mut ram, 0x40, Size::Word, 0x1234);
        c.set_mode(0);
        c.read_storage(&mut ram, 0x40, Size::Word);
        c.write_storage(&mut ram, 0x40, Size::Word, 0x1234 ^ 0x3000);
        c.set_mode(MODE_MAKE | MODE_CHECK);
        assert_eq!(c.read_storage(&mut ram, 0x40, Size::Word), 0x1234 ^ 0x3000);
        assert_eq!((c.read(STATUS, Size::Byte), c.read(COUNT, Size::Byte)), (Ok(u32::from(UNCORRECTABLE)), Ok(0)));
    }

    #[test]
    fn the_spare_bits_stand_in_for_the_pair_named() {
        let mut c = CheckBits::new(0x100);
        let mut ram = vec![0u8; 0x100];
        c.write(&ram, STEER, Size::Byte, 1).unwrap();
        c.set_mode(MODE_MAKE);
        c.write_storage(&mut ram, 0x30, Size::Word, 0x2000);
        c.set_mode(0);
        assert_eq!(c.read_storage(&mut ram, 0x30, Size::Word), 0x2000);
        assert_eq!(c.read(CHECK, Size::Byte).unwrap() & 3, 2, "data bit 13 in spare bit 1");
        // the pair is read from the spare bits whatever the data bits hold
        c.write(&ram, CHECK, Size::Byte, 0x01).unwrap();
        c.write_storage(&mut ram, 0x30, Size::Word, 0x0000);
        assert_eq!(c.read_storage(&mut ram, 0x30, Size::Word), 0x1000);
    }

    #[test]
    fn storage_a_device_wrote_has_good_check_bits() {
        let (mut c, mut ram) = checking();
        ram[0x50] = 0xAB;
        assert_eq!(c.read_storage(&mut ram, 0x50, Size::Byte), 0xAB);
        assert_eq!(c.read(STATUS, Size::Byte), Ok(0));
    }
}
