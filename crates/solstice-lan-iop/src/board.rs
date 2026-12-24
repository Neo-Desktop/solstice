//! The card as its processor sees it: storage, the boot ROM, and the device registers.
//!
//! The map (24-bit addresses):
//!
//! | range | what |
//! |---|---|
//! | `000000-7FFFFF` | storage with parity, two banks of 4 MB; at reset the ROM answers at the first eight bytes |
//! | `C00000-C0FFFF` | the boot ROM, its vital product data at the top |
//! | `D00000-D0001F` | the LAN controller and its glue; nothing is fitted from there to `D3FFFF` |
//! | `DC0000-DDFFFF` | system control and the bus adapter |
//!
//! A register with no behaviour of its own is a latch: it reads back what was written.  The
//! ones that behave are in [`Board::read`] and [`Board::write`], each with what it does.

use solstice_cpu_m68k::{Bus, BusError, Size, Vector};

/// Storage: two banks of 4 MB, as the ROM sizes them and declares them in system control.
pub const RAM_LEN: u32 = 0x80_0000;
pub const ROM_BASE: u32 = 0xC0_0000;
pub const ROM_LEN: u32 = 0x1_0000;
const DEVICES: std::ops::Range<u32> = 0xD0_0000..0xDE_0000;
/// The LAN controller's own space beyond its registers, where nothing is fitted: an access
/// there is reported by the controller's glue (bit 3 of its status byte) with an interrupt at
/// level 6, on the vector the card's code put in the glue's second vector register (the first
/// is the controller's own interrupt: its handler gives the controller channel attention).  (The
/// card's diagnostics try six addresses there and want the interrupt for each.)
const LAN_EMPTY: std::ops::Range<u32> = 0xD0_0020..0xD4_0000;
/// The controller's PORT (two long writes a command) and its channel attention.
pub const LAN_PORT: u32 = 0xD0_0000;
pub const LAN_ATTENTION: u32 = 0xD0_0004;
/// The glue: its status byte, and its two interrupt vector registers.
pub const LAN_STATUS: u32 = 0xD0_000B;
const LAN_NOTHING_THERE: u32 = 1 << 3;
/// Two more reports of the glue, each made on purpose by the card's diagnostics through a
/// bit of system control's top byte: with bit 6 set a byte written into the controller's
/// space (its registers or beyond them) is reported in bit 7, with bit 5 set a word written at `D00002` in bit 6.  (A fit:
/// the test fixes the bits and the interrupt, not what the two checks are on the card.)
const LAN_CHECK_1: u32 = 1 << 7;
const LAN_CHECK_2: u32 = 1 << 6;
const CONTROL_FORCE_CHECK_1: u32 = 1 << 6;
const CONTROL_FORCE_CHECK_2: u32 = 1 << 5;
const LAN_PORT_HIGH: u32 = 0xD0_0002;
/// The glue's control byte (the low half of the word at `D0000E`).
pub const LAN_CONTROL: u32 = 0xD0_000F;
const LAN_DROP_REPORT: u32 = 1 << 5;
/// The glue's word, and the two bits in it that hold its interrupts.
pub const LAN_GLUE_WORD: u32 = 0xD0_000E;
pub const LAN_HOLD: u32 = 0x000C;
pub const LAN_VECTOR_1: u32 = 0xD0_0013;
pub const LAN_VECTOR_2: u32 = 0xD0_0017;

/// System control.  Until its first write (the ROM's third instruction) the ROM answers at the
/// reset vectors.
pub const CONTROL: u32 = 0xDC_2000;
/// Storage parity: bit 12 generates and checks it; bit 13 and the low twelve bits report an
/// error.  Once the register has been written, a write to storage with bit 12 clear leaves its
/// bytes with wrong parity, and reading them with it set is a bus error.  (Before the register
/// is first written the card generates parity: the ROM clears storage then.)
pub const PARITY: u32 = 0xDC_2038;
const PARITY_ON: u32 = 1 << 12;
const PARITY_ERROR: u32 = 1 << 13 | 0xFFF;
/// The requests: its low six bits are raised by the card and dropped by writing them (bit 2
/// the storage parity error's, bit 5 a parity error on an access to the bus adapter).  Bit 6,
/// written as it is, makes that adapter error a bus error as well.
pub const REQUESTS: u32 = 0xDC_2044;
const REQUEST_ADAPTER: u32 = 1 << 5;
const ADAPTER_ERROR_TRAPS: u32 = 1 << 6;
/// The bus adapter's command word.  Bit 10 reports a sent message answered; bit 12 reports a parity error on a write to one of the
/// adapter's registers.  Each is dropped by writing it; dropping bit 12 drops the adapter's request.
pub const ADAPTER_COMMAND: u32 = 0xDC_8C1A;
const ADAPTER_PARITY: u32 = 1 << 12;
const ADAPTER_COMMAND_LONG: u32 = ADAPTER_COMMAND - 2;
/// Bit 10 of the command word: the message in the mailbox has been sent and answered.
const ADAPTER_SENT: u32 = 1 << 10;
/// Bits 14 and 0 of the command word follow bits 15 and 6 of the mover's own word: the mover is
/// done.  They stand until that word is written back without them.
const ADAPTER_MOVER: u32 = 1 << 14 | 1;
/// Bit 11 of the command word: a message has come into the ring.
const ADAPTER_CAME: u32 = 1 << 11;
/// Where the adapter puts the next message that comes: a pointer into the card's storage that
/// the adapter steps by sixteen and wraps within the ring the card's code laid out.
pub const INBOUND_POINTER: u32 = 0xDC_8C00;
pub const RING: std::ops::Range<u32> = 0x40_7C00..0x40_8C00;
/// The data mover.  `MOVER_CHAIN` points at a chain of sixteen-byte blocks in the card's
/// storage: a command word and a length word, the system's address, the card's address, and
/// the next block (`MOVER_END` after the last).  `10` written to `MOVER_START` runs the chain;
/// the command word then reports it done and the adapter interrupts.  `MOVER_STATUS` is the
/// mover's check report, dropped by writing its bits; the board never raises one.
pub const MOVER_CHAIN: u32 = 0xDC_8C0C;
pub const MOVER_START: u32 = 0xDC_8C76;
pub const MOVER_STATUS: u32 = 0xDC_8C14;
pub const MOVER_END: u32 = 0xF000_0000;
const MOVER_START_BYTE: u32 = MOVER_START + 1;
/// Instructions from an adapter access with wrong parity to its bus error.
const LATE_BY: u8 = 2;
/// Instructions from the start to the mover's being done.
const MOVER_TAKES: u8 = 2;
/// The mover's word: bit 15 says the mover is done; bits 2-6 are its errors, bit 6 that the
/// card is off the bus; bits 14 and 3 as well, that a parity error was forced while it ran.  The card's
/// code writes them back clear.
const MOVER_DONE: u32 = 0x8000;
const MOVER_LOCAL: u32 = 0x40;
/// The adapter's mode word; its bit 14 is the system's enable (a direct select), which the
/// card's code can take down and put back.
pub const ADAPTER_MODE: u32 = 0xDC_8C12;
const ADAPTER_ENABLED: u32 = 1 << 14;
const MOVER_PARITY: u32 = 0x4008;
pub const MOVER_WORD: u32 = 0xDC_8C60;
pub const MOVER_BEGAN: u32 = 0xDC_8988;
pub const MOVER_REACHED: u32 = 0xDC_8C08;
pub const MOVER_RESIDUE: u32 = 0xDC_8982;
/// The bit of the command word's high byte that says the bytes go to the card.
const MOVER_TO_CARD: u8 = 0x20;
/// The outbound mailbox: sixteen bytes, the message's four longs.
pub const MAILBOX: u32 = 0xDC_88C0;
pub const MAILBOX_START: u32 = 0xDC_8C23;
pub const MAILBOX_STATUS: u32 = 0xDC_8C24;
/// The adapter's registers.
const ADAPTER: std::ops::Range<u32> = 0xDC_8000..0xDC_9000;
/// System control bits 29 and 30 force wrong parity on a write to the adapter (one byte lane
/// each): the register does not take the value and the adapter reports the error.
const CONTROL_FORCE_PARITY: u32 = 3 << 29;
/// The bus adapter's state bits: a write to `SET` (any of its four bytes) sets the bits written,
/// a write to `CLEAR`, four bytes on, clears them; `SET` reads the state.
pub const ADAPTER_SET: u32 = 0xDC_8C30;
pub const ADAPTER_CLEAR: u32 = 0xDC_8C34;
/// The timer: a counter that runs up and its compare.  Once the compare or the counter has
/// been written, the counter reaching the compare raises the timer's event.  The card's base
/// moves the compare on 10,000 counts at each event: its tick.  The line code of the 2666,
/// which runs on the same base, counts its waits in those ticks, as many as the system
/// configures tenths of a second (an idle timer of 3.0 s is 30 ticks): a tick is 100 ms, a
/// count 10 microseconds, [`INSTRUCTIONS_PER_COUNT`] of the card's instructions.
pub const TIMER_COMPARE: u32 = 0xDC_2060;
/// The card's instructions in one count of the timer: a count is 10 microseconds, and the
/// card runs this many instructions in one (whoever steps the board gives its processor
/// 100,000 times this many instructions a second).
pub const INSTRUCTIONS_PER_COUNT: u8 = 20;
pub const TIMER_COUNTER: u32 = 0xDC_2064;
/// The level-1 interrupt's control, in its top byte.  The low nibble's bits 0 and 1 are events
/// (bit 0 the timer's), read as they stand and dropped by writing them; the high nibble enables
/// them: its bit 0 the timer's event, its other bits the second event.  The card's handlers
/// (the ROM's and the base's are the same code) read the event, write it back to drop it, and
/// write the enables.  Written codes 4 and 8 in the low nibble raise the interrupt at once,
/// under the same enables: read only from the ROM's test, where 8 is a bus error instead when
/// the requests register has just been written `7F`.
pub const LEVEL1: u32 = 0xDC_2068;
const LEVEL1_TIMER: u32 = 1 << 24;
const LEVEL1_SECOND: u32 = 1 << 25;
/// The number of the test running, and the progress byte the code steps through it.
pub const TEST_NUMBER: u32 = 0xDC_89BA;
pub const PROGRESS: u32 = 0xDC_89BB;

