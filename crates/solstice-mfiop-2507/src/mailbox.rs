//! The bus adapter: the buffer storage at `408000`, the outbound mailbox in it, the inbound
//! ring in the card's storage, and the bus channel into the system's storage.
//!
//! | register | what |
//! |---|---|
//! | `408000-4083EF` | buffer storage: the DMA channels' buffers; the mailbox at `4082C0`; the bus channel's descriptor at `408350`; each byte with its parity |
//! | `4083F0-4083FF` | configuration bytes: they hold what the card's code writes |
//! | `408402` (word) | where the next inbound message goes in the card's storage |
//! | `408400`, `408404`, `408406`, `408408` (words) | they hold what is written, under masks: the low five bits, five bits, all sixteen, `FF7C`; the high byte of `408408` masks the DMA channels' events ([`Mailbox::channel_mask`]) |
//! | the rest of `408400-40841F` | registers the card's code writes and reads (a mask at `408416`, status at `40840B`, `408414`, `408418`, `40841A`); a stand-in's choice: they report nothing (they read 0) and a write changes nothing |
//! | `40840D` | start: a write sends the mailbox |
//! | `40840F` | the status the last send was answered with (seven bits) |
//! | `408410` (word, or either byte) | control: bits 0-13 hold what is written; bit 14 says no unit answered the last send; a write drops it.  Bit 6 says the card is on the bus as a unit that has made itself known: the card's ROM sets it as it starts the program it loaded, and a program announces itself to the system (its message to unit 0) only when it finds the bit clear |
//! | `40841E` (word) | events, each dropped by writing it: bit 2 a send answered, bit 3 a message came, bit 4 a write into the buffer storage came with bad parity, bit 6 the bus channel done |
//!
//! The mailbox: the unit (word `2C0`), the port (`2C2`), the function (long `2C4`) and two data
//! longs (`2C8`, `2CC`); the answer's two longs come back in the data longs.  A send is answered
//! [`SEND_NS`] after its start.  An inbound message is sixteen bytes stored where `408402`
//! points, the pointer stepped by sixteen within [`RING`]; bits 3 and 6 of the events request
//! level 4.
//!
//! The bus channel's descriptor: the unit (word `350`), the byte count (`352`), the system's
//! address (long `354`) and the address reached (long `35C`).  It moves between that address
//! and channel 8's address in the card's storage; control bit 4 says the system's storage is
//! the source.  It ends [`BUS_CHANNEL_NS`] after its start, plus [`BUS_BYTE_NS`] a byte, with
//! channel 8's status "ended" (the status word `0200`) and event bit 6; dropping the channel's
//! "ended" drops the event too.
//!
//! The buffer storage checks the parity of what the processor writes into it: a write with bad
//! parity (the board makes the processor's writes carry it, [`Mailbox::parity_forced`]) raises
//! event bit 4 and is stored with its bad parity; a read of a byte stored so is reported to the
//! board ([`Mailbox::take_parity_error`]).  A write with good parity makes the bytes good again.

use crate::dma::{Channel, ENDED, TO_DEVICE};
use crate::{Answer, NotModelled, Send, System, Time};
use solstice_cpu_m68k::Size;

pub const BUFFER: std::ops::Range<u32> = 0x40_8000..0x40_83F0;
pub const CONFIG: std::ops::Range<u32> = 0x40_83F0..0x40_8400;
pub const MAILBOX: u32 = 0x40_82C0;
pub const INBOUND_POINTER: u32 = 0x40_8402;
pub const START: u32 = 0x40_840D;
pub const STATUS: u32 = 0x40_840F;
pub const SELECT: u32 = 0x40_8410;
pub const EVENTS: u32 = 0x40_841E;
const REGISTERS: std::ops::Range<u32> = 0x40_8400..0x40_8420;
const DESCRIPTOR: u32 = 0x40_8350;
/// Words that hold what is written: (address, the bits that hold).
const HELD: [(u32, u16); 4] = [(0x40_8400, 0x001F), (0x40_8404, 0x001F), (0x40_8406, 0xFFFF), (0x40_8408, 0xFF7C)];
/// Where inbound messages go in the card's storage.
pub const RING: std::ops::Range<u32> = 0xCC00..0xDC00;

