//! A SCSI sequential-access target (a cartridge tape unit) and the cartridge in it.
//!
//! A cartridge is a sequence of records and filemarks.  READ(6) in variable mode takes one
//! record (a shorter or longer one is reported as an incorrect length, with the difference in
//! the sense's information); in fixed mode it takes blocks of the length MODE SELECT set,
//! cutting records into pieces.  SPACE counts blocks as the last READ or WRITE took them: in
//! variable mode a record is a block, whatever length MODE SELECT set (a stand-in's choice: a
//! unit knows the blocks it recorded, the image keeps only its records).  A filemark met by
//! READ or SPACE is reported in the sense and the tape left past it.  WRITE(6) and WRITE
//! FILEMARKS replace whatever followed the position.
//! A cartridge put in raises a unit attention, reported once to the next command that is not
//! INQUIRY or REQUEST SENSE.  So does the power-on of a unit with no cartridge in it (06/29),
//! before it reports not ready: the card's code takes a unit whose first answer is not ready
//! for one in error and looks at it no further; after the unit attention it tries again, takes
//! not ready for an empty unit, and identifies it.

use crate::disk::Identity;
use crate::scsi::{sense_reply, Flow, Reply, Sense, Status, Target};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    Data(Vec<u8>),
    Filemark,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cartridge {
    pub records: Vec<Record>,
    pub write_protected: bool,
}

pub struct Tape {
    identity: Identity,
    cartridge: Option<Cartridge>,
    /// The next record, and the bytes of it already read in fixed mode.
    pos: usize,
    sub: usize,
    /// The fixed block length (0 = variable).
    block: u32,
    /// The last READ or WRITE was in fixed mode: SPACE counts blocks of `block`, else records.
    fixed: bool,
    sense: Sense,
    attention: bool,
    /// Powered on and not yet asked anything but INQUIRY or REQUEST SENSE.
    power_on: bool,
    /// The system's LOAD/UNLOAD unloaded the tape: the cartridge stays seated (the drive does not
    /// put a cartridge out; the operator takes it), the unit is not ready until a LOAD or the
    /// operator changes the cartridge.
    unloaded: bool,
    /// The first record a write or erase replaced not yet said written back ([`Tape::changes_written`]):
    /// the cartridge from there on is to be written back to the medium behind it.
    changed_from: Option<usize>,
}

const NOT_READY: Sense = Sense { key: 2, flags: 0, information: None, asc: 0x3A, ascq: NOT_READY_CODE };
/// Not ready, the cartridge seated: an initializing command (REWIND, LOAD) is required
const UNLOADED: Sense = Sense { key: 2, flags: 0, information: None, asc: 0x04, ascq: NOT_READY_CODE };
const POWER_ON: Sense = Sense { key: 6, flags: 0, information: None, asc: 0x29, ascq: ATTENTION_CODE };
const MEDIUM_CHANGED: Sense = Sense { key: 6, flags: 0, information: None, asc: 0x28, ascq: ATTENTION_CODE };
const PROTECTED: Sense = Sense { key: 7, flags: 0, information: None, asc: 0x27, ascq: 0 };
const FILEMARK: u8 = 0x80;
const END_OF_MEDIUM: u8 = 0x40;
const INCORRECT_LENGTH: u8 = 0x20;
/// The drive's own error code for a block of another length than asked, in sense byte 13:
/// OS/400 V2R1's 2507 base classifies a check condition by that byte, not by the key
const LENGTH_CODE: u8 = 0x0F;
/// The drive's code for a tape mark met, in sense byte 13 (the same base's tape-mark handler)
const MARK_CODE: u8 = 0x0B;
/// The drive's code for not ready (no cartridge, or one unloaded), in sense byte 13: the base
/// answers it with the not-ready reply (02) the system waits on for the operator
const NOT_READY_CODE: u8 = 0x12;
/// The drive's code for the end of the recorded data (a blank check), in sense byte 13: the base
/// answers it with the end-of-data reply (89); 0x17 and 0x4B go the same way
const END_OF_DATA_CODE: u8 = 0x15;
/// The drive's code for a unit attention (power on, cartridge changed), in sense byte 13: the
/// base's handler for it forgets the tape's position
const ATTENTION_CODE: u8 = 0x1C;

