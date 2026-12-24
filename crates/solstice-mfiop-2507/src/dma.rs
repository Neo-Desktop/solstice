//! The local DMA channels, `408420-4084B7`: nine channels between the card's storage and its
//! devices (channel `n` serves SCSI target `n` for `n` = 0-6), and the start word.
//!
//! | field | channel n = 0-6 | 7 | 8 |
//! |---|---|---|---|
//! | address (long) | `408420 + 4n` | `408440` | `408448` |
//! | byte count (word) | `408460 + 2n` | `408470` | none |
//! | status (byte) | `408480 + 2n` | `408490` | `408494` |
//! | control (byte) | `4084A0 + 2n` | `4084B0` | `4084B4` |
//!
//! `4084B6` (word): bit `15 - n` written starts channel `n`; bit 6 starts the bus channel
//! ([`crate::mailbox`]), which uses channel 8's address, status and control.  A started channel
//! ignores writes to its address and count.  Status: bit 1 = the device ended the transfer, bit
//! 0 = the count ran out first; each dropped by writing it (as a byte, or as the high byte of
//! the word); dropping bit 1 ends the channel.  Control: bit 4 = storage to device; the control
//! bytes hold bits 0-2 and 4-6 (channel 8's bits 0-2, 4 and 6, its bit 5 always set).  An
//! address holds 21 bits (the card's 2 MB of storage).  A count of 0 is 65,536 bytes.
//!
//! Each of channels 0-7 has a 64-byte buffer in the bus adapter's buffer storage (`408000 +
//! 0x40 n`, channel 7's at `408200`); a byte at address `a` goes at `a & 0x3F` in it.  Started
//! with control bits 0 and 1 both set, no command under way at its device, and either from
//! storage or with bit 5 clear, the channel works on its buffer alone ([`buffer_only`]; a
//! stand-in's reading of the control bits: a channel to storage with bit 5 set waits for its
//! device, as the card's scan of its targets has it): from storage it fills the buffer in bursts that end at 32-byte
//! boundaries, as long as a whole burst fits and the count lasts, then stops with status bit 0;
//! to storage it empties up to the count (at most 64 bytes) and ends with bit 1 -- when the
//! buffer holds bytes a fill or the card's processor put there and no transfer through it has
//! taken since; with nothing there it waits for its device (the board keeps that, a stand-in's
//! reading: the card's tape module starts the channel before it selects the tape).  A fill that
//! meets bad parity or storage it cannot correct stops with status bit 3 ([`ERROR`]).  The
//! bytes a fill fetched stay in the buffer for the channel's device: a device that later takes
//! the channel's bytes ([`Channel::from_storage`]) takes those first, then the rest of the count.
//!
//! A device channel whose control has bit 5 clear moves its device's bytes to and from the
//! system's storage, over the bus ([`Channel::through_list`]): its address is then that of a
//! list in the card's storage of the system's storage areas, eight bytes each -- a flags word
//! (bit 8 set on the last), a length word and the system's address -- the bytes going through
//! the areas in the list's order up to the count.  (Seen in the card's program: the list it
//! builds is the request's own data descriptors, the last one marked; the ROM's loads into the
//! card's storage set bit 5.)  An area the system refuses ends the channel with [`ERROR`].
//!
//! A channel (0-7) whose status is not 0 has an event: bit `15 - n` of the bus adapter's event
//! word `40841E` ([`Dma::events`]); an event not held back by the mask in `408408`, or any
//! channel's error (status bit 3, which the mask does not hold back), sets bit 0 of `40841D`
//! and requests level 4.

use crate::{NotModelled, System};
use solstice_cpu_m68k::Size;

pub const CHANNELS: usize = 9;
pub const START: u32 = 0x40_84B6;
/// The start word's bit for the bus channel.
pub const BUS_CHANNEL_START: u32 = 1 << 6;
pub const BUS_CHANNEL: usize = 8;