/// From a send's start to its answer, unless the system says otherwise
/// ([`crate::System::answer_ns`]): a stand-in's choice within what the card's program allows.
/// While its direct select waits (its flag at `3F56` set), the program's send loop looks at the
/// answer bit (`40841E` bit 2) once a pass and gives up on its second pass, about 40
/// instructions after the start: the answer has to come within that.
pub const SEND_NS: u64 = 10_000;
/// The bus channel's start-up and its rate: a stand-in's choice.
pub const BUS_CHANNEL_NS: u64 = 200_000;
pub const BUS_BYTE_NS: u64 = 100;

pub const SENT: u16 = 1 << 2;
pub const CAME: u16 = 1 << 3;
pub const PARITY: u16 = 1 << 4;
pub const BUS_DONE: u16 = 1 << 6;
const NO_UNIT: u16 = 1 << 14;

/// What the card is waiting for from the bus.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pending {
    Answer { at: Time, answer: Answer },
    BusChannel { at: Time },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mailbox {
    buffer: Vec<u8>,
    /// The buffer's bytes stored with bad parity.
    bad: Vec<bool>,
    /// The processor's writes carry bad parity.
    pub parity_forced: bool,
    /// A read found a byte with bad parity.
    parity_error: bool,
    config: [u8; 16],
    held: [u16; 4],
    pointer: u16,
    status: u8,
    select: u16,
    events: u16,
    pending: Vec<Pending>,
    /// Every send, in order.
    pub sent: Vec<(Time, Send)>,
}

impl Default for Mailbox {
    fn default() -> Mailbox {
        Mailbox { buffer: vec![0; (BUFFER.end - BUFFER.start) as usize], bad: vec![false; (BUFFER.end - BUFFER.start) as usize], parity_forced: false, parity_error: false, config: [0; 16], held: [0; 4], pointer: 0, status: 0, select: 0, events: 0, pending: Vec::new(), sent: Vec::new() }
    }
}

fn get(bytes: &[u8], at: usize, size: Size) -> u32 {
    bytes[at..at + size.bytes() as usize].iter().fold(0, |v, &b| v << 8 | u32::from(b))
}

fn put(bytes: &mut [u8], at: usize, size: Size, value: u32) {
    let n = size.bytes() as usize;
    bytes[at..at + n].copy_from_slice(&value.to_be_bytes()[4 - n..]);
}

impl Mailbox {
    pub fn contains(addr: u32) -> bool {
        (BUFFER.start..0x40_8420).contains(&addr)
    }

    fn long(&self, addr: u32) -> u32 {
        get(&self.buffer, (addr - BUFFER.start) as usize, Size::Long)
    }

    fn word(&self, addr: u32) -> u32 {
        get(&self.buffer, (addr - BUFFER.start) as usize, Size::Word)
    }

    pub fn next_event(&self) -> Option<Time> {
        self.pending.iter().map(|p| match p {
            Pending::Answer { at, .. } | Pending::BusChannel { at } => *at,
        }).min()
    }

    /// The level-4 request.
    /// The sends logged so far, taken from the log.
    pub fn take_sent(&mut self) -> Vec<(Time, Send)> {
        std::mem::take(&mut self.sent)
    }

    pub fn requesting(&self) -> bool {
        self.events & (CAME | BUS_DONE) != 0
    }

    pub fn read(&mut self, addr: u32, size: Size) -> Result<u32, NotModelled> {
        let n = size.bytes();
        if BUFFER.contains(&addr) && addr + n <= BUFFER.end {
            let at = (addr - BUFFER.start) as usize;
            self.parity_error |= self.bad[at..at + n as usize].iter().any(|&b| b);
            return Ok(get(&self.buffer, at, size));
        }
        if CONFIG.contains(&addr) && addr + n <= CONFIG.end {
            return Ok(get(&self.config, (addr - CONFIG.start) as usize, size));
        }
        if let Some(k) = HELD.iter().position(|h| h.0 == addr & !1) {
            return match (size, addr & 1) {
                (Size::Word, 0) => Ok(u32::from(self.held[k])),
                (Size::Byte, 0) => Ok(u32::from(self.held[k] >> 8)),
                (Size::Byte, _) => Ok(u32::from(self.held[k] & 0xFF)),
                _ => Err(NotModelled),
            };
        }
        match (addr, size) {
            (INBOUND_POINTER, Size::Word) => Ok(u32::from(self.pointer)),
            (STATUS, Size::Byte) => Ok(u32::from(self.status)),
            (SELECT, Size::Word) => Ok(u32::from(self.select)),
            (SELECT, Size::Byte) => Ok(u32::from(self.select >> 8)),
            (a, Size::Byte) if a == SELECT + 1 => Ok(u32::from(self.select as u8)),
            (EVENTS, Size::Word) => Ok(u32::from(self.events)),
            (a, _) if REGISTERS.contains(&a) && a + n <= REGISTERS.end => Ok(0),
            _ => Err(NotModelled),
        }
    }