/// What the position has next.
enum Next {
    End,
    Mark,
    /// A piece of a record: its bytes.
    Data(usize),
}

impl Tape {
    pub fn new(identity: Identity) -> Tape {
        Tape { identity, cartridge: None, pos: 0, sub: 0, block: 0, fixed: false, sense: Sense::default(), attention: false, power_on: true, unloaded: false, changed_from: None }
    }

    /// A cartridge put in: at its beginning, with a unit attention to come.
    pub fn load(&mut self, cartridge: Cartridge) {
        self.cartridge = Some(cartridge);
        self.pos = 0;
        self.sub = 0;
        self.attention = true;
        self.unloaded = false;
        self.changed_from = None;
    }

    /// The cartridge taken out.
    pub fn unload(&mut self) -> Option<Cartridge> {
        self.pos = 0;
        self.sub = 0;
        self.unloaded = false;
        self.cartridge.take()
    }

    pub fn cartridge(&self) -> Option<&Cartridge> {
        self.cartridge.as_ref()
    }

    /// What the writes not yet written back changed: the first record replaced and the
    /// cartridge's records from there on (none: an erase or a write that ended the data
    /// there).  `None` when there is nothing to write back.  They stay to be written back
    /// until [`Tape::changes_written`].
    pub fn changes(&self) -> Option<(usize, &[Record])> {
        let from = self.changed_from?;
        let records = self.records();
        Some((from.min(records.len()), &records[from.min(records.len())..]))
    }

    /// The changes are on the medium behind the cartridge.
    pub fn changes_written(&mut self) {
        self.changed_from = None;
    }

    /// The position: (record index, bytes into it).
    pub fn position(&self) -> (usize, usize) {
        (self.pos, self.sub)
    }

    fn check(&mut self, key: u8, flags: u8, information: Option<i32>, asc: u8, ascq: u8) -> Reply {
        self.sense = Sense { key, flags, information, asc, ascq };
        Reply { status: Status::CheckCondition, data: Vec::new() }
    }

    fn records(&self) -> &[Record] {
        self.cartridge.as_ref().map_or(&[], |c| &c.records)
    }

    fn next(&self, block: usize) -> Next {
        match self.records().get(self.pos) {
            None => Next::End,
            Some(Record::Filemark) => Next::Mark,
            Some(Record::Data(d)) => {
                let left = d.len() - self.sub;
                Next::Data(if block == 0 { left } else { left.min(block) })
            }
        }
    }

    fn take(&mut self, n: usize) -> Vec<u8> {
        let (out, len) = match self.records().get(self.pos) {
            Some(Record::Data(d)) => (d[self.sub..self.sub + n].to_vec(), d.len()),
            _ => {
                self.pos += 1;
                self.sub = 0;
                return Vec::new();
            }
        };
        self.sub += n;
        if self.sub >= len {
            self.pos += 1;
            self.sub = 0;
        }
        out
    }

    fn read(&mut self, cdb: &[u8; 10]) -> Reply {
        let len = u32::from_be_bytes([0, cdb[2], cdb[3], cdb[4]]);
        self.fixed = cdb[1] & 1 != 0;
        if self.fixed {
            let bl = self.block.max(1) as usize;
            let mut data = Vec::new();
            for k in 0..len {
                let left = (len - k) as i32;
                match self.next(bl) {
                    Next::End => {
                        let mut r = self.check(8, END_OF_MEDIUM, Some(left), 0, END_OF_DATA_CODE);
                        r.data = data;
                        return r;
                    }
                    Next::Mark => {
                        self.take(0);
                        let mut r = self.check(0, FILEMARK, Some(left), 0, MARK_CODE);
                        r.data = data;
                        return r;
                    }
                    Next::Data(n) => {
                        data.extend(self.take(n));
                        if n != bl {
                            let mut r = self.check(0, INCORRECT_LENGTH, Some(left - 1), 0, LENGTH_CODE);
                            r.data = data;
                            return r;
                        }
                    }
                }
            }
            return Reply::good(data);
        }
        match self.next(0) {
            Next::End => self.check(8, 0, Some(len as i32), 0, END_OF_DATA_CODE),
            Next::Mark => {
                self.take(0);
                self.check(0, FILEMARK, Some(len as i32), 0, MARK_CODE)
            }
            Next::Data(n) => {
                let mut d = self.take(n);
                d.truncate(len as usize);
                if n == len as usize {
                    Reply::good(d)
                } else {
                    let mut r = self.check(0, INCORRECT_LENGTH, Some(len as i32 - n as i32), 0, LENGTH_CODE);
                    r.data = d;
                    r
                }
            }
        }
    }