const ADDRESS: [u32; CHANNELS] = [0x40_8420, 0x40_8424, 0x40_8428, 0x40_842C, 0x40_8430, 0x40_8434, 0x40_8438, 0x40_8440, 0x40_8448];
const COUNT: [u32; CHANNELS - 1] = [0x40_8460, 0x40_8462, 0x40_8464, 0x40_8466, 0x40_8468, 0x40_846A, 0x40_846C, 0x40_8470];
const STATUS: [u32; CHANNELS] = [0x40_8480, 0x40_8482, 0x40_8484, 0x40_8486, 0x40_8488, 0x40_848A, 0x40_848C, 0x40_8490, 0x40_8494];
const CONTROL: [u32; CHANNELS] = [0x40_84A0, 0x40_84A2, 0x40_84A4, 0x40_84A6, 0x40_84A8, 0x40_84AA, 0x40_84AC, 0x40_84B0, 0x40_84B4];

/// Status bits.
pub const ENDED: u8 = 1 << 1;
pub const RAN_OUT: u8 = 1 << 0;
/// A fill from storage met bad parity or an error it cannot correct.
pub const ERROR: u8 = 1 << 3;
/// Control bits 0 and 1: the channel works on its buffer alone.
pub const BUFFER_ONLY: u8 = 0x03;
pub const BUFFER_LEN: usize = 64;
const BURST: u32 = 32;
/// Control: storage to device.
pub const TO_DEVICE: u8 = 1 << 4;
/// Control: the card's own storage (clear: the system's, through a list).
pub const LOCAL: u8 = 1 << 5;
/// A list element's flags: the last.
pub const LAST: u16 = 1 << 8;
/// The most elements a list is followed for.
pub const LIST_MAX: usize = 256;
/// The bits of an address that hold.
pub const ADDRESS_BITS: u32 = 0x1F_FFFF;
/// The bits of a control byte that hold, for channels 0-7 and for channel 8; channel 8's bit 5
/// always reads 1.
const CONTROL_BITS: u8 = 0x77;
const BUS_CONTROL_BITS: u8 = 0x57;
const BUS_CONTROL_SET: u8 = 0x20;

/// What a start word asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Started {
    /// Channels started, bit n for channel n.
    pub local: u16,
    pub bus: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Channel {
    pub address: u32,
    pub count: u16,
    pub status: u8,
    pub control: u8,
    pub active: bool,
    /// Bytes a fill from storage put in the buffer that no device has taken yet: they are the
    /// ones just below `address`.
    pub ahead: u16,
}

impl Channel {
    /// The bytes the count allows.
    pub fn capacity(&self) -> usize {
        if self.count == 0 {
            0x1_0000
        } else {
            usize::from(self.count)
        }
    }

    /// Bytes from a device into storage, as many as the count allows: the status says whether
    /// the device ended the transfer or the count ran out first.
    pub fn to_storage(&mut self, data: &[u8], ram: &mut [u8]) {
        let n = data.len().min(self.capacity());
        for (k, &b) in data[..n].iter().enumerate() {
            if let Some(r) = ram.get_mut(self.address.wrapping_add(k as u32) as usize) {
                *r = b;
            }
        }
        self.moved(n, data.len() > n);
    }

    /// Bytes from storage for a device: those fetched ahead into `buffer` (this channel's 64
    /// bytes of the buffer storage), then the rest of the count.
    pub fn from_storage(&mut self, ram: &[u8], buffer: &[u8]) -> Vec<u8> {
        let ahead = u32::from(std::mem::take(&mut self.ahead));
        let first = self.address.wrapping_sub(ahead);
        let mut out: Vec<u8> = (0..ahead).map(|k| buffer[(first.wrapping_add(k) & 0x3F) as usize]).collect();
        let n = if ahead > 0 && self.count == 0 { 0 } else { self.capacity() };
        out.extend((0..n).map(|k| ram.get(self.address.wrapping_add(k as u32) as usize).copied().unwrap_or(0)));
        self.moved(n, false);
        out
    }

    /// The channel moves its device's bytes to and from the system's storage through a list
    /// (control bit 5 clear).
    pub fn through_list(&self) -> bool {
        self.control & LOCAL == 0
    }