    pub fn write(&mut self, addr: u32, size: Size, value: u32, now: Time, system: &mut dyn System) -> Result<(), NotModelled> {
        let n = size.bytes();
        if BUFFER.contains(&addr) && addr + n <= BUFFER.end {
            let at = (addr - BUFFER.start) as usize;
            put(&mut self.buffer, at, size, value);
            self.bad[at..at + n as usize].fill(self.parity_forced);
            if self.parity_forced {
                self.events |= PARITY;
            }
            return Ok(());
        }
        if CONFIG.contains(&addr) && addr + n <= CONFIG.end {
            put(&mut self.config, (addr - CONFIG.start) as usize, size, value);
            return Ok(());
        }
        if let Some(k) = HELD.iter().position(|h| h.0 == addr & !1) {
            let v = match (size, addr & 1) {
                (Size::Word, 0) => value as u16,
                (Size::Byte, 0) => (self.held[k] & 0xFF) | (value as u16) << 8,
                (Size::Byte, _) => (self.held[k] & 0xFF00) | (value as u16 & 0xFF),
                _ => return Err(NotModelled),
            };
            self.held[k] = v & HELD[k].1;
            return Ok(());
        }
        match (addr, size) {
            (INBOUND_POINTER, Size::Word) => self.pointer = value as u16,
            (START, Size::Byte) => {
                let send = Send { start: value as u8, unit: self.word(MAILBOX) as u16, port: self.word(MAILBOX + 2) as u16, function: self.long(MAILBOX + 4), data: [self.long(MAILBOX + 8), self.long(MAILBOX + 12)] };
                crate::log(&mut self.sent, (now, send));
                let answer = system.send(send);
                let after = system.answer_ns(&send);
                self.pending.push(Pending::Answer { at: now.after(after), answer });
            }
            (SELECT, Size::Word) => self.select = value as u16 & 0x3FFF,
            (SELECT, Size::Byte) => self.select = (self.select & 0x00FF) | (value as u16) << 8 & 0x3F00,
            (a, Size::Byte) if a == SELECT + 1 => self.select = (self.select & 0x3F00) | (value as u16 & 0xFF),
            (EVENTS, Size::Word) => self.events &= !(value as u16 & (SENT | CAME | PARITY)),
            (a, _) if REGISTERS.contains(&a) && a + n <= REGISTERS.end => {}
            _ => return Err(NotModelled),
        }
        Ok(())
    }

    /// The high byte of `408408`: bit `7 - n` set holds back the event of DMA channel `n`.
    pub fn channel_mask(&self) -> u8 {
        (self.held[3] >> 8) as u8
    }

    /// The buffer storage (`408000-4083EF`), as the DMA channels fill and empty it.
    pub fn buffer_mut(&mut self) -> &mut [u8] {
        &mut self.buffer
    }

    /// A read of the buffer storage found bad parity since the last call.
    pub fn take_parity_error(&mut self) -> bool {
        std::mem::take(&mut self.parity_error)
    }

    /// The bus channel was started: it moves its bytes when it ends.
    pub fn start_bus_channel(&mut self, now: Time) {
        let bytes = u64::from(self.word(DESCRIPTOR + 2));
        self.pending.push(Pending::BusChannel { at: now.after(BUS_CHANNEL_NS + bytes * BUS_BYTE_NS) });
    }

    /// The card's code dropped "ended" in the bus channel's status.
    pub fn bus_channel_acknowledged(&mut self) {
        self.events &= !BUS_DONE;
    }