/// The far side of the bus adapter: the system.
pub trait System {
    /// A message from the card; the status it is answered with and the eight bytes given back.
    fn message(&mut self, message: [u32; 4]) -> (u8, [u32; 2]);
    /// Bytes of the system's storage for the card, at a real address; `false` if there are none.
    fn fetch(&mut self, addr: u32, into: &mut [u8]) -> bool;
    /// Bytes from the card into the system's storage.
    fn store(&mut self, addr: u32, from: &[u8]) -> bool;
}

/// A system that answers every message with status 0 and has no storage.
pub struct Absent;

impl System for Absent {
    fn message(&mut self, _: [u32; 4]) -> (u8, [u32; 2]) {
        (0, [0, 0])
    }
    fn fetch(&mut self, _: u32, _: &mut [u8]) -> bool {
        false
    }
    fn store(&mut self, _: u32, _: &[u8]) -> bool {
        false
    }
}

/// A ROM image that is not one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RomError(pub String);

impl std::fmt::Display for RomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RomError {}

/// Where the ROM keeps the card's station address.
const ROM_STATION: usize = 0xFFDA;

pub struct Board {
    ram: Vec<u8>,
    rom: Vec<u8>,
    /// The device registers' bytes, from `D00000`.
    latch: Vec<u8>,
    /// Storage bytes written with parity off: wrong parity until written again with it on.
    bad_parity: std::collections::BTreeSet<u32>,
    /// The last long written to the requests register, as written.
    requests_written: u32,
    /// The Ethernet controller.
    pub chip: crate::i82596::I82596,
    /// The LAN controller's glue requests level 6, with this vector.
    pub level6: Option<u8>,
    /// The bus adapter's interrupt, level 3, is requested and not yet acknowledged.
    pub level3: bool,
    /// A level-1 interrupt is requested and not yet acknowledged.
    pub level1: bool,
    /// The timer's compare or counter has been written since its last event.
    timer_armed: bool,
    /// Instructions run since the timer's last count.
    timer_part: u8,
    /// The parity register has been written since reset.
    parity_written: bool,
    /// The ROM still answers at the reset vectors.
    at_reset: bool,
    /// When set, every device access is recorded here: (address, written, value).
    pub trace: Option<Vec<(u32, bool, u32)>>,
    /// The messages the card sent, in order.
    pub sent: Vec<[u32; 4]>,
    /// A bus error the adapter owes for an access already made: instructions left, the address.
    late_error: Option<(u8, u32)>,
    /// The bus error that is now due, for the processor to take: its address.
    pub bus_error_due: Option<u32>,
    /// The mover was started and will be done after this many more instructions.
    mover_due: Option<u8>,
    /// The transfers the mover ran: (command byte, bytes, system address, card address, done).
    pub moved: Vec<(u8, u32, u32, u32, bool)>,
    /// The test numbers written, in order.
    pub tests: Vec<u8>,
    /// The progress bytes written, in order (repeats dropped).
    pub progress: Vec<u8>,
    /// Device addresses read or written that no rule here names yet, with the count.
    pub seen: std::collections::BTreeMap<u32, u64>,
    /// Accesses outside the map: (address, write).
    pub refused: Vec<(u32, bool)>,
}