    /// The list at the channel's address: (the system's address, the length) of each area, to
    /// the one marked last (at most [`LIST_MAX`]).
    fn list(&self, ram: &[u8]) -> Vec<(u32, usize)> {
        let mut areas = Vec::new();
        let mut at = (self.address & ADDRESS_BITS) as usize;
        while areas.len() < LIST_MAX {
            let Some(e) = ram.get(at..at + 8) else { break };
            areas.push((u32::from_be_bytes([e[4], e[5], e[6], e[7]]), usize::from(u16::from_be_bytes([e[2], e[3]]))));
            if u16::from_be_bytes([e[0], e[1]]) & LAST != 0 {
                break;
            }
            at += 8;
        }
        areas
    }

    /// A device's bytes into the system's storage through the list, as many as the count
    /// allows.
    pub fn to_system(&mut self, data: &[u8], ram: &[u8], system: &mut dyn System) {
        let n = data.len().min(self.capacity());
        let mut done = 0;
        let mut ok = true;
        for (addr, len) in self.list(ram) {
            if done >= n {
                break;
            }
            let k = len.min(n - done);
            ok &= system.store(addr, &data[done..done + k]);
            done += k;
        }
        self.listed(done, ok && done == n);
    }

    /// The system's bytes for a device through the list, as many as the count says.
    pub fn from_system(&mut self, ram: &[u8], system: &mut dyn System) -> Vec<u8> {
        let n = self.capacity();
        let mut out = Vec::with_capacity(n);
        let mut ok = true;
        for (addr, len) in self.list(ram) {
            if out.len() >= n {
                break;
            }
            let mut piece = vec![0u8; len.min(n - out.len())];
            ok &= system.fetch(addr, &mut piece);
            out.extend_from_slice(&piece);
        }
        let done = out.len();
        out.resize(n, 0);
        self.listed(done, ok && done == n);
        out
    }

    fn listed(&mut self, n: usize, ok: bool) {
        self.count = self.count.wrapping_sub(n as u16);
        self.status = if ok { ENDED } else { ENDED | ERROR };
        self.active = false;
    }

    /// The channel has bytes for its device: it is started, or a fill left bytes in its buffer.
    pub fn ready(&self) -> bool {
        self.active || self.ahead > 0
    }

    fn moved(&mut self, n: usize, ran_out: bool) {
        self.address = self.address.wrapping_add(n as u32);
        self.count = self.count.wrapping_sub(n as u16);
        self.status = if ran_out { RAN_OUT } else { ENDED };
        self.active = ran_out;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dma {
    pub channels: [Channel; CHANNELS],
}

/// Which field of which channel an address is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    AddressHigh,
    AddressLow,
    Count,
    Status,
    Control,
}

fn field(addr: u32) -> Option<(usize, Field)> {
    (0..CHANNELS).find_map(|n| {
        let f = if addr == ADDRESS[n] {
            Field::AddressHigh
        } else if addr == ADDRESS[n] + 2 {
            Field::AddressLow
        } else if n < CHANNELS - 1 && addr == COUNT[n] {
            Field::Count
        } else if addr == STATUS[n] {
            Field::Status
        } else if addr == CONTROL[n] {
            Field::Control
        } else {
            return None;
        };
        Some((n, f))
    })
}

/// Where channel `n`'s buffer starts in the bus adapter's buffer storage.
pub fn buffer_at(n: usize) -> usize {
    if n == 7 {
        0x200
    } else {
        BUFFER_LEN * n
    }
}

/// A channel with this control byte, started with nothing under way at its device, works on
/// its buffer alone.
pub fn buffer_only(control: u8) -> bool {
    control & BUFFER_ONLY == BUFFER_ONLY && (control & TO_DEVICE != 0 || control & 0x20 == 0)
}

/// What a fill from storage met, as the board checks it.
pub trait Fetch {
    /// `len` bytes from `addr` arrive good: no bad parity, nothing the check bits cannot correct.
    fn good(&mut self, ram: &[u8], addr: u32, len: usize) -> bool;
}

impl Dma {
    /// The channels' events, bit `7 - n` for channel `n` (0-7).
    pub fn events(&self) -> u8 {
        (0..8).filter(|&n| self.channels[n].status & 0x3F != 0).fold(0, |e, n| e | 0x80 >> n)
    }