    fn space(&mut self, cdb: &[u8; 10]) -> Reply {
        let raw = u32::from_be_bytes([0, cdb[2], cdb[3], cdb[4]]);
        let count = if raw & 0x80_0000 != 0 { raw as i32 - 0x100_0000 } else { raw as i32 };
        let mut left = count.abs();
        match cdb[1] & 7 {
            // blocks: a filemark met stops the space past it in the direction of travel
            0 => {
                let bl = if self.fixed { self.block as usize } else { 0 };
                while left > 0 {
                    if count > 0 {
                        match self.next(bl) {
                            Next::End => return self.check(8, END_OF_MEDIUM, Some(left), 0, END_OF_DATA_CODE),
                            Next::Mark => {
                                self.take(0);
                                return self.check(0, FILEMARK, Some(left), 0, MARK_CODE);
                            }
                            Next::Data(n) => {
                                self.take(n);
                            }
                        }
                    } else if self.sub > 0 {
                        self.sub = if bl == 0 { 0 } else { self.sub.saturating_sub(bl) };
                    } else if self.pos == 0 {
                        return self.check(0, END_OF_MEDIUM, Some(-left), 0, 4);
                    } else if self.records()[self.pos - 1] == Record::Filemark {
                        // the mark is crossed: the tape stops on its beginning-of-tape side
                        self.pos -= 1;
                        return self.check(0, FILEMARK, Some(-left), 0, MARK_CODE);
                    } else {
                        self.pos -= 1;
                        if let (Record::Data(d), true) = (&self.records()[self.pos], bl != 0) {
                            self.sub = d.len().saturating_sub(1) / bl * bl;
                        }
                    }
                    left -= 1;
                }
                Reply::good(Vec::new())
            }
            // filemarks
            1 => {
                self.sub = 0;
                while left > 0 {
                    if count > 0 {
                        match self.records().get(self.pos) {
                            None => return self.check(8, END_OF_MEDIUM, Some(left), 0, END_OF_DATA_CODE),
                            Some(Record::Filemark) => left -= 1,
                            Some(Record::Data(_)) => {}
                        }
                        self.pos += 1;
                    } else {
                        if self.pos == 0 {
                            return self.check(0, END_OF_MEDIUM, Some(-left), 0, 4);
                        }
                        self.pos -= 1;
                        if self.records()[self.pos] == Record::Filemark {
                            left -= 1;
                        }
                    }
                }
                Reply::good(Vec::new())
            }
            // the end of the recorded data
            3 => {
                self.pos = self.records().len();
                self.sub = 0;
                Reply::good(Vec::new())
            }
            _ => self.check(5, 0, None, 0x24, 0),
        }
    }

    /// Records from the position on are replaced by `with`.
    fn record(&mut self, with: Vec<Record>) -> Reply {
        let (pos, sub) = (self.pos, self.sub);
        let Some(c) = self.cartridge.as_mut() else { return self.check(2, 0, None, 0x3A, NOT_READY_CODE) };
        if c.write_protected {
            self.sense = PROTECTED;
            return Reply { status: Status::CheckCondition, data: Vec::new() };
        }
        let at = pos + usize::from(sub > 0);
        self.changed_from = Some(self.changed_from.map_or(at, |f| f.min(at)));
        c.records.truncate(at);
        let n = with.len();
        c.records.extend(with);
        self.pos = at + n;
        self.sub = 0;
        Reply::good(Vec::new())
    }