impl Board {
    /// The board as it stands, for a machine's snapshot: its storage, its registers, the chip
    /// and what its devices owe.  The ROM is not in it: a board is built with its ROM, and
    /// [`Board::load_state`] reads the rest over it.  The lists kept for a bench's report are
    /// not either.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.bytes(&self.ram);
        w.bytes(&self.latch);
        w.put(&self.bad_parity);
        w.u32(self.requests_written);
        w.put(&self.chip);
        w.put(&(self.level6, self.level3, self.level1));
        w.put(&(self.timer_armed, self.timer_part, self.parity_written, self.at_reset));
        w.put(&(self.late_error, self.bus_error_due, self.mover_due));
        w.put(&self.sent);
    }

    /// The state [`Board::save_state`] wrote, over a board built with the same ROM.
    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let (ram, latch) = (r.bytes()?, r.bytes()?);
        if ram.len() != self.ram.len() || latch.len() != self.latch.len() {
            return Err(r.error("the card's storage or its registers are not this board's size"));
        }
        self.ram.copy_from_slice(ram);
        self.latch.copy_from_slice(latch);
        self.bad_parity = r.get()?;
        self.requests_written = r.u32()?;
        self.chip = r.get()?;
        (self.level6, self.level3, self.level1) = r.get()?;
        (self.timer_armed, self.timer_part, self.parity_written, self.at_reset) = r.get()?;
        (self.late_error, self.bus_error_due, self.mover_due) = r.get()?;
        self.sent = r.get()?;
        Ok(())
    }

    /// The card's station address, where its ROM keeps it (the image on the media holds a
    /// placeholder there, the manufacturer's three bytes and zeros).  The checksum is made to
    /// hold again, as on a card whose ROM was written with its own address.
    pub fn set_station(&mut self, station: [u8; 6]) {
        self.rom[ROM_STATION..ROM_STATION + 6].copy_from_slice(&station);
        let last = self.rom.len() - 2;
        let sum = (0..last).step_by(2).fold(0u16, |s, at| s.wrapping_add(u16::from_be_bytes([self.rom[at], self.rom[at + 1]])));
        self.rom[last..].copy_from_slice(&sum.to_be_bytes());
    }

    /// The station address in the ROM.
    pub fn station(&self) -> [u8; 6] {
        let mut a = [0; 6];
        a.copy_from_slice(&self.rom[ROM_STATION..ROM_STATION + 6]);
        a
    }

    /// The card's code holds the chip's interrupt: bits 2 and 3 of the glue's word.  Its line
    /// code sets both on entering its interrupt routine and around each start it gives the
    /// chip, and clears both on the way out; what the chip has to say meanwhile waits.  The
    /// glue's own reports (its second vector) come through all the same: the diagnostics take
    /// one with both bits set.
    pub fn lan_held(&self) -> bool {
        self.latched(LAN_GLUE_WORD, Size::Word) & LAN_HOLD != 0 && self.level6 == Some(self.latched(LAN_VECTOR_1, Size::Byte) as u8)
    }

    /// A frame from the wire, to the controller: whether it was taken (the receive unit ready,
    /// the address the chip's to take).  The chip's interrupt goes out as after an attention.
    pub fn frame_in(&mut self, frame: &[u8]) -> bool {
        let taken = self.chip.receive(frame, &mut self.ram);
        if self.chip.take_event() {
            self.level6 = Some(self.latched(LAN_VECTOR_1, Size::Byte) as u8);
        }
        taken
    }

    /// The card's storage from `addr`, for a trace: up to `len` bytes, none where there is none.
    pub fn storage(&self, addr: u32, len: usize) -> &[u8] {
        let from = (addr as usize).min(self.ram.len());
        &self.ram[from..(from + len).min(self.ram.len())]
    }

    /// A card with this ROM image: 64 KB, alone or behind the 0x40-byte header a load carries
    /// on the media.  Its checksum (the 16-bit sum of every word but the last equals the last)
    /// must hold, as the ROM itself checks.
    pub fn new(image: &[u8]) -> Result<Board, RomError> {
        let rom = match image.len() as u32 {
            ROM_LEN => image.to_vec(),
            n if n == ROM_LEN + 0x40 => image[0x40..].to_vec(),
            n => return Err(RomError(format!("a ROM image is 64 KB; this is {n:#x} bytes"))),
        };
        let word = |at: usize| u16::from_be_bytes([rom[at], rom[at + 1]]);
        let sum = (0..rom.len() - 2).step_by(2).fold(0u16, |s, at| s.wrapping_add(word(at)));
        if sum != word(rom.len() - 2) {
            return Err(RomError(format!("the ROM image's checksum is {:04x}, its words sum to {sum:04x}", word(rom.len() - 2))));
        }
        Ok(Board { ram: vec![0; RAM_LEN as usize], rom, latch: vec![0; (DEVICES.end - DEVICES.start) as usize], bad_parity: Default::default(), requests_written: 0, chip: Default::default(), level6: None, level3: false, level1: false, timer_armed: false, timer_part: 0, parity_written: false, at_reset: true, trace: None, sent: Vec::new(), late_error: None, bus_error_due: None, mover_due: None, moved: Vec::new(),  tests: Vec::new(), progress: Vec::new(), seen: Default::default(), refused: Vec::new() })
    }

    /// The card type in the ROM's vital product data, as its four hex digits (`0x2617`).
    pub fn card_type(&self) -> u16 {
        u16::from_be_bytes([self.rom[0xFFA4], self.rom[0xFFA5]])
    }

    /// An access to the LAN controller's space where nothing is fitted.
    fn nothing_there(&mut self) {
        let forced = self.latched(CONTROL, Size::Byte) & CONTROL_FORCE_CHECK_1 != 0;
        self.glue_reports(if forced { LAN_CHECK_1 } else { LAN_NOTHING_THERE });
    }

    /// The glue reports: a bit of its status byte, and its interrupt.
    fn glue_reports(&mut self, bit: u32) {
        let status = self.latched(LAN_STATUS, Size::Byte) | bit;
        self.latch_in(LAN_STATUS, Size::Byte, status);
        self.level6 = Some(self.latched(LAN_VECTOR_2, Size::Byte) as u8);
    }

    /// The system enables the card on the bus (its direct select to the card's position).
    pub fn enable(&mut self) {
        let mode = self.latched(ADAPTER_MODE, Size::Word) | ADAPTER_ENABLED;
        self.latch_in(ADAPTER_MODE, Size::Word, mode);
    }

    /// A message from the system: the adapter stores its sixteen bytes where its pointer says,
    /// steps the pointer, reports it and interrupts.  `false` when the card's code has not set
    /// the pointer into the ring yet.
    pub fn deliver(&mut self, message: [u32; 4]) -> bool {
        let at = self.latched(INBOUND_POINTER, Size::Long);
        if !RING.contains(&at) || at % 16 != 0 {
            return false;
        }
        for (k, long) in message.iter().enumerate() {
            let a = at as usize + 4 * k;
            self.ram[a..a + 4].copy_from_slice(&long.to_be_bytes());
        }
        let next = if at + 16 == RING.end { RING.start } else { at + 16 };
        self.latch_in(INBOUND_POINTER, Size::Long, next);
        let c = self.latched(ADAPTER_COMMAND, Size::Word) | ADAPTER_CAME;
        self.latch_in(ADAPTER_COMMAND, Size::Word, c);
        self.level3 = true;
        true
    }

    /// An instruction of the card's processor has run: what the card's devices do in that time.
    /// The timer's event when the counter has reached an armed compare.
    fn timer(&mut self) {
        if self.timer_armed && self.latched(TIMER_COUNTER, Size::Long) >= self.latched(TIMER_COMPARE, Size::Long) {
            self.timer_armed = false;
            let c = self.latched(LEVEL1, Size::Long) | LEVEL1_TIMER;
            self.latch_in(LEVEL1, Size::Long, c);
            self.level1_events();
        }
    }

    /// The level-1 interrupt for an event that stands and is enabled.
    fn level1_events(&mut self) {
        let c = self.latched(LEVEL1, Size::Long);
        if (c & LEVEL1_TIMER != 0 && c >> 28 & 1 != 0) || (c & LEVEL1_SECOND != 0 && c >> 28 & 0xE != 0) {
            self.level1 = true;
        }
    }

    pub fn tick(&mut self, system: &mut dyn System) {
        self.timer_part += 1;
        if self.timer_part >= INSTRUCTIONS_PER_COUNT {
            self.timer_part = 0;
            let count = self.latched(TIMER_COUNTER, Size::Long).wrapping_add(1);
            self.latch_in(TIMER_COUNTER, Size::Long, count);
            if self.timer_armed {
                self.timer();
            }
        }
        if let Some((left, addr)) = self.late_error {
            self.late_error = left.checked_sub(1).map(|l| (l, addr));
            if left == 0 {
                self.bus_error_due = Some(addr);
            }
        }
        if let Some(left) = self.mover_due {
            self.mover_due = left.checked_sub(1);
            if left == 0 {
                self.run_mover(system);
            }
        }
    }

    /// The command word's two mover bits, from the mover's own word.
    fn mover_reports(&mut self) {
        let word = self.latched(MOVER_WORD, Size::Word);
        let follow = (if word & 0x8000 != 0 { 1 << 14 } else { 0 }) | (if word & 0x40 != 0 { 1 } else { 0 });
        let c = (self.latched(ADAPTER_COMMAND, Size::Word) & !ADAPTER_MOVER) | follow;
        self.latch_in(ADAPTER_COMMAND, Size::Word, c);
    }

    /// Run the mover's chain: each block's bytes between the system's storage and the card's.
    /// A block is a command word and a length word, the system's address, the card's address
    /// and the next block.
    fn run_mover(&mut self, system: &mut dyn System) {
        let forced = self.latched(CONTROL, Size::Long) & CONTROL_FORCE_PARITY != 0;
        // A card the system has not enabled is off the bus: nothing moves, and the mover says
        // so in its error bits (the card's diagnostics take it off the bus for their test).
        let local = self.latched(ADAPTER_MODE, Size::Word) & ADAPTER_ENABLED == 0;
        let mut block = self.latched(MOVER_CHAIN, Size::Long);
        let mut blocks = 0;
        while !forced && !local && block != MOVER_END && u64::from(block) + 16 <= u64::from(RAM_LEN) && blocks < 64 {
            let word = |b: &Board, at: u32| bytes(&b.ram, at, Size::Long);
            let (head, at_system, card, next) = (word(self, block), word(self, block + 4), word(self, block + 8), word(self, block + 12));
            let (command, len) = ((head >> 24) as u8, head & 0xFFFF);
            // (the card's code writes these: a block that does not lie in the card's storage is not done)
            let mut done = u64::from(card) + u64::from(len) <= u64::from(RAM_LEN);
            if done && len > 0 {
                let range = card as usize..(card + len) as usize;
                if command & MOVER_TO_CARD != 0 {
                    let mut buf = vec![0; len as usize];
                    done = system.fetch(at_system, &mut buf);
                    if done {
                        self.ram[range].copy_from_slice(&buf);
                    }
                } else {
                    let buf = self.ram[range].to_vec();
                    done = system.store(at_system, &buf);
                }
            }
            self.moved.push((command, len, at_system, card, done));
            if !done {
                break;
            }
            // What the card's code works the residue out from: where the block began in the
            // card's storage and where the mover stopped.
            self.latch_in(MOVER_BEGAN, Size::Long, card);
            self.latch_in(MOVER_REACHED, Size::Long, card + len);
            self.latch_in(MOVER_RESIDUE, Size::Word, 0);
            block = next;
            blocks += 1;
        }
        // The chain pointer is left at the block not done: the end mark when all were.
        self.latch_in(MOVER_CHAIN, Size::Long, block);
        let word = self.latched(MOVER_WORD, Size::Word) | MOVER_DONE | if local || forced { MOVER_LOCAL } else { 0 } | if forced { MOVER_PARITY } else { 0 };
        self.latch_in(MOVER_WORD, Size::Word, word);
        self.mover_reports();
        self.level3 = true;
    }

    fn latched(&self, addr: u32, size: Size) -> u32 {
        let at = (addr - DEVICES.start) as usize;
        self.latch[at..at + size.bytes() as usize].iter().fold(0, |v, &b| v << 8 | u32::from(b))
    }

    fn latch_in(&mut self, addr: u32, size: Size, value: u32) {
        let at = (addr - DEVICES.start) as usize;
        let n = size.bytes() as usize;
        self.latch[at..at + n].copy_from_slice(&value.to_be_bytes()[4 - n..]);
    }

    fn parity_on(&self) -> bool {
        self.latched(PARITY, Size::Long) & PARITY_ON != 0
    }
}

