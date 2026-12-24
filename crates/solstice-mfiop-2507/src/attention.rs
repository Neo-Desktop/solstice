//! The board's request bytes, the attention of the adapter cards, their enables, and the
//! bus-error cause.
//!
//! Request bytes come in pairs: the state byte reads the requests standing and drops the bits
//! written to it; its partner sets the bits written and reads 0.
//!
//! | state | set | bits |
//! |---|---|---|
//! | `400000` | `400002` | |
//! | `400001` | `400003` | bit 4: the control panel's link has a frame or an error ([`PANEL`]) |
//! | `400004` | `400006` | |
//! | `403000` | `403002` | |
//! | `403001` | `403003` | bit 1: the level-2 device's request ([`LEVEL2`]); bit 4: runs the control panel link's time-out count ([`LINK_COUNT`], [`crate::panel`]) |
//!
//! `40100A` (word) and `401019` (byte) are the adapter cards' attention: card `k` sets bits
//! `0x88 >> k` of the word and `0x80 >> k` of the byte; each is dropped by writing it.
//! `40101F` (seven bits) enables them: the byte's bits enabled request level 5.  Bit 3 of the
//! byte is also set when a read of the bus adapter's buffer storage finds bad parity
//! ([`BUFFER_PARITY`]).  Bit 8 of the word is set when a DMA channel fetches storage its check
//! bits cannot correct ([`STORAGE_ERROR`]).
//!
//! `401008` (word) is why the last bus error was taken: bit 8 for storage that is not fitted,
//! bit 4 for an address above the device registers where nothing answers; dropped by writing.

use crate::NotModelled;
use solstice_cpu_m68k::Size;

pub const PAIRS: [(u32, u32); 5] = [(0x40_0000, 0x40_0002), (0x40_0001, 0x40_0003), (0x40_0004, 0x40_0006), (0x40_3000, 0x40_3002), (0x40_3001, 0x40_3003)];
/// The control panel's bit in `400001`.
pub const PANEL: u8 = 1 << 4;
/// The level-2 device's bit in `403001`.
pub const LEVEL2: u8 = 1 << 1;
/// The bit of `403001` that runs the control panel link's time-out count.
pub const LINK_COUNT: u8 = 1 << 4;
/// The bit of `401019` for bad parity read from the bus adapter's buffer storage.
pub const BUFFER_PARITY: u8 = 1 << 3;
/// The bit of `40100A` for storage a DMA channel could not correct.
pub const STORAGE_ERROR: u16 = 1 << 8;
pub const ATTENTION_WORD: u32 = 0x40_100A;
pub const ATTENTION_BYTE: u32 = 0x40_1019;
pub const ENABLES: u32 = 0x40_101F;
pub const BUS_ERROR_CAUSE: u32 = 0x40_1008;

/// Why a bus error was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusErrorCause {
    /// Storage that is not fitted.
    NoStorage,
    /// Nothing answers above the device registers.
    NoDevice,
}