    fn write(&mut self, cdb: &[u8; 10], out: &[u8]) -> Reply {
        let len = u32::from_be_bytes([0, cdb[2], cdb[3], cdb[4]]) as usize;
        self.fixed = cdb[1] & 1 != 0;
        // A transfer length of zero moves nothing and writes nothing (it is not an error).
        if len == 0 {
            return Reply::good(Vec::new());
        }
        let bl = if self.fixed { self.block.max(1) as usize } else { len };
        let need = if self.fixed { len.saturating_mul(bl) } else { len };
        // The initiator gave fewer bytes than the command covers: the command is aborted and
        // nothing is written (no zeros made up for the rest).
        if out.len() < need {
            return self.check(0x0B, 0, None, 0x4B, 0);
        }
        let records = if self.fixed { out[..need].chunks(bl).map(|b| Record::Data(b.to_vec())).collect() } else { vec![Record::Data(out[..len].to_vec())] };
        self.record(records)
    }

    fn inquiry(&self, allocation: u8) -> Reply {
        let mut d = vec![0u8; 36];
        d[0] = 0x01;
        d[1] = 0x80;
        d[2] = 0x01;
        d[3] = 0x01;
        d[4] = 31;
        d[8..16].copy_from_slice(&self.identity.vendor);
        d[16..32].copy_from_slice(&self.identity.product);
        d[32..36].copy_from_slice(&self.identity.revision);
        d.resize(usize::from(allocation).max(36), 0);
        d.truncate(usize::from(allocation));
        Reply::good(d)
    }

    /// MODE SENSE(6): the header (write protection, buffered), one block descriptor and page 0
    /// of six zero bytes.
    fn mode_sense(&self, allocation: u8) -> Reply {
        let protected = self.cartridge.as_ref().is_some_and(|c| c.write_protected);
        let mut d = vec![19, 0, 0x10 | if protected { 0x80 } else { 0 }, 8, 0, 0, 0, 0, 0];
        d.extend_from_slice(&self.block.to_be_bytes()[1..]);
        d.extend_from_slice(&[0x00, 6, 0, 0, 0, 0, 0, 0]);
        d.truncate(usize::from(allocation));
        Reply::good(d)
    }
}

impl Target for Tape {
    /// The bus's reset is a unit attention of its own (06/29), as the power-on is: the card's
    /// code resets the bus when it starts again at a re-IPL, and must not meet not ready first.
    fn bus_reset(&mut self) {
        self.power_on = true;
    }

    fn flow(&self, cdb: &[u8; 10]) -> Flow {
        match cdb[0] {
            0x03 | 0x05 | 0x08 | 0x12 | 0x1A | 0x1C => Flow::In,
            0x0A | 0x15 => Flow::Out,
            _ => Flow::None,
        }
    }

    fn as_tape(&mut self) -> Option<&mut Tape> {
        Some(self)
    }

    fn tape(&self) -> Option<&Tape> {
        Some(self)
    }