fn bytes(m: &[u8], at: u32, size: Size) -> u32 {
    m[at as usize..(at + size.bytes()) as usize].iter().fold(0, |v, &b| v << 8 | u32::from(b))
}

/// The card with the system at the far side of its bus adapter: what the processor runs on.
pub struct Attached<'a> {
    pub board: &'a mut Board,
    pub system: &'a mut dyn System,
}

impl Bus for Attached<'_> {
    fn read(&mut self, addr: u32, size: Size) -> Result<u32, BusError> {
        self.board.bus_read(addr, size)
    }
    fn write(&mut self, addr: u32, size: Size, value: u32) -> Result<(), BusError> {
        self.board.bus_write(self.system, addr, size, value)
    }
    fn acknowledge(&mut self, level: u8) -> Vector {
        self.board.bus_acknowledge(level)
    }
}

impl Attached<'_> {
    /// An instruction of the card's processor has run.
    pub fn tick(&mut self) {
        self.board.tick(self.system);
    }
}

impl Board {
    /// The card with `system` behind its adapter.
    pub fn attach<'a>(&'a mut self, system: &'a mut dyn System) -> Attached<'a> {
        Attached { board: self, system }
    }

    pub fn bus_read(&mut self, addr: u32, size: Size) -> Result<u32, BusError> {
        let n = size.bytes();
        if addr + n <= RAM_LEN {
            if self.at_reset && addr < 8 {
                return Ok(bytes(&self.rom, addr, size));
            }
            if !self.bad_parity.is_empty() && self.parity_on() && (addr..addr + n).any(|a| self.bad_parity.contains(&a)) {
                let status = self.latched(PARITY, Size::Long) | PARITY_ERROR;
                self.latch_in(PARITY, Size::Long, status);
                let requests = self.latched(REQUESTS, Size::Long) | 1 << 2;
                self.latch_in(REQUESTS, Size::Long, requests);
                return Err(BusError);
            }
            Ok(bytes(&self.ram, addr, size))
        } else if (ROM_BASE..ROM_BASE + ROM_LEN).contains(&addr) && addr + n <= ROM_BASE + ROM_LEN {
            Ok(bytes(&self.rom, addr - ROM_BASE, size))
        } else if LAN_EMPTY.contains(&addr) {
            self.nothing_there();
            if let Some(t) = self.trace.as_mut() {
                t.push((addr, false, 0));
            }
            Ok(0)
        } else if DEVICES.contains(&addr) && addr + n <= DEVICES.end {
            *self.seen.entry(addr).or_default() += 1;
            if ADAPTER.contains(&addr) && self.latched(CONTROL, Size::Long) & CONTROL_FORCE_PARITY != 0 {
                // Wrong parity forced on a read of the adapter: the request, and the bus error
                // when that is asked for.
                let r = self.latched(REQUESTS, Size::Long) | REQUEST_ADAPTER;
                self.latch_in(REQUESTS, Size::Long, r);
                // The adapter checks late: the access is made, the bus error comes after it.
                if r & ADAPTER_ERROR_TRAPS != 0 {
                    self.late_error = Some((LATE_BY, addr));
                }
            }
            let v = self.latched(addr, size);
            if let Some(t) = self.trace.as_mut() {
                t.push((addr, false, v));
            }
            Ok(v)
        } else {
            self.refused.push((addr, false));
            Err(BusError)
        }
    }

