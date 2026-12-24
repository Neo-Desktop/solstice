//! The nonvolatile storage at `405000`: two banks of 256 four-bit cells, each a static cell
//! with a nonvolatile copy behind it.
//!
//! | register | what |
//! |---|---|
//! | `405000-4051FE` (even bytes) | bank 1: the card's own identification record |
//! | `405200-4053FE` (even bytes) | bank 2: the system's record |
//! | `405400` | a write of `FF` recalls the nonvolatile copy into the cells |
//! | `405402` | a write of `FF` stores the cells into the nonvolatile copy |
//!
//! A cell holds the low four bits of what is written; a read gives them in the low four bits
//! (a stand-in's choice: the high four bits read 0).  At power on the cells hold the
//! nonvolatile copy.  The copy is the caller's: [`Nvram::new`] takes it and
//! [`Nvram::copy`] gives it back, so a machine keeps it from one run to the next.  The records'
//! format, with its check cells, is the card's code's ([`crate::records`]); this device only keeps
//! the cells.  [`Nvram::with_records`] builds a copy holding two records, and
//! [`Nvram::card_record`] and [`Nvram::system_record`] read them back from the copy.

use crate::records::{self, CardRecord, SystemRecord, Unreadable, BANK};
use crate::NotModelled;
use solstice_cpu_m68k::Size;

pub const CELLS: usize = 512;
pub const BASE: u32 = 0x40_5000;
pub const RECALL: u32 = 0x40_5400;
pub const STORE: u32 = 0x40_5402;
pub const RANGE: std::ops::Range<u32> = 0x40_5000..0x40_5500;
const STROBE: u8 = 0xFF;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nvram {
    cells: Vec<u8>,
    copy: Vec<u8>,
}

impl Default for Nvram {
    /// Cells never stored: all 0.
    fn default() -> Nvram {
        Nvram::new(&[0; CELLS])
    }
}

impl Nvram {
    /// The device with this nonvolatile copy (512 cells, bank 1 then bank 2; the low four bits of
    /// each byte; a shorter copy is padded with 0).
    pub fn new(copy: &[u8]) -> Nvram {
        let mut c: Vec<u8> = copy.iter().take(CELLS).map(|b| b & 0x0F).collect();
        c.resize(CELLS, 0);
        Nvram { cells: c.clone(), copy: c }
    }

    /// The device whose copy holds these two records.
    pub fn with_records(card: &CardRecord, system: &SystemRecord) -> Nvram {
        let copy: Vec<u8> = records::encode(&card.bytes()).into_iter().chain(records::encode(&system.bytes())).collect();
        Nvram::new(&copy)
    }

    /// The card's record in the copy (bank 1).
    pub fn card_record(&self) -> Result<CardRecord, Unreadable> {
        records::decode(&self.copy[..BANK]).map(|r| CardRecord::from_bytes(&r))
    }

    /// The system's record in the copy (bank 2).
    pub fn system_record(&self) -> Result<SystemRecord, Unreadable> {
        records::decode(&self.copy[BANK..]).map(|r| SystemRecord::from_bytes(&r))
    }

    /// The nonvolatile copy, as last stored.
    pub fn copy(&self) -> &[u8] {
        &self.copy
    }

    fn cell(addr: u32) -> Option<usize> {
        let k = addr.checked_sub(BASE)?;
        (k % 2 == 0 && (k / 2) < CELLS as u32).then_some(k as usize / 2)
    }

    pub fn read(&mut self, addr: u32, size: Size) -> Result<u32, NotModelled> {
        match (Self::cell(addr), size) {
            (Some(k), Size::Byte) => Ok(u32::from(self.cells[k])),
            _ => Err(NotModelled),
        }
    }

    pub fn write(&mut self, addr: u32, size: Size, value: u32) -> Result<(), NotModelled> {
        if size != Size::Byte {
            return Err(NotModelled);
        }
        let v = value as u8;
        match (addr, Self::cell(addr)) {
            (_, Some(k)) => self.cells[k] = v & 0x0F,
            (RECALL, _) if v == STROBE => self.cells.copy_from_slice(&self.copy),
            (STORE, _) if v == STROBE => self.copy.copy_from_slice(&self.cells),
            _ => return Err(NotModelled),
        }
        Ok(())
    }
}

impl solstice_formats::state::State for Nvram {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.bytes(&self.cells);
        w.bytes(&self.copy);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let cells = r.bytes()?.to_vec();
        let copy = r.bytes()?.to_vec();
        if cells.len() != CELLS || copy.len() != CELLS {
            return Err(r.error("the nonvolatile storage is not 512 cells"));
        }
        Ok(Nvram { cells, copy })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_hold_four_bits_and_the_copy_comes_back_on_recall() {
        let mut copy = vec![0u8; CELLS];
        copy[0] = 0x2A;
        copy[256] = 0x07;
        let mut n = Nvram::new(&copy);
        assert_eq!(n.read(0x40_5000, Size::Byte), Ok(0x0A), "recalled at power on");
        assert_eq!(n.read(0x40_5200, Size::Byte), Ok(0x07));
        n.write(0x40_5000, Size::Byte, 0x35).unwrap();
        assert_eq!(n.read(0x40_5000, Size::Byte), Ok(0x05));
        n.write(RECALL, Size::Byte, 0xFF).unwrap();
        assert_eq!(n.read(0x40_5000, Size::Byte), Ok(0x0A));
        n.write(0x40_53FE, Size::Byte, 0x0C).unwrap();
        n.write(STORE, Size::Byte, 0xFF).unwrap();
        assert_eq!(n.copy()[511], 0x0C);
        assert_eq!(n.read(0x40_5001, Size::Byte), Err(NotModelled));
        assert_eq!(n.write(RECALL, Size::Byte, 0), Err(NotModelled));
    }

    #[test]
    fn a_store_of_new_cells_changes_the_record_the_machine_keeps() {
        let card = CardRecord { card_type: 0x2507, level: 1, load_id: 0x0102_0304 };
        let mut system = SystemRecord { load_id: 0, word_4: 0, serial: [0, 0, 0, 0x10, 0, 0, 0, 1], machine_type: records::ebcdic4("9404"), model: records::ebcdic4("B10") };
        let mut n = Nvram::with_records(&card, &system);
        assert_eq!((n.card_record(), n.system_record()), (Ok(card), Ok(system)));
        // as the card's program writes bank 2: recall, every cell, store
        system.serial[7] = 2;
        n.write(RECALL, Size::Byte, 0xFF).unwrap();
        for (k, c) in records::encode(&system.bytes()).into_iter().enumerate() {
            n.write(0x40_5200 + 2 * k as u32, Size::Byte, u32::from(c)).unwrap();
        }
        assert_eq!(n.system_record().map(|s| s.serial[7]), Ok(1), "not stored yet");
        n.write(STORE, Size::Byte, 0xFF).unwrap();
        assert_eq!((n.card_record(), n.system_record()), (Ok(card), Ok(system)));
        assert_eq!(Nvram::default().system_record(), Err(Unreadable::Marks));
    }
}