    fn execute(&mut self, cdb: &[u8; 10], out: &[u8]) -> Reply {
        let op = cdb[0];
        if op != 0x03 && op != 0x12 {
            if self.attention && self.cartridge.is_some() {
                self.attention = false;
                self.power_on = false;
                self.sense = MEDIUM_CHANGED;
                return Reply { status: Status::CheckCondition, data: Vec::new() };
            }
            self.sense = Sense::default();
            // PREVENT/ALLOW MEDIUM REMOVAL needs no cartridge: V2R1's base sends ALLOW right
            // after its own UNLOAD, and takes a refusal as the unit failing (SRC 6346 0001).
            // It leaves a power-on or reset still to report to the command after it
            if op != 0x1E {
                let power_on = std::mem::take(&mut self.power_on);
                // a unit that is not ready (empty, or its cartridge unloaded by the system)
                // reports the power-on or the bus's reset first
                if power_on && (self.cartridge.is_none() || self.unloaded) {
                    self.sense = POWER_ON;
                    return Reply { status: Status::CheckCondition, data: Vec::new() };
                }
                if self.cartridge.is_none() {
                    self.sense = NOT_READY;
                    return Reply { status: Status::CheckCondition, data: Vec::new() };
                }
                // unloaded by the system: not ready until a LOAD or the operator's change of cartridge
                if self.unloaded && op != 0x1B {
                    self.sense = UNLOADED;
                    return Reply { status: Status::CheckCondition, data: Vec::new() };
                }
            }
        }
        match op {
            // TEST UNIT READY, RESERVE, RELEASE, SEND DIAGNOSTIC, and PREVENT/ALLOW MEDIUM
            // REMOVAL (OS/400 V2R1's 2507 base sends it after its rewinds, and takes any
            // refusal as the unit failing); the cartridge leaves only by the operator's command
            0x00 | 0x16 | 0x17 | 0x1D | 0x1E => Reply::good(Vec::new()),
            // REWIND, and LOAD/UNLOAD with its load bit, which leave the tape at its beginning
            0x01 => {
                self.pos = 0;
                self.sub = 0;
                Reply::good(Vec::new())
            }
            0x1B if cdb[4] & 1 != 0 => {
                self.pos = 0;
                self.sub = 0;
                self.unloaded = false;
                Reply::good(Vec::new())
            }
            // LOAD/UNLOAD without it: the tape rewinds to where the cartridge can be taken out;
            // the cartridge stays in the unit until the operator takes it
            0x1B => {
                self.pos = 0;
                self.sub = 0;
                self.unloaded = true;
                Reply::good(Vec::new())
            }
            0x03 => {
                let r = sense_reply(&self.sense, cdb[4]);
                self.sense = Sense::default();
                r
            }
            // READ BLOCK LIMITS: 1 to 65,535 bytes
            0x05 => Reply::good(vec![0, 0x00, 0xFF, 0xFF, 0x00, 0x01]),
            0x08 => self.read(cdb),
            0x0A => self.write(cdb, out),
            0x10 => {
                let n = u32::from_be_bytes([0, cdb[2], cdb[3], cdb[4]]) as usize;
                self.record(vec![Record::Filemark; n])
            }
            0x11 => self.space(cdb),
            0x12 => self.inquiry(cdb[4]),
            0x15 => {
                if out.len() >= 12 && out[3] != 0 {
                    self.block = u32::from_be_bytes([0, out[9], out[10], out[11]]);
                }
                Reply::good(Vec::new())
            }
            0x19 => self.record(Vec::new()),
            0x1A => self.mode_sense(cdb[4]),
            _ => self.check(5, 0, None, 0x20, 0),
        }
    }
    /// The tape's state with its cartridge (the cartridge is the tape's: writes change it).
    fn save(&self, w: &mut solstice_formats::state::Writer) {
        let records = |c: &Cartridge| -> (Vec<Option<Vec<u8>>>, bool) {
            (c.records.iter().map(|r| match r { Record::Data(d) => Some(d.clone()), Record::Filemark => None }).collect(), c.write_protected)
        };
        w.put(&self.cartridge.as_ref().map(records));
        w.put(&(self.pos as u64, self.sub as u64, self.block, self.sense, self.attention));
        w.put(&self.fixed);
        w.put(&self.unloaded);
    }
    fn load(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let c: Option<(Vec<Option<Vec<u8>>>, bool)> = r.get()?;
        self.cartridge = c.map(|(records, write_protected)| Cartridge { records: records.into_iter().map(|r| r.map_or(Record::Filemark, Record::Data)).collect(), write_protected });
        let (pos, sub, block, sense, attention): (u64, u64, u32, Sense, bool) = r.get()?;
        (self.pos, self.sub, self.block, self.sense, self.attention) = (pos as usize, sub as usize, block, sense, attention);
        self.fixed = r.get()?;
        self.unloaded = r.get()?;
        // a unit taken from a state was powered on long before
        self.power_on = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cdb(b: &[u8]) -> [u8; 10] {
        let mut c = [0; 10];
        c[..b.len()].copy_from_slice(b);
        c
    }

    fn tape() -> Tape {
        let mut t = Tape::new(Identity::new("VENDOR", "TAPE", "1"));
        t.load(Cartridge { records: vec![Record::Data(vec![1; 10]), Record::Filemark, Record::Data(vec![2; 8]), Record::Data(vec![3; 4])], write_protected: false });
        t
    }

    fn sense(t: &mut Tape) -> Vec<u8> {
        t.execute(&cdb(&[0x03, 0, 0, 0, 18, 0]), &[]).data
    }

    #[test]
    fn prevent_allow_medium_removal_is_accepted() {
        let mut t = tape();
        t.execute(&cdb(&[0x00]), &[]);
        sense(&mut t);
        for prevent in [0, 1] {
            assert_eq!(t.execute(&cdb(&[0x1E, 0, 0, 0, prevent, 0]), &[]).status, Status::Good);
        }
    }

    #[test]
    fn a_cartridge_put_in_is_reported_once() {
        let mut t = tape();
        assert_eq!(t.execute(&cdb(&[0x12, 0, 0, 0, 36, 0]), &[]).data[0], 1, "INQUIRY is not held up");
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2], s[12]), (6, 0x28));
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::Good);
        t.unload();
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        assert_eq!(sense(&mut t)[12], 0x3A, "no cartridge");
    }

    /// The bus's reset is a unit attention of its own: an empty unit answers it before not ready
    /// (the card's code resets the bus when it starts again, and takes a unit whose first answer
    /// is not ready as failed).
    #[test]
    fn a_bus_reset_is_reported_before_not_ready() {
        let mut t = Tape::new(Identity::new("VENDOR", "TAPE", "1"));
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        assert_eq!(sense(&mut t)[2], 6, "the power on");
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        assert_eq!(sense(&mut t)[2], 2, "not ready: no cartridge");
        t.bus_reset();
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2], s[12]), (6, 0x29), "the reset, before not ready");
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        assert_eq!(sense(&mut t)[2], 2, "then not ready again");
    }

    /// An empty unit's first answer after power-on is the unit attention, once; then not ready,
    /// until a cartridge is put in (which is its own unit attention).
    #[test]
    fn an_empty_unit_reports_its_power_on_before_not_ready() {
        let mut t = Tape::new(Identity::new("VENDOR", "TAPE", "1"));
        assert_eq!(t.execute(&cdb(&[0x12, 0, 0, 0, 2, 0]), &[]).status, Status::Good, "INQUIRY is not held up");
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2], s[12]), (6, 0x29), "power on");
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2], s[12]), (2, 0x3A), "then not ready: no cartridge");
        t.load(Cartridge { records: vec![Record::Filemark], write_protected: false });
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2], s[12]), (6, 0x28), "the cartridge put in");
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::Good);
    }

    #[test]
    fn a_reset_after_the_systems_unload_is_reported_before_not_ready() {
        let mut t = tape();
        t.execute(&cdb(&[0x00]), &[]);
        assert_eq!(t.execute(&cdb(&[0x1B, 0, 0, 0, 0, 0x80]), &[]).status, Status::Good, "unload: the cartridge stays seated");
        t.bus_reset();
        assert_eq!(t.execute(&cdb(&[0x1E, 0, 0, 0, 0, 0]), &[]).status, Status::Good, "ALLOW is taken, and reports nothing");
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2], s[12]), (6, 0x29), "the reset first");
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2], s[12], s[13]), (2, 0x04, 0x12), "then not ready: unloaded");
        // an empty unit: PREVENT/ALLOW does not take its power-on report either
        let mut t = Tape::new(Identity::new("VENDOR", "TAPE", "1"));
        assert_eq!(t.execute(&cdb(&[0x1E, 0, 0, 0, 0, 0]), &[]).status, Status::Good);
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2], s[12]), (6, 0x29), "power on, still to report");
    }

    #[test]
    fn unload_leaves_the_cartridge_seated_and_the_unit_not_ready_until_a_load() {
        let mut t = tape();
        t.execute(&cdb(&[0x00]), &[]);
        assert_eq!(t.execute(&cdb(&[0x1B, 0, 0, 0, 1, 0]), &[]).status, Status::Good, "load: stays in");
        assert!(t.cartridge().is_some());
        assert_eq!(t.execute(&cdb(&[0x11, 0, 0, 0, 1, 0]), &[]).status, Status::Good);
        assert_eq!(t.execute(&cdb(&[0x1B, 0, 0, 0, 0, 0x80]), &[]).status, Status::Good);
        assert!(t.cartridge().is_some(), "the drive does not put the cartridge out");
        assert_eq!(t.position(), (0, 0), "rewound");
        assert_eq!(t.execute(&cdb(&[0x1E]), &[]).status, Status::Good, "allow medium removal");
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2] & 0x0F, s[12], s[13]), (2, 0x04, NOT_READY_CODE), "not ready, the cartridge in, with the drive's code");
        assert_eq!(t.execute(&cdb(&[0x01]), &[]).status, Status::CheckCondition, "a rewind does not load it");
        assert_eq!(t.execute(&cdb(&[0x1B, 0, 0, 0, 1, 0]), &[]).status, Status::Good, "a load does");
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::Good);
        t.unload();
        assert_eq!(t.execute(&cdb(&[0x00]), &[]).status, Status::CheckCondition, "taken out by the operator");
        assert_eq!(sense(&mut t)[12], 0x3A, "medium not present");
        assert_eq!(t.execute(&cdb(&[0x1E]), &[]).status, Status::Good, "allow medium removal needs no cartridge");
    }

    #[test]
    fn reads_space_and_filemarks() {
        let mut t = tape();
        t.execute(&cdb(&[0x00]), &[]);
        let r = t.execute(&cdb(&[0x08, 0, 0, 0x80, 0, 0]), &[]);
        assert_eq!((r.status, r.data.len()), (Status::CheckCondition, 10));
        let s = sense(&mut t);
        assert_eq!((s[2], i32::from_be_bytes([s[3], s[4], s[5], s[6]])), (INCORRECT_LENGTH, 0x8000 - 10));
        assert_eq!(s[13], LENGTH_CODE, "the drive's code for a short block");
        assert_eq!(t.execute(&cdb(&[0x08, 0, 0, 0, 10, 0]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2], s[13]), (FILEMARK, MARK_CODE), "a tape mark, with the drive's code");
        assert_eq!(t.position(), (2, 0), "past the mark");
        assert_eq!(t.execute(&cdb(&[0x11, 0, 0, 0, 1, 0]), &[]).status, Status::Good);
        assert_eq!(t.execute(&cdb(&[0x08, 0, 0, 0, 4, 0]), &[]).data, vec![3; 4]);
        assert_eq!(t.execute(&cdb(&[0x08, 0, 0, 0, 4, 0]), &[]).status, Status::CheckCondition);
        let s = sense(&mut t);
        assert_eq!((s[2] & 0x0F, s[13]), (8, END_OF_DATA_CODE), "blank check at the end, with the drive's code");
        t.execute(&cdb(&[0x01]), &[]);
        assert_eq!(t.execute(&cdb(&[0x11, 1, 0, 0, 1, 0]), &[]).status, Status::Good);
        assert_eq!(t.position(), (2, 0));
        t.execute(&cdb(&[0x11, 1, 0xFF, 0xFF, 0xFF, 0]), &[]);
        assert_eq!(t.position(), (1, 0), "back before the mark");
    }

    #[test]
    fn fixed_blocks_cut_records_and_writes_replace_the_rest() {
        let mut t = tape();
        t.execute(&cdb(&[0x00]), &[]);
        t.execute(&cdb(&[0x15, 0, 0, 0, 12, 0]), &[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 5]);
        let r = t.execute(&cdb(&[0x08, 1, 0, 0, 1, 0]), &[]);
        assert_eq!((r.status, r.data), (Status::Good, vec![1; 5]));
        assert_eq!(t.position(), (0, 5));
        t.execute(&cdb(&[0x01]), &[]);
        t.execute(&cdb(&[0x11, 1, 0, 0, 1, 0]), &[]);
        t.execute(&cdb(&[0x15, 0, 0, 0, 12, 0]), &[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(t.execute(&cdb(&[0x0A, 0, 0, 0, 3, 0]), &[9, 9, 9, 9]).status, Status::Good);
        assert_eq!(t.execute(&cdb(&[0x10, 0, 0, 0, 2, 0]), &[]).status, Status::Good);
        let c = t.cartridge().unwrap();
        assert_eq!(c.records, vec![Record::Data(vec![1; 10]), Record::Filemark, Record::Data(vec![9; 3]), Record::Filemark, Record::Filemark]);
        let mut p = tape();
        p.cartridge.as_mut().unwrap().write_protected = true;
        p.execute(&cdb(&[0x00]), &[]);
        assert_eq!(p.execute(&cdb(&[0x10, 0, 0, 0, 1, 0]), &[]).status, Status::CheckCondition);
        assert_eq!(p.execute(&cdb(&[0x1A, 0, 0, 0, 12, 0]), &[]).data[2], 0x90);
    }

    /// With a block length set by MODE SELECT, a variable-mode reader's SPACE steps over whole
    /// records; after a fixed-mode READ it steps over blocks of that length.
    #[test]
    fn space_counts_blocks_as_the_reads_take_them() {
        let mut t = Tape::new(Identity::new("VENDOR", "TAPE", "1"));
        t.load(Cartridge { records: (1..=4u8).map(|k| Record::Data(vec![k; 8])).collect(), write_protected: false });
        t.execute(&cdb(&[0x00]), &[]);
        t.execute(&cdb(&[0x15, 0, 0, 0, 12, 0]), &[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 2]);
        assert_eq!(t.execute(&cdb(&[0x08, 0, 0, 0, 8, 0]), &[]).data, vec![1; 8]);
        assert_eq!(t.execute(&cdb(&[0x11, 0, 0, 0, 2, 0]), &[]).status, Status::Good);
        assert_eq!(t.position(), (3, 0), "two records stepped over");
        assert_eq!(t.execute(&cdb(&[0x08, 0, 0, 0, 8, 0]), &[]).data, vec![4; 8]);
        t.execute(&cdb(&[0x01]), &[]);
        assert_eq!(t.execute(&cdb(&[0x08, 1, 0, 0, 1, 0]), &[]).data, vec![1; 2]);
        t.execute(&cdb(&[0x11, 0, 0, 0, 2, 0]), &[]);
        assert_eq!(t.position(), (0, 6), "two blocks of the fixed length");
    }

    /// Spacing blocks backward over a filemark stops on its beginning-of-tape side, so the
    /// next space goes on from there.
    #[test]
    fn space_backward_crosses_the_filemark_it_meets() {
        let mut t = Tape::new(Identity::new("VENDOR", "TAPE", "1"));
        t.load(Cartridge { records: vec![Record::Data(vec![1; 4]), Record::Filemark, Record::Data(vec![2; 4])], write_protected: false });
        t.execute(&cdb(&[0x00]), &[]);
        t.execute(&cdb(&[0x11, 3, 0, 0, 0, 0]), &[]);
        // two blocks back: one record, then the mark
        assert_eq!(t.execute(&cdb(&[0x11, 0, 0xFF, 0xFF, 0xFE, 0]), &[]).status, Status::CheckCondition);
        assert_eq!(sense(&mut t)[2], FILEMARK);
        assert_eq!(t.position(), (1, 0), "before the mark");
        assert_eq!(t.execute(&cdb(&[0x11, 0, 0xFF, 0xFF, 0xFF, 0]), &[]).status, Status::Good);
        assert_eq!(t.position(), (0, 0));
    }
}