    pub fn bus_acknowledge(&mut self, level: u8) -> Vector {
        match level {
            1 => self.level1 = false,
            3 => self.level3 = false,
            6 => return self.level6.take().map_or(Vector::Spurious, Vector::Number),
            _ => {}
        }
        Vector::Auto
    }

    pub fn bus_write(&mut self, system: &mut dyn System, addr: u32, size: Size, value: u32) -> Result<(), BusError> {
        let n = size.bytes();
        if addr + n <= RAM_LEN {
            self.ram[addr as usize..(addr + n) as usize].copy_from_slice(&value.to_be_bytes()[(4 - n) as usize..]);
            if self.parity_written && !self.parity_on() {
                self.bad_parity.extend(addr..addr + n);
            } else if !self.bad_parity.is_empty() {
                for a in addr..addr + n {
                    self.bad_parity.remove(&a);
                }
            }
            Ok(())
        } else if LAN_EMPTY.contains(&addr) {
            self.nothing_there();
            if let Some(t) = self.trace.as_mut() {
                t.push((addr, true, value));
            }
            Ok(())
        } else if DEVICES.contains(&addr) && addr + n <= DEVICES.end {
            *self.seen.entry(addr).or_default() += 1;
            if let Some(t) = self.trace.as_mut() {
                t.push((addr, true, value));
            }
            if (ADAPTER_SET..ADAPTER_SET + 8).contains(&addr) {
                let clear = addr >= ADAPTER_CLEAR;
                let state = if clear { addr - 4 } else { addr };
                let old = self.latched(state, size);
                self.latch_in(state, size, if clear { old & !value } else { old | value });
                return Ok(());
            }
            if (REQUESTS..REQUESTS + 4).contains(&addr) {
                // Written bits among the low six drop those requests; the rest is a latch.
                if addr == REQUESTS && size == Size::Long {
                    self.requests_written = value;
                }
                let shift = 8 * (REQUESTS + 4 - addr - size.bytes());
                let dropped = (value << shift) & 0x3F;
                let old = self.latched(REQUESTS, Size::Long);
                let written = (old & !(size.mask() << shift)) | (value << shift);
                self.latch_in(REQUESTS, Size::Long, (written & !0x3F) | (old & 0x3F & !dropped));
                return Ok(());
            }
            if ADAPTER.contains(&addr) && addr != ADAPTER_COMMAND && addr != ADAPTER_COMMAND_LONG && self.latched(CONTROL, Size::Long) & CONTROL_FORCE_PARITY != 0 {
                let status = self.latched(ADAPTER_COMMAND, Size::Word) | ADAPTER_PARITY;
                self.latch_in(ADAPTER_COMMAND, Size::Word, status);
                return Ok(());
            }
            let old = self.latched(addr, size);
            self.latch_in(addr, size, value);
            match addr {
                LEVEL1 if size == Size::Long => {
                    // The events stand unless written; the rest is as written.
                    let events = old & (LEVEL1_TIMER | LEVEL1_SECOND) & !value;
                    self.latch_in(addr, size, (value & !(LEVEL1_TIMER | LEVEL1_SECOND)) | events);
                    let (select, code) = (value >> 28, value >> 24 & 15);
                    if code == 4 && select & 1 != 0 {
                        self.level1 = true;
                    } else if code == 8 && select & 6 != 0 {
                        if select & 1 != 0 && self.requests_written & 0x7F == 0x7F {
                            return Err(BusError);
                        }
                        self.level1 = true;
                    }
                    self.level1_events();
                }
                TIMER_COUNTER | TIMER_COMPARE if size == Size::Long => {
                    self.timer_armed = true;
                    self.timer();
                }
                // The controller's PORT.
                LAN_PORT if size == Size::Long => self.chip.port(value, &mut self.ram),
                // Channel attention, whatever is written; the chip's interrupt goes out on the
                // glue's first vector.
                LAN_ATTENTION => {
                    self.chip.attention(&mut self.ram);
                    if self.chip.take_event() {
                        self.level6 = Some(self.latched(LAN_VECTOR_1, Size::Byte) as u8);
                    }
                }
                // The glue's control byte: bit 5 written drops its reports.
                LAN_CONTROL if size == Size::Byte && value & LAN_DROP_REPORT != 0 => {
                    let status = self.latched(LAN_STATUS, Size::Byte) & !(LAN_NOTHING_THERE | LAN_CHECK_1 | LAN_CHECK_2);
                    self.latch_in(LAN_STATUS, Size::Byte, status);
                }
                LAN_PORT_HIGH if size == Size::Word && self.latched(CONTROL, Size::Byte) & CONTROL_FORCE_CHECK_2 != 0 => self.glue_reports(LAN_CHECK_2),
                a if a < LAN_EMPTY.start && size == Size::Byte && a != LAN_CONTROL && self.latched(CONTROL, Size::Byte) & CONTROL_FORCE_CHECK_1 != 0 => self.glue_reports(LAN_CHECK_1),
                CONTROL => self.at_reset = false,
                PARITY => self.parity_written = true,
                // The command word, written alone or as the low half of the long it is in: its
                // two report bits are dropped by writing them.
                ADAPTER_COMMAND | ADAPTER_COMMAND_LONG if addr + size.bytes() == ADAPTER_COMMAND + 2 => {
                    let (old, value) = (old & 0xFFFF, value & 0xFFFF);
                    let reports = ADAPTER_PARITY | ADAPTER_SENT | ADAPTER_CAME;
                    let value = (value & !ADAPTER_MOVER) | (old & ADAPTER_MOVER);
                    self.latch_in(ADAPTER_COMMAND, Size::Word, (value & !reports) | (old & reports & !value));
                    if value & ADAPTER_PARITY != 0 {
                        let r = self.latched(REQUESTS, Size::Long) & !(1 << 5);
                        self.latch_in(REQUESTS, Size::Long, r);
                    }
                }
                // The start byte: the mailbox goes to the system.  The system's answer is its
                // status byte and, for a message that asks one, eight bytes back in the mailbox.
                MAILBOX_START if size == Size::Byte && value & 1 != 0 => {
                    let m = [0, 4, 8, 12].map(|k| self.latched(MAILBOX + k, Size::Long));
                    self.sent.push(m);
                    let (status, data) = system.message(m);
                    self.latch_in(MAILBOX_STATUS, Size::Byte, u32::from(status));
                    self.latch_in(MAILBOX + 8, Size::Long, data[0]);
                    self.latch_in(MAILBOX + 12, Size::Long, data[1]);
                    let c = self.latched(ADAPTER_COMMAND, Size::Word) | ADAPTER_SENT;
                    self.latch_in(ADAPTER_COMMAND, Size::Word, c);
                }
                // The start, as a word or as its low byte: the chain runs a moment later.
                MOVER_START | MOVER_START_BYTE if addr + size.bytes() == MOVER_START + 2 && value & 0xFF == 0x10 => self.mover_due = Some(MOVER_TAKES),
                // The mover's own word is written as it is; the command word's two mover bits
                // follow it.
                MOVER_WORD if size == Size::Word => self.mover_reports(),
                // The mover's report is dropped by writing its bits.
                MOVER_STATUS if size == Size::Long => self.latch_in(addr, size, old & !value),
                PROGRESS if self.progress.last() != Some(&(value as u8)) => self.progress.push(value as u8),
                // The test's number, beside the progress byte: recorded with its top bit set apart.
                TEST_NUMBER if size == Size::Byte => self.tests.push(value as u8),
                _ => {}
            }
            Ok(())
        } else {
            self.refused.push((addr, true));
            Err(BusError)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A board and its system, with the processor's accesses as methods.
    struct Rig {
        board: Board,
        system: Box<dyn System>,
    }

    impl std::ops::Deref for Rig {
        type Target = Board;
        fn deref(&self) -> &Board {
            &self.board
        }
    }

    impl std::ops::DerefMut for Rig {
        fn deref_mut(&mut self) -> &mut Board {
            &mut self.board
        }
    }

    impl Rig {
        fn new() -> Rig {
            Rig { board: Board::new(&image()).unwrap(), system: Box::new(Absent) }
        }
        fn read(&mut self, addr: u32, size: Size) -> Result<u32, BusError> {
            self.board.bus_read(addr, size)
        }
        fn write(&mut self, addr: u32, size: Size, value: u32) -> Result<(), BusError> {
            self.board.bus_write(self.system.as_mut(), addr, size, value)
        }
        fn tick(&mut self) {
            self.board.tick(self.system.as_mut());
        }
        fn acknowledge(&mut self, level: u8) -> Vector {
            self.board.bus_acknowledge(level)
        }
    }

    /// A ROM image of zeros with a stack pointer, an entry and a true checksum.
    fn image() -> Vec<u8> {
        let mut rom = vec![0u8; ROM_LEN as usize];
        rom[..8].copy_from_slice(&[0x00, 0x40, 0x28, 0x80, 0x00, 0xC0, 0x01, 0xCC]);
        let sum = (0..rom.len() - 2).step_by(2).fold(0u16, |s, at| s.wrapping_add(u16::from_be_bytes([rom[at], rom[at + 1]])));
        let end = rom.len() - 2;
        rom[end..].copy_from_slice(&sum.to_be_bytes());
        rom
    }

    #[test]
    fn a_rom_image_is_64_kb_with_a_true_checksum() {
        assert!(Board::new(&image()).is_ok());
        let mut behind_a_header = vec![0u8; 0x40];
        behind_a_header.extend(image());
        assert!(Board::new(&behind_a_header).is_ok());
        assert!(Board::new(&image()[1..]).is_err());
        let mut wrong = image();
        wrong[0x100] ^= 1;
        assert!(Board::new(&wrong).err().is_some_and(|e| e.0.contains("checksum")));
    }

    #[test]
    fn a_station_address_set_in_the_rom_leaves_its_checksum_true() {
        let mut b = Board::new(&image()).unwrap();
        b.set_station([2, 0, 0x5E, 1, 2, 3]);
        assert_eq!(b.station(), [2, 0, 0x5E, 1, 2, 3]);
        assert!(Board::new(&b.rom).is_ok(), "the patched image still sums to its last word");
    }

    #[test]
    fn the_rom_answers_at_the_reset_vectors_until_system_control_is_written() {
        let mut b = Rig::new();
        assert_eq!(b.read(0, Size::Long), Ok(0x0040_2880));
        assert_eq!(b.read(4, Size::Long), Ok(0x00C0_01CC));
        b.write(CONTROL, Size::Long, 0x8C38_0000).unwrap();
        assert_eq!(b.read(0, Size::Long), Ok(0));
    }

    #[test]
    fn the_adapters_state_is_set_and_cleared_through_two_registers() {
        let mut b = Rig::new();
        b.write(ADAPTER_SET + 1, Size::Byte, 0x55).unwrap();
        b.write(ADAPTER_SET + 1, Size::Byte, 0x0A).unwrap();
        assert_eq!(b.read(ADAPTER_SET + 1, Size::Byte), Ok(0x5F));
        b.write(ADAPTER_CLEAR + 1, Size::Byte, 0x0F).unwrap();
        assert_eq!(b.read(ADAPTER_SET, Size::Long), Ok(0x0050_0000));
    }

    #[test]
    fn a_forced_parity_error_on_an_adapter_write_is_reported_and_dropped_by_writing_it() {
        let mut b = Rig::new();
        b.write(0xDC_8000, Size::Word, 0x07FF).unwrap();
        assert_eq!(b.read(0xDC_8000, Size::Word), Ok(0x07FF));
        assert_eq!(b.read(ADAPTER_COMMAND, Size::Word), Ok(0));
        b.write(CONTROL, Size::Long, 1 << 29).unwrap();
        b.write(0xDC_8000, Size::Word, 0xFF07).unwrap();
        b.write(CONTROL, Size::Long, 0).unwrap();
        assert_eq!(b.read(0xDC_8000, Size::Word), Ok(0x07FF), "the register did not take the value");
        assert_eq!(b.read(ADAPTER_COMMAND, Size::Word), Ok(0x1000));
        b.write(ADAPTER_COMMAND, Size::Word, 0x1CF4).unwrap();
        assert_eq!(b.read(ADAPTER_COMMAND, Size::Word), Ok(0x00F4), "the report bits are not kept as written");
        assert_eq!(b.read(REQUESTS, Size::Long), Ok(0));
    }

    #[test]
    fn a_byte_written_with_parity_off_faults_when_read_with_it_on() {
        let mut b = Rig::new();
        b.write(0x1000, Size::Long, 0).unwrap(); // before the register is written: good parity
        b.write(PARITY, Size::Long, 1 << 12).unwrap();
        assert_eq!(b.read(0x1000, Size::Long), Ok(0));
        b.write(PARITY, Size::Long, 0).unwrap();
        b.write(0x1_000C, Size::Long, 0x5555_5555).unwrap(); // wrong parity
        assert_eq!(b.read(0x1_000C, Size::Long), Ok(0x5555_5555), "parity is off");
        b.write(PARITY, Size::Long, 1 << 12).unwrap();
        assert_eq!(b.read(0x1_000E, Size::Byte), Err(BusError));
        assert_eq!(b.read(PARITY, Size::Long), Ok(1 << 12 | 1 << 13 | 0xFFF));
        assert_eq!(b.read(REQUESTS, Size::Long), Ok(1 << 2));
        b.write(REQUESTS + 2, Size::Word, 1 << 2).unwrap();
        assert_eq!(b.read(REQUESTS, Size::Long), Ok(0), "the request is dropped by writing it");
        b.write(0x1_000C, Size::Long, 0).unwrap(); // written again with parity on
        assert_eq!(b.read(0x1_000C, Size::Long), Ok(0));
    }

    #[test]
    fn a_message_sent_is_answered_and_reported() {
        let mut b = Rig::new();
        struct Busy;
        impl System for Busy {
            fn message(&mut self, m: [u32; 4]) -> (u8, [u32; 2]) {
                (0x24, [m[2] + 1, 7])
            }
            fn fetch(&mut self, _: u32, _: &mut [u8]) -> bool {
                false
            }
            fn store(&mut self, _: u32, _: &[u8]) -> bool {
                false
            }
        }
        b.system = Box::new(Busy);
        for (k, long) in [0x0000_00CF, 0x0000_0002, 0x10, 0x20].into_iter().enumerate() {
            b.write(MAILBOX + 4 * k as u32, Size::Long, long).unwrap();
        }
        b.write(MAILBOX_START, Size::Byte, 1).unwrap();
        assert_eq!(b.sent, vec![[0x0000_00CF, 0x0000_0002, 0x10, 0x20]]);
        assert_eq!(b.read(ADAPTER_COMMAND, Size::Word), Ok(0x0400));
        assert_eq!(b.read(MAILBOX_STATUS, Size::Byte), Ok(0x24));
        assert_eq!((b.read(MAILBOX + 8, Size::Long), b.read(MAILBOX + 12, Size::Long)), (Ok(0x11), Ok(7)));
        b.write(ADAPTER_COMMAND - 2, Size::Long, 0x400).unwrap();
        assert_eq!(b.read(ADAPTER_COMMAND, Size::Word), Ok(0));
    }

    #[test]
    fn a_message_that_comes_lands_in_the_ring_and_interrupts() {
        let mut b = Rig::new();
        assert!(!b.deliver([1, 2, 3, 4]), "the card has not laid out its ring");
        b.write(INBOUND_POINTER, Size::Long, RING.end - 16).unwrap();
        assert!(b.deliver([0x0000_00CF, 0x0000_0002, 3, 4]));
        assert_eq!(b.read(RING.end - 12, Size::Long), Ok(2));
        assert_eq!(b.read(INBOUND_POINTER, Size::Long), Ok(RING.start), "the pointer wraps");
        assert_eq!(b.read(ADAPTER_COMMAND, Size::Word), Ok(0x0800));
        assert!(b.level3);
        assert_eq!(b.acknowledge(3), Vector::Auto);
        assert!(!b.level3);
    }

    /// A system with sixteen bytes of storage at 0x1000.
    struct Small(Vec<u8>);

    impl System for Small {
        fn message(&mut self, _: [u32; 4]) -> (u8, [u32; 2]) {
            (0, [0, 0])
        }
        fn fetch(&mut self, addr: u32, into: &mut [u8]) -> bool {
            let at = (addr - 0x1000) as usize;
            self.0.get(at..at + into.len()).map(|b| into.copy_from_slice(b)).is_some()
        }
        fn store(&mut self, addr: u32, from: &[u8]) -> bool {
            let at = (addr - 0x1000) as usize;
            self.0.get_mut(at..at + from.len()).map(|b| b.copy_from_slice(from)).is_some()
        }
    }

    #[test]
    fn the_mover_runs_its_chain_a_moment_later_and_reports_in_its_word() {
        let mut b = Rig::new();
        b.system = Box::new(Small((0..16).collect()));
        // Two blocks: eight bytes to the card at 0x2_0000, then four more at 0x2_0100.
        for (at, long) in [(0x3000, 0x6900_0008), (0x3004, 0x1000), (0x3008, 0x2_0000), (0x300C, 0x3010), (0x3010, 0x6900_0004), (0x3014, 0x1008), (0x3018, 0x2_0100), (0x301C, MOVER_END)] {
            b.write(at, Size::Long, long).unwrap();
        }
        // Off the bus nothing moves, and the mover reports the error.
        b.write(MOVER_CHAIN, Size::Long, 0x3000).unwrap();
        b.write(MOVER_WORD, Size::Word, 0x2000).unwrap();
        b.write(MOVER_START, Size::Word, 0x10).unwrap();
        for _ in 0..3 {
            b.tick();
        }
        assert_eq!((b.read(MOVER_WORD, Size::Word), b.read(0x2_0000, Size::Long)), (Ok(0xA040), Ok(0)));
        assert_eq!(b.read(ADAPTER_COMMAND, Size::Word), Ok(0x4001));
        b.write(MOVER_WORD, Size::Word, 0).unwrap();
        b.acknowledge(3);
        b.enable();
        b.write(MOVER_CHAIN, Size::Long, 0x3000).unwrap();
        b.write(MOVER_WORD, Size::Word, 0x3000).unwrap();
        b.write(MOVER_START, Size::Word, 0x10).unwrap();
        assert_eq!(b.read(0x2_0000, Size::Long), Ok(0), "not at once");
        for _ in 0..3 {
            b.tick();
        }
        assert_eq!(b.read(0x2_0000, Size::Long), Ok(0x0001_0203));
        assert_eq!(b.read(0x2_0100, Size::Long), Ok(0x0809_0A0B));
        assert_eq!(b.read(MOVER_CHAIN, Size::Long), Ok(MOVER_END));
        assert_eq!((b.read(MOVER_BEGAN, Size::Long), b.read(MOVER_REACHED, Size::Long)), (Ok(0x2_0100), Ok(0x2_0104)));
        assert!(b.level3);
        assert_eq!(b.read(MOVER_WORD, Size::Word), Ok(0xB000));
        assert_eq!(b.read(ADAPTER_COMMAND, Size::Word), Ok(0x4000));
        b.write(ADAPTER_COMMAND, Size::Word, 0x5CF5).unwrap();
        assert_eq!(b.read(ADAPTER_COMMAND, Size::Word).map(|c| c & 0x4001), Ok(0x4000), "not dropped by writing it");
        b.write(MOVER_WORD, Size::Word, 0x3000).unwrap();
        assert_eq!(b.read(ADAPTER_COMMAND, Size::Word).map(|c| c & 0x4001), Ok(0));
        // A parity error forced while the chain runs: reported in the mover's word, nothing moved.
        b.write(MOVER_CHAIN, Size::Long, 0x3000).unwrap();
        b.write(MOVER_START + 1, Size::Byte, 0x10).unwrap();
        b.write(CONTROL, Size::Long, 1 << 29).unwrap();
        for _ in 0..3 {
            b.tick();
        }
        b.write(CONTROL, Size::Long, 0).unwrap();
        assert_eq!(b.read(MOVER_WORD, Size::Word), Ok(0xF048));
        assert_eq!(b.read(MOVER_CHAIN, Size::Long), Ok(0x3000));
        b.write(MOVER_WORD, Size::Word, 0x3000).unwrap();
        // A block the system has no storage for stops the chain there.
        b.write(0x3004, Size::Long, 0x9000).unwrap();
        b.write(MOVER_CHAIN, Size::Long, 0x3000).unwrap();
        b.write(MOVER_START, Size::Word, 0x10).unwrap();
        for _ in 0..3 {
            b.tick();
        }
        assert_eq!(b.read(MOVER_CHAIN, Size::Long), Ok(0x3000));
        assert_eq!(b.moved.last(), Some(&(0x69, 8, 0x9000, 0x2_0000, false)));
    }

    #[test]
    fn the_glue_reports_the_two_checks_system_control_forces() {
        let mut b = Rig::new();
        b.write(LAN_VECTOR_2, Size::Byte, 0x41).unwrap();
        b.write(CONTROL, Size::Byte, 0x40).unwrap();
        b.write(0xD0_0006, Size::Byte, 1).unwrap();
        assert_eq!((b.level6, b.read(LAN_STATUS, Size::Byte)), (Some(0x41), Ok(0x80)));
        b.write(LAN_CONTROL, Size::Byte, 0x20).unwrap();
        assert_eq!(b.read(LAN_STATUS, Size::Byte), Ok(0));
        b.write(CONTROL, Size::Byte, 0x20).unwrap();
        b.write(0xD0_0002, Size::Word, 0x0200).unwrap();
        assert_eq!(b.read(LAN_STATUS, Size::Byte), Ok(0x40));
    }

    /// A mover block that lies outside the card's storage, or wraps past the top of its
    /// addresses, is not done; it does not carry the board off.
    #[test]
    fn a_mover_block_outside_the_cards_storage_is_not_done() {
        for (card, len) in [(0xFFFF_FFF0u32, 0x20u32), (RAM_LEN - 8, 0x10)] {
            let mut b = Rig::new();
            b.enable();
            b.write(0x2000, Size::Long, 0x6900_0000 | len).unwrap();
            b.write(0x2004, Size::Long, 0x1000).unwrap();
            b.write(0x2008, Size::Long, card).unwrap();
            b.write(0x200C, Size::Long, MOVER_END).unwrap();
            b.write(MOVER_CHAIN, Size::Long, 0x2000).unwrap();
            let mut absent = Absent;
            b.board.run_mover(&mut absent);
            assert_eq!(b.moved.last().map(|m| m.4), Some(false), "card {card:#x}, {len:#x} bytes");
        }
    }

    #[test]
    fn a_boards_state_is_read_back_over_a_board_with_the_same_rom() {
        let mut b = Rig::new();
        b.write(0x1000, Size::Long, 0x1234_5678).unwrap();
        b.write(LAN_VECTOR_1, Size::Byte, 0x40).unwrap();
        b.write(CONTROL, Size::Long, 0x8C38_0000).unwrap();
        b.level6 = Some(0x40);
        b.chip.station = Some([2, 0, 0x5E, 1, 2, 3]);
        let mut w = solstice_formats::state::Writer::new();
        b.save_state(&mut w);
        let bytes = w.into_bytes();
        let mut c = Rig::new();
        let mut r = solstice_formats::state::Reader::new(&bytes, "the board");
        c.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!((c.read(0x1000, Size::Long), c.read(0, Size::Long), c.level6, c.chip.station), (Ok(0x1234_5678), Ok(0), Some(0x40), Some([2, 0, 0x5E, 1, 2, 3])));
        assert_eq!(c.read(LAN_VECTOR_1, Size::Byte), Ok(0x40));
    }

    #[test]
    fn the_codes_two_hold_bits_hold_the_chips_interrupt_and_not_the_glues_reports() {
        let mut b = Rig::new();
        b.write(LAN_VECTOR_1, Size::Byte, 0x40).unwrap();
        b.write(LAN_VECTOR_2, Size::Byte, 0x41).unwrap();
        b.write(LAN_GLUE_WORD, Size::Word, 0x000C).unwrap();
        b.level6 = Some(0x40);
        assert!(b.lan_held(), "the chip's, held");
        b.level6 = Some(0x41);
        assert!(!b.lan_held(), "a report of the glue's own");
        b.level6 = Some(0x40);
        b.write(LAN_GLUE_WORD, Size::Word, 0).unwrap();
        assert!(!b.lan_held(), "let go");
    }

    #[test]
    fn outside_the_map_is_a_bus_error() {
        let mut b = Rig::new();
        assert_eq!(b.read(0x80_0000, Size::Word), Err(BusError));
        b.write(LAN_VECTOR_2, Size::Byte, 0x41).unwrap();
        assert_eq!(b.write(0xD0_0020, Size::Byte, 0), Ok(()));
        assert_eq!((b.level6, b.read(LAN_STATUS, Size::Byte)), (Some(0x41), Ok(0x08)));
        assert_eq!(b.acknowledge(6), Vector::Number(0x41));
        assert_eq!(b.write(ROM_BASE, Size::Word, 0), Err(BusError));
        assert_eq!(b.refused, vec![(0x80_0000, false), (ROM_BASE, true)]);
    }
}