    /// The channels whose status has [`ERROR`], bit `7 - n` for channel `n` (0-7).
    pub fn errors(&self) -> u8 {
        (0..8).filter(|&n| self.channels[n].status & ERROR != 0).fold(0, |e, n| e | 0x80 >> n)
    }

    /// Channel `n` (0-7), just started with control bits 0 and 1 set, works on its buffer
    /// (`buffer` = the bus adapter's buffer storage).
    pub fn buffer_only(&mut self, n: usize, ram: &mut [u8], buffer: &mut [u8], fetch: &mut dyn Fetch) {
        let c = &mut self.channels[n];
        let base = buffer_at(n);
        let start = c.address;
        if c.control & TO_DEVICE != 0 {
            let count = c.capacity();
            let (mut a, mut moved) = (start, 0usize);
            while moved < count {
                let len = ((a | (BURST - 1)) + 1 - a) as usize;
                if moved + len > BUFFER_LEN {
                    break;
                }
                let len = len.min(count - moved);
                moved += len;
                a += len as u32;
            }
            if !fetch.good(ram, start, moved) {
                c.status = ERROR;
                c.active = false;
                return;
            }
            for k in 0..moved as u32 {
                let at = start.wrapping_add(k);
                buffer[base + (at & 0x3F) as usize] = ram.get(at as usize).copied().unwrap_or(0);
            }
            c.address = a & ADDRESS_BITS;
            c.count = c.count.wrapping_sub(moved as u16);
            c.ahead = moved as u16;
            c.status = RAN_OUT;
        } else {
            let n = c.capacity().min(BUFFER_LEN);
            for k in 0..n as u32 {
                let at = start.wrapping_add(k);
                if let Some(r) = ram.get_mut(at as usize) {
                    *r = buffer[base + (at & 0x3F) as usize];
                }
            }
            c.address = start.wrapping_add(n as u32) & ADDRESS_BITS;
            c.count = c.count.wrapping_sub(n as u16);
            c.status = ENDED;
        }
        c.active = false;
    }

    pub fn contains(addr: u32) -> bool {
        (0x40_8420..0x40_84B8).contains(&addr)
    }

    fn control(n: usize, held: u8) -> u8 {
        if n == BUS_CHANNEL {
            held | BUS_CONTROL_SET
        } else {
            held
        }
    }

    pub fn read(&self, addr: u32, size: Size) -> Result<u32, NotModelled> {
        if addr == START && size == Size::Word {
            return Ok(0);
        }
        let (n, f) = field(addr & !1).ok_or(NotModelled)?;
        let c = &self.channels[n];
        let odd = addr & 1 != 0;
        Ok(match (f, size, odd) {
            (Field::AddressHigh, Size::Long, false) => c.address,
            (Field::AddressHigh, Size::Word, false) => c.address >> 16,
            (Field::AddressLow, Size::Word, false) => c.address & 0xFFFF,
            (Field::Count, Size::Word, false) => u32::from(c.count),
            (Field::Status, Size::Byte, false) => u32::from(c.status),
            (Field::Status, Size::Word, false) => u32::from(c.status) << 8,
            (Field::Control, Size::Byte, false) => u32::from(Self::control(n, c.control)),
            (Field::Control, Size::Word, false) => u32::from(Self::control(n, c.control)) << 8,
            _ => return Err(NotModelled),
        })
    }