    /// What is due at or before `now`.
    pub fn advance(&mut self, now: Time, channel: &mut Channel, ram: &mut [u8], system: &mut dyn System) {
        let (due, waiting): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut self.pending).into_iter().partition(|p| match p {
            Pending::Answer { at, .. } | Pending::BusChannel { at } => *at <= now,
        });
        self.pending = waiting;
        for p in due {
            match p {
                Pending::Answer { answer: Answer::Completed { status, reply }, .. } => {
                    self.status = status & 0x7F;
                    let at = (MAILBOX + 8 - BUFFER.start) as usize;
                    put(&mut self.buffer, at, Size::Long, reply[0]);
                    put(&mut self.buffer, at + 4, Size::Long, reply[1]);
                    self.events |= SENT;
                }
                Pending::Answer { answer: Answer::NoUnit, .. } => self.select |= NO_UNIT,
                Pending::BusChannel { .. } => {
                    let count = self.word(DESCRIPTOR + 2) as usize;
                    let at = self.long(DESCRIPTOR + 4);
                    let local = channel.address as usize;
                    let ok = if channel.control & TO_DEVICE != 0 {
                        let mut buf = vec![0; count];
                        let ok = system.fetch(at, &mut buf);
                        if let Some(r) = ram.get_mut(local..local + count).filter(|_| ok) {
                            r.copy_from_slice(&buf);
                        }
                        ok
                    } else {
                        ram.get(local..local + count).is_some_and(|b| system.store(at, b))
                    };
                    let reached = if ok { at.wrapping_add(count as u32) } else { at };
                    let r = (DESCRIPTOR + 0xC - BUFFER.start) as usize;
                    put(&mut self.buffer, r, Size::Long, reached);
                    // a stand-in's choice: a transfer the system refuses ends with status bit 2
                    channel.status = ENDED | if ok { 0 } else { 1 << 2 };
                    channel.active = false;
                    self.events |= BUS_DONE;
                }
            }
        }
    }

    /// A message from the system: stored where the pointer says; `false` when the pointer is
    /// not in the ring.
    pub fn deliver(&mut self, message: [u32; 4], ram: &mut [u8]) -> bool {
        let at = u32::from(self.pointer);
        if !RING.contains(&at) || at % 16 != 0 {
            return false;
        }
        for (k, long) in message.iter().enumerate() {
            let a = at as usize + 4 * k;
            ram[a..a + 4].copy_from_slice(&long.to_be_bytes());
        }
        self.pointer = if at + 16 == RING.end { RING.start } else { at + 16 } as u16;
        self.events |= CAME;
        true
    }
}