impl BusErrorCause {
    fn bit(self) -> u16 {
        match self {
            BusErrorCause::NoStorage => 1 << 8,
            BusErrorCause::NoDevice => 1 << 4,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attention {
    /// The state bytes, in the order of [`PAIRS`].
    state: [u8; 5],
    word: u16,
    byte: u8,
    enables: u8,
    cause: u16,
}

impl Attention {
    /// Raise bits of the state byte at `state` (one of [`PAIRS`]).
    pub fn raise(&mut self, state: u32, bits: u8) {
        if let Some(k) = PAIRS.iter().position(|p| p.0 == state) {
            self.state[k] |= bits;
        }
    }

    pub fn state(&self, state: u32) -> u8 {
        PAIRS.iter().position(|p| p.0 == state).map_or(0, |k| self.state[k])
    }

    /// Set bits of the attention word `40100A`.
    pub fn raise_word(&mut self, bits: u16) {
        self.word |= bits;
    }

    /// Set bits of the attention byte `401019`.
    pub fn raise_byte(&mut self, bits: u8) {
        self.byte |= bits;
    }

    /// Adapter card `k` (1-7) asks for attention.
    pub fn card(&mut self, k: u8) {
        self.word |= 0x88 >> k;
        self.byte |= 0x80 >> k;
    }

    pub fn bus_error(&mut self, cause: BusErrorCause) {
        self.cause |= cause.bit();
    }

    /// The level-5 request.
    pub fn requesting(&self) -> bool {
        self.byte & self.enables != 0
    }

    /// The enables (`40101F`), for the devices that take one of them.
    pub fn enables(&self) -> u8 {
        self.enables
    }

    pub fn read(&mut self, addr: u32, size: Size) -> Result<u32, NotModelled> {
        if size == Size::Byte {
            if let Some(k) = PAIRS.iter().position(|p| p.0 == addr) {
                return Ok(u32::from(self.state[k]));
            }
            if PAIRS.iter().any(|p| p.1 == addr) {
                return Ok(0);
            }
        }
        match (addr, size) {
            (ATTENTION_WORD, Size::Word) => Ok(u32::from(self.word)),
            (ATTENTION_BYTE, Size::Byte) => Ok(u32::from(self.byte)),
            (ENABLES, Size::Byte) => Ok(u32::from(self.enables)),
            (BUS_ERROR_CAUSE, Size::Word) => Ok(u32::from(self.cause)),
            _ => Err(NotModelled),
        }
    }

    pub fn write(&mut self, addr: u32, size: Size, value: u32) -> Result<(), NotModelled> {
        let v = value as u8;
        if size == Size::Byte {
            if let Some(k) = PAIRS.iter().position(|p| p.0 == addr) {
                self.state[k] &= !v;
                return Ok(());
            }
            if let Some(k) = PAIRS.iter().position(|p| p.1 == addr) {
                self.state[k] |= v;
                return Ok(());
            }
        }
        match (addr, size) {
            (ATTENTION_WORD, Size::Word) => self.word &= !(value as u16),
            (ATTENTION_BYTE, Size::Byte) => self.byte &= !v,
            (ENABLES, Size::Byte) => self.enables = v & 0x7F,
            (BUS_ERROR_CAUSE, Size::Word) => self.cause &= !(value as u16),
            _ => return Err(NotModelled),
        }
        Ok(())
    }
}

impl solstice_formats::state::State for Attention {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&(self.state, self.word, self.byte, self.enables, self.cause));
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let (state, word, byte, enables, cause) = r.get()?;
        Ok(Attention { state, word, byte, enables, cause })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_sets_through_one_byte_and_drops_through_the_other() {
        let mut a = Attention::default();
        a.write(0x40_3003, Size::Byte, 0x18).unwrap();
        assert_eq!(a.read(0x40_3001, Size::Byte), Ok(0x18));
        assert_eq!(a.read(0x40_3003, Size::Byte), Ok(0));
        a.write(0x40_3001, Size::Byte, 0x08).unwrap();
        assert_eq!(a.read(0x40_3001, Size::Byte), Ok(0x10));
    }

    #[test]
    fn a_cards_attention_requests_level_5_when_enabled() {
        let mut a = Attention::default();
        a.card(2);
        assert_eq!((a.read(ATTENTION_WORD, Size::Word), a.read(ATTENTION_BYTE, Size::Byte)), (Ok(0x22), Ok(0x20)));
        assert!(!a.requesting());
        a.write(ENABLES, Size::Byte, 0xAA).unwrap();
        assert_eq!(a.read(ENABLES, Size::Byte), Ok(0x2A), "seven bits");
        assert!(a.requesting());
        a.write(ATTENTION_BYTE, Size::Byte, 0x20).unwrap();
        assert!(!a.requesting());
        a.bus_error(BusErrorCause::NoStorage);
        assert_eq!(a.read(BUS_ERROR_CAUSE, Size::Word), Ok(0x100));
        a.write(BUS_ERROR_CAUSE, Size::Word, 0x1FF).unwrap();
        assert_eq!(a.read(BUS_ERROR_CAUSE, Size::Word), Ok(0));
    }
}