    /// A write; a start word gives what it started.
    pub fn write(&mut self, addr: u32, size: Size, value: u32) -> Result<Started, NotModelled> {
        if addr == START && size == Size::Word {
            let mut s = Started { local: 0, bus: value & BUS_CHANNEL_START != 0 };
            for (n, c) in self.channels.iter_mut().enumerate() {
                if value & (0x8000 >> n) != 0 {
                    c.active = true;
                    c.ahead = 0;
                    c.status = ENDED;
                    s.local |= 1 << n;
                }
            }
            if s.bus {
                self.channels[BUS_CHANNEL].active = true;
            }
            return Ok(s);
        }
        // the two words between the status registers of channels 6, 7 and 8 (`40848E`,
        // `408492`): the card's program drops every status with one word written over
        // `408480-408495`; a write there holds nothing (a stand-in's choice)
        if matches!(addr & !1, 0x40_848E | 0x40_8492) && size != Size::Long {
            return Ok(Started::default());
        }
        let (n, f) = field(addr & !1).ok_or(NotModelled)?;
        let odd = addr & 1 != 0;
        let c = &mut self.channels[n];
        match (f, size, odd) {
            (Field::AddressHigh | Field::AddressLow | Field::Count, _, _) if c.active => {}
            (Field::AddressHigh, Size::Long, false) => c.address = value,
            (Field::AddressHigh, Size::Word, false) => c.address = (c.address & 0xFFFF) | value << 16,
            (Field::AddressLow, Size::Word, false) => c.address = (c.address & 0xFFFF_0000) | (value & 0xFFFF),
            (Field::AddressHigh | Field::AddressLow, Size::Byte, _) => {
                let shift = match (f, odd) {
                    (Field::AddressHigh, false) => 24,
                    (Field::AddressHigh, true) => 16,
                    (_, false) => 8,
                    (_, true) => 0,
                };
                c.address = (c.address & !(0xFF << shift)) | (value & 0xFF) << shift;
            }
            (Field::Count, Size::Word, false) => c.count = value as u16,
            (Field::Status, Size::Byte, false) | (Field::Status, Size::Word, false) => {
                let bits = if size == Size::Word { (value >> 8) as u8 } else { value as u8 };
                c.status &= !bits;
                if bits & ENDED != 0 {
                    c.active = false;
                }
            }
            (Field::Control, Size::Byte, false) => c.control = value as u8 & if n == BUS_CHANNEL { BUS_CONTROL_BITS } else { CONTROL_BITS },
            _ => return Err(NotModelled),
        }
        c.address &= ADDRESS_BITS;
        Ok(Started::default())
    }
}

impl solstice_formats::state::State for Dma {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        for c in &self.channels {
            w.put(&(c.address, c.count, c.status, c.control, c.active, c.ahead));
        }
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let mut d = Dma::default();
        for c in d.channels.iter_mut() {
            (c.address, c.count, c.status, c.control, c.active, c.ahead) = r.get()?;
        }
        Ok(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_started_channel_moves_bytes_and_reports_how_it_ended() {
        let mut d = Dma::default();
        d.write(0x40_8424, Size::Long, 0x1000).unwrap();
        d.write(0x40_8462, Size::Word, 4).unwrap();
        d.write(0x40_84A2, Size::Byte, 0x20).unwrap();
        assert_eq!(d.write(START, Size::Word, 0x4000), Ok(Started { local: 2, bus: false }));
        d.write(0x40_8424, Size::Long, 0x2000).unwrap();
        assert_eq!(d.read(0x40_8424, Size::Long), Ok(0x1000), "a started channel keeps its address");
        let mut ram = vec![0u8; 0x2000];
        d.channels[1].to_storage(&[1, 2, 3, 4, 5, 6], &mut ram);
        assert_eq!(&ram[0x1000..0x1006], &[1, 2, 3, 4, 0, 0]);
        assert_eq!((d.read(0x40_8482, Size::Byte), d.read(0x40_8462, Size::Word)), (Ok(u32::from(RAN_OUT)), Ok(0)));
        d.write(0x40_8482, Size::Word, 0x0300).unwrap();
        assert_eq!(d.read(0x40_8482, Size::Byte), Ok(0));
        d.channels[1].count = 2;
        d.channels[1].to_storage(&[7], &mut ram);
        assert_eq!((d.channels[1].status, d.channels[1].active), (ENDED, false));
        assert_eq!(d.read(0x40_84B5, Size::Byte), Err(NotModelled));
    }

    #[test]
    fn the_bus_channel_is_started_by_its_own_bit() {
        let mut d = Dma::default();
        assert_eq!(d.write(START, Size::Word, BUS_CHANNEL_START), Ok(Started { local: 0, bus: true }));
        assert!(d.channels[BUS_CHANNEL].active);
    }

    #[test]
    fn addresses_and_control_bytes_hold_only_their_bits() {
        let mut d = Dma::default();
        d.write(0x40_8420, Size::Long, 0xFFFF_FFFF).unwrap();
        assert_eq!(d.read(0x40_8420, Size::Word), Ok(0x001F));
        assert_eq!(d.read(0x40_8422, Size::Word), Ok(0xFFFF));
        d.write(0x40_84A0, Size::Byte, 0xFF).unwrap();
        assert_eq!(d.read(0x40_84A0, Size::Byte), Ok(0x77));
        assert_eq!(d.read(0x40_84B4, Size::Byte), Ok(0x20), "channel 8's bit 5");
        d.write(0x40_84B4, Size::Byte, 0x8F).unwrap();
        assert_eq!(d.read(0x40_84B4, Size::Byte), Ok(0x27));
    }

    struct AllGood;

    impl Fetch for AllGood {
        fn good(&mut self, _: &[u8], _: u32, _: usize) -> bool {
            true
        }
    }

    struct Bad;

    impl Fetch for Bad {
        fn good(&mut self, _: &[u8], _: u32, _: usize) -> bool {
            false
        }
    }

    #[test]
    fn a_buffer_only_fill_stops_before_a_burst_that_does_not_fit() {
        let mut ram: Vec<u8> = (0..=255).collect();
        let mut buffer = vec![0u8; 0x3F0];
        for (start, end) in [(0x00u32, 0x40u32), (0x30, 0x60), (0x3F, 0x60), (0x09, 0x40)] {
            let mut d = Dma::default();
            d.write(0x40_8464, Size::Word, 0x100).unwrap();
            d.write(0x40_84A4, Size::Byte, 0x33).unwrap();
            d.write(0x40_8428, Size::Long, start).unwrap();
            d.write(START, Size::Word, 0x2000).unwrap();
            d.buffer_only(2, &mut ram, &mut buffer, &mut AllGood);
            assert_eq!(d.read(0x40_8428, Size::Long), Ok(end), "from {start:#x}");
            assert_eq!(d.read(0x40_8484, Size::Byte), Ok(1));
            assert_eq!(buffer[0x80 + (end as usize - 1) % 64], (end - 1) as u8);
        }
    }

    #[test]
    fn the_words_between_the_last_status_registers_take_a_write_and_hold_nothing() {
        let mut d = Dma::default();
        for at in (0x40_8480..=0x40_8494).step_by(2) {
            assert!(d.write(at, Size::Word, 0xFF00).is_ok(), "{at:x}");
        }
        assert!(d.read(0x40_848E, Size::Word).is_err(), "nothing to read there");
    }

    #[test]
    fn a_buffer_only_channel_empties_into_storage_and_its_event_shows() {
        let mut ram = vec![0u8; 0x100];
        let mut buffer = vec![0u8; 0x3F0];
        buffer[0x40..0x48].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let mut d = Dma::default();
        d.write(0x40_8462, Size::Word, 8).unwrap();
        d.write(0x40_84A2, Size::Byte, 0x03).unwrap();
        d.write(0x40_8424, Size::Long, 0x80).unwrap();
        assert_eq!(d.events(), 0);
        d.write(START, Size::Word, 0x4000).unwrap();
        d.buffer_only(1, &mut ram, &mut buffer, &mut AllGood);
        assert_eq!(&ram[0x80..0x88], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!((d.read(0x40_8424, Size::Long), d.read(0x40_8482, Size::Byte)), (Ok(0x88), Ok(2)));
        assert_eq!(d.events(), 0x40);
        d.write(0x40_8482, Size::Byte, 0x3F).unwrap();
        assert_eq!(d.events(), 0);
        d.write(0x40_84A2, Size::Byte, 0x33).unwrap();
        d.write(START, Size::Word, 0x4000).unwrap();
        d.buffer_only(1, &mut ram, &mut buffer, &mut Bad);
        assert_eq!(d.read(0x40_8482, Size::Byte), Ok(u32::from(ERROR)));
    }
}