impl solstice_formats::state::State for Mailbox {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.bytes(&self.buffer);
        w.put(&(self.config, self.pointer, self.status, self.select, self.events));
        let pending: Vec<(u8, Time, u8, [u32; 2])> = self.pending.iter().map(|p| match p {
            Pending::Answer { at, answer: Answer::Completed { status, reply } } => (0, *at, *status, *reply),
            Pending::Answer { at, answer: Answer::NoUnit } => (1, *at, 0, [0; 2]),
            Pending::BusChannel { at } => (2, *at, 0, [0; 2]),
        }).collect();
        w.put(&pending);
        w.put(&(self.bad.clone(), self.parity_forced, self.parity_error, self.held));
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let mut m = Mailbox::default();
        let b = r.bytes()?;
        if b.len() != m.buffer.len() {
            return Err(r.error("the bus adapter's buffer is not this board's size"));
        }
        m.buffer.copy_from_slice(b);
        (m.config, m.pointer, m.status, m.select, m.events) = r.get()?;
        let pending: Vec<(u8, Time, u8, [u32; 2])> = r.get()?;
        for (kind, at, status, reply) in pending {
            m.pending.push(match kind {
                0 => Pending::Answer { at, answer: Answer::Completed { status, reply } },
                1 => Pending::Answer { at, answer: Answer::NoUnit },
                2 => Pending::BusChannel { at },
                _ => return Err(r.error("not a pending bus event")),
            });
        }
        let bad: Vec<bool>;
        (bad, m.parity_forced, m.parity_error, m.held) = r.get()?;
        if bad.len() != m.bad.len() {
            return Err(r.error("the bus adapter's buffer is not this board's size"));
        }
        m.bad = bad;
        Ok(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A system that answers unit 0 and has 64 bytes of storage at 0x1000.
    struct Small(Vec<u8>);

    impl System for Small {
        fn send(&mut self, s: Send) -> Answer {
            if s.unit == 0 {
                Answer::Completed { status: 0x21, reply: [s.data[0] + 1, 7] }
            } else {
                Answer::NoUnit
            }
        }
        fn fetch(&mut self, addr: u32, into: &mut [u8]) -> bool {
            let at = addr.wrapping_sub(0x1000) as usize;
            self.0.get(at..at + into.len()).map(|b| into.copy_from_slice(b)).is_some()
        }
        fn store(&mut self, addr: u32, from: &[u8]) -> bool {
            let at = addr.wrapping_sub(0x1000) as usize;
            self.0.get_mut(at..at + from.len()).map(|b| b.copy_from_slice(from)).is_some()
        }
    }

    /// A system that answers when it says.
    struct Timed(u64);

    impl System for Timed {
        fn send(&mut self, _: Send) -> Answer {
            Answer::Completed { status: 0, reply: [0, 0] }
        }
        fn fetch(&mut self, _: u32, _: &mut [u8]) -> bool {
            false
        }
        fn store(&mut self, _: u32, _: &[u8]) -> bool {
            false
        }
        fn answer_ns(&mut self, _: &Send) -> u64 {
            self.0
        }
    }

    #[test]
    fn the_system_says_when_a_send_is_answered() {
        let mut m = Mailbox::default();
        let mut sys = Timed(3_000);
        let t0 = Time::from_ns(0);
        m.write(START, Size::Byte, 1, t0, &mut sys).unwrap();
        let mut ch = Channel::default();
        let mut ram = vec![0u8; 0x1_0000];
        m.advance(t0.after(2_999), &mut ch, &mut ram, &mut sys);
        assert_eq!(m.read(EVENTS, Size::Word), Ok(0));
        m.advance(t0.after(3_000), &mut ch, &mut ram, &mut sys);
        assert_eq!(m.read(EVENTS, Size::Word), Ok(u32::from(SENT)));
        assert_eq!(m.take_sent().len(), 1);
        assert!(m.sent.is_empty(), "taken");
    }

    #[test]
    fn a_send_is_answered_a_moment_later() {
        let mut m = Mailbox::default();
        let mut s = Small(vec![0; 64]);
        let t0 = Time::from_ns(0);
        for (k, w) in [0u32, 0xCF, 0, 0x71, 0, 0x10, 0, 0].into_iter().enumerate() {
            m.write(MAILBOX + 2 * k as u32, Size::Word, w, t0, &mut s).unwrap();
        }
        m.write(START, Size::Byte, 1, t0, &mut s).unwrap();
        assert_eq!(m.sent[0].1, Send { start: 1, unit: 0, port: 0xCF, function: 0x71, data: [0x10, 0] });
        let mut ch = Channel::default();
        let mut ram = vec![0u8; 0x1_0000];
        m.advance(t0.after(SEND_NS - 1), &mut ch, &mut ram, &mut s);
        assert_eq!(m.read(EVENTS, Size::Word), Ok(0), "not at once");
        m.advance(t0.after(SEND_NS), &mut ch, &mut ram, &mut s);
        assert_eq!(m.read(EVENTS, Size::Word), Ok(u32::from(SENT)));
        assert_eq!((m.read(STATUS, Size::Byte), m.read(MAILBOX + 8, Size::Long), m.read(MAILBOX + 12, Size::Long)), (Ok(0x21), Ok(0x11), Ok(7)));
        m.write(EVENTS, Size::Word, u32::from(SENT), t0, &mut s).unwrap();
        assert_eq!(m.read(EVENTS, Size::Word), Ok(0));
        // a unit that does not answer: the control word says so
        m.write(MAILBOX, Size::Word, 0x1F, t0, &mut s).unwrap();
        m.write(SELECT, Size::Word, 1, t0, &mut s).unwrap();
        m.write(START, Size::Byte, 0, t0, &mut s).unwrap();
        m.advance(t0.after(2 * SEND_NS), &mut ch, &mut ram, &mut s);
        assert_eq!(m.read(SELECT, Size::Word), Ok(0x4001));
        m.write(SELECT, Size::Word, 1, t0, &mut s).unwrap();
        assert_eq!(m.read(SELECT + 1, Size::Byte), Ok(1));
        // the bits hold through byte writes, bit 6 with the others
        m.write(SELECT, Size::Byte, 0x01, t0, &mut s).unwrap();
        m.write(SELECT + 1, Size::Byte, 0x54, t0, &mut s).unwrap();
        assert_eq!(m.read(SELECT, Size::Word), Ok(0x0154));
    }

    #[test]
    fn a_message_that_comes_lands_in_the_ring_and_requests_level_4() {
        let mut m = Mailbox::default();
        let mut ram = vec![0u8; 0x1_0000];
        let mut s = Small(vec![]);
        assert!(!m.deliver([1, 2, 3, 4], &mut ram), "no ring yet");
        m.write(INBOUND_POINTER, Size::Word, RING.end - 16, Time::from_ns(0), &mut s).unwrap();
        assert!(m.deliver([0xCF, 2, 3, 4], &mut ram));
        assert_eq!(&ram[(RING.end - 12) as usize..(RING.end - 8) as usize], &[0, 0, 0, 2]);
        assert_eq!(m.read(INBOUND_POINTER, Size::Word), Ok(RING.start), "the pointer wraps");
        assert!(m.requesting());
        m.write(EVENTS, Size::Word, u32::from(CAME), Time::from_ns(0), &mut s).unwrap();
        assert!(!m.requesting());
    }

    #[test]
    fn the_bus_channel_moves_from_the_systems_storage_and_reports_its_end() {
        let mut m = Mailbox::default();
        let mut s = Small((0..64).collect());
        let t0 = Time::from_ns(0);
        m.write(DESCRIPTOR + 2, Size::Word, 8, t0, &mut s).unwrap();
        m.write(DESCRIPTOR + 4, Size::Long, 0x1004, t0, &mut s).unwrap();
        let mut ch = Channel { address: 0x2000, control: TO_DEVICE, active: true, ..Channel::default() };
        let mut ram = vec![0u8; 0x1_0000];
        m.start_bus_channel(t0);
        let end = m.next_event().unwrap();
        assert_eq!(end, t0.after(BUS_CHANNEL_NS + 8 * BUS_BYTE_NS));
        m.advance(end, &mut ch, &mut ram, &mut s);
        assert_eq!(&ram[0x2000..0x2008], &[4, 5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(m.read(DESCRIPTOR + 0xC, Size::Long), Ok(0x100C));
        assert!(m.requesting());
        assert_eq!(ch.status, ENDED);
        m.bus_channel_acknowledged();
        assert!(!m.requesting());
    }

    #[test]
    fn a_write_with_bad_parity_is_an_event_and_reads_back_as_an_error_until_rewritten() {
        let mut m = Mailbox::default();
        let mut s = Small(vec![0; 64]);
        let t0 = Time::from_ns(0);
        m.write(BUFFER.start, Size::Word, 0x07FF, t0, &mut s).unwrap();
        assert_eq!(m.read(EVENTS, Size::Word), Ok(0));
        m.read(BUFFER.start, Size::Word).unwrap();
        assert!(!m.take_parity_error());
        m.parity_forced = true;
        m.write(BUFFER.start + 2, Size::Word, 0xFF07, t0, &mut s).unwrap();
        m.parity_forced = false;
        assert_eq!(m.read(EVENTS, Size::Word), Ok(u32::from(PARITY)));
        m.write(EVENTS, Size::Word, 0x1C, t0, &mut s).unwrap();
        assert_eq!(m.read(EVENTS, Size::Word), Ok(0));
        assert_eq!(m.read(BUFFER.start + 3, Size::Byte), Ok(0x07));
        assert!(m.take_parity_error());
        assert!(!m.take_parity_error(), "taken once");
        m.write(BUFFER.start + 2, Size::Word, 0, t0, &mut s).unwrap();
        m.read(BUFFER.start + 2, Size::Word).unwrap();
        assert!(!m.take_parity_error());
    }

    #[test]
    fn four_words_hold_under_their_masks() {
        let mut m = Mailbox::default();
        let mut s = Small(vec![0; 64]);
        let t0 = Time::from_ns(0);
        for a in [0x40_8400, 0x40_8404, 0x40_8406, 0x40_8408] {
            m.write(a, Size::Word, 0xFFFF, t0, &mut s).unwrap();
        }
        let back: Vec<u32> = [0x40_8400, 0x40_8404, 0x40_8406, 0x40_8408].iter().map(|&a| m.read(a, Size::Word).unwrap()).collect();
        assert_eq!(back, [0x1F, 0x1F, 0xFFFF, 0xFF7C]);
        m.write(0x40_8409, Size::Byte, 0, t0, &mut s).unwrap();
        assert_eq!(m.read(0x40_8408, Size::Byte), Ok(0xFF));
        assert_eq!(m.read(0x40_8408, Size::Word), Ok(0xFF00));
    }
}
