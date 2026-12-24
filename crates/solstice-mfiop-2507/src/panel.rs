//! The control panel: an 8031 running the panel's own firmware (an 8 KB image the caller
//! supplies), its board, and the link to the 2507.
//!
//! The panel's board, as its firmware drives it:
//! - an 8255 at external data `2000-2003`: ports A, B and the upper half of C are inputs, the
//!   lower half of C outputs; its control word reads back.  Port A bits 0-3 are the keylock
//!   (one of them low: Secure, Manual, Normal, Auto); port B bit 0 high is a timed power-on
//!   request (low here: none), bit 5 the system's power good.
//! - the keys, a multiplexer read on P1.3 at the address in P1 bits 0-2 (low = closed):
//!   0 Select down, 1 Select up, 2 Enter, 3 the power switch down (Delayed Off), 4 the power
//!   switch up (Power On).  The firmware scans one address a timer tick and takes a key closed
//!   on two ticks in a row: a press of about 100 ms is one key event.
//! - a one-line, 16-character LCD (HD44780 type) at `4000-4003` (address bit 0 = data, bit 1 =
//!   read).
//! - an addressable latch on P1: bits 0-2 pick an output, bit 4 is its value, bit 6 low strobes
//!   it.  Output 6 turns the system's power on; outputs 1 and 3 acknowledge the link's frames.
//! - the serial port in mode 3 (eight bits and even parity) to the 2507, with the handshake
//!   lines P1.7 and P3.4 (inputs) and P3.5 (output).  The 2507 drives P1.7 push-pull: the pin
//!   reads the 2507's level whatever the panel's own latch holds.
//!
//! The 2507's side of the link, `404001-404005`:
//!
//! | register | what |
//! |---|---|
//! | `404001` | four byte writes send a frame; four reads take the frame received (an empty read sets status bit 4) |
//! | `404003` | status: bit 7 a frame waits, bit 0 a frame is outstanding, bits 3-6 errors (3 parity, 4 an empty read, 5 overrun), bits 1-2 hold what is written; a read or a write drops the errors |
//! | `404005` | holds what is written; the ROM reads its top three bits at start-up; no part in the link's interrupt |
//!
//! A frame received or an error sets bit 4 of `400001`, which requests level 3: for a frame
//! until it is read, for an error until the status is read.  (The card's program writes
//! `404005` only before it restarts the card, so a received frame cannot wait on it: the
//! panel's Enter on a function from 20 up is answered by the card's interrupt routine at once,
//! as a machine does.)
//!
//! The link's time-out count: while bit 4 of `403001` is set (through `403003`), status bits
//! 6 (low) and 5 (high) count the periods of [`TIME_OUT_NS`] since it was set, up to 3.  A read
//! does not drop the count; dropping the bit does.  The count's first step sets bit 4 of
//! `400001` as an error does.
//!
//! How a frame travels, a stand-in's choice that the firmware's handshake accepts: a frame the
//! panel takes without answering (an SRC, first byte 05 or more; a `00` or `01` frame; the
//! function limits, `03` with a limit given) goes while the panel holds P3.5 high, with P1.7
//! held low over it, and ends at the panel's latch-output-3 acknowledge; a command (`02`, `04`,
//! `03 00 00 00`) asks for the line
//! with P3.4 low, goes once the panel drops P3.5, and ends with the panel's reply (or
//! [`NO_REPLY_NS`] after the panel's acknowledge).  A frame from the panel is acknowledged
//! by a low pulse on P1.7 (P3.5 high) or P3.4 (P3.5 low).
//!
//! After a frame the panel takes without answering, the card asks for the line again no sooner
//! than [`HOLD_OFF_NS`] later, a stand-in's choice: the firmware's interrupt takes such a frame and
//! its main loop handles it later, and while the panel waits for the card's answer to an Enter
//! (`F1 ff ..`) the main loop grants a request before it handles a frame already taken.  A request
//! at once after the frame would have the frame handled in the state the grant leaves (function
//! limits refused `0F 80 00 00`, the refusal and the answer to the request in one buffer: the
//! malformed frames and link resets after Enter on functions 20 and up).

use crate::panel_standin::{NotProvided, State, Taken, TICK_CYCLES};
use crate::{NotModelled, Time};
use solstice_cpu_mcs51::{sfr, Char, Mcs51, Port, Ports, Unanswered};
use std::collections::VecDeque;

pub const ROM_LEN: usize = 0x2000;
pub const FIFO: u32 = 0x40_4001;
pub const STATUS: u32 = 0x40_4003;
pub const CONTROL: u32 = 0x40_4005;
/// The panel's crystal: 7.3728 MHz (the part on the panel board).  The 8031 takes twelve of its
/// periods a machine cycle (about 1.63 µs), and its serial port, at the crystal over 768, runs at
/// 9,600 baud.
pub const CRYSTAL_HZ: u64 = 7_372_800;

/// `cycles` machine cycles of the panel's 8031, in nanoseconds (rounded down).
pub const fn cycles_ns(cycles: u64) -> u64 {
    (cycles as u128 * 12_000_000_000 / CRYSTAL_HZ as u128) as u64
}

/// The machine cycles of the panel's 8031 that `ns` nanoseconds hold (rounded down).
pub const fn ns_cycles(ns: u64) -> u64 {
    (ns as u128 * CRYSTAL_HZ as u128 / 12_000_000_000) as u64
}
/// A frame the panel acknowledged and did not answer ends after this: a stand-in's choice.
pub const NO_REPLY_NS: u64 = 100_000_000;
/// The acknowledge pulse after a frame from the panel: its delay and width, in machine cycles
/// (inside the windows the firmware samples).
const ACK_DELAY: u64 = 8;
const ACK_WIDTH: u64 = 24;
/// What `404005` holds at power on: a stand-in's choice of the strap that makes the card take
/// its storage as 2 MB.
const CONTROL_AT_POWER_ON: u8 = 0x80;
/// The card's wait before it asks for the line after a frame the panel took without answering:
/// one tick of the panel's timer 0 (19,661 machine cycles, 32 ms), so the firmware's main loop,
/// which runs at least once a tick, has handled the frame first.  A stand-in's choice.
pub const HOLD_OFF_NS: u64 = cycles_ns(19_661);
/// One step of the link's time-out count: a stand-in's choice inside the window the card's own
/// test of the count allows, more than 100 ms and at most 150 ms of the card's time at its rate
/// of one instruction a microsecond (and inside 74-111 ms, the same window for a 68000 at 10 MHz).
pub const TIME_OUT_NS: u64 = 105_000_000;
const COUNT_LOW: u8 = 1 << 6;
const COUNT_HIGH: u8 = 1 << 5;

/// A key of the panel: its address on the key multiplexer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    SelectDown = 0,
    SelectUp = 1,
    Enter = 2,
    /// The power switch pressed down.
    DelayedOff = 3,
    /// The power switch pressed up.
    PowerOn = 4,
}

/// The keylock's position: one of port A's bits 0-3 low.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keylock {
    Secure,
    Manual,
    Normal,
    Auto,
}

impl Keylock {
    fn pin(self) -> u8 {
        match self {
            Keylock::Secure => 1 << 0,
            Keylock::Manual => 1 << 1,
            Keylock::Normal => 1 << 2,
            Keylock::Auto => 1 << 3,
        }
    }
}

/// Which way a frame went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum From {
    Card,
    Panel,
}

/// A frame on the link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub at: Time,
    pub from: From,
    pub bytes: [u8; 4],
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Lcd {
    ddram: [u8; 80],
    address: u8,
    increment: bool,
}

impl Lcd {
    fn step(&mut self) {
        self.address = if self.increment { (self.address + 1) % 80 } else { (self.address + 79) % 80 };
    }

    fn command(&mut self, v: u8) {
        if v & 0x80 != 0 {
            self.address = (v & 0x7F) % 80;
        } else if v & 0xF8 == 0x00 && v & 0x04 != 0 {
            self.increment = v & 2 != 0;
        } else if v & 0xFE == 0x02 {
            self.address = 0;
        } else if v == 0x01 {
            self.ddram = [b' '; 80];
            self.address = 0;
            self.increment = true;
        }
        // function set, display control, shifts and the character generator change nothing shown
    }
}

/// The panel's board, as its 8031 sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PanelBoard {
    /// The 8255's inputs (1 = released), its control word and its port C outputs.
    port_a: u8,
    port_b: u8,
    port_c: u8,
    mode: u8,
    c_out: u8,
    lcd: Lcd,
    latch: u8,
    p1: u8,
    p3: u8,
    /// The handshake pins the link drives (true = high).
    p1_7: bool,
    p3_4: bool,
    out: VecDeque<Char>,
    /// Latch output 3 or 1 rose since the last look.
    ack3: bool,
    ack1: bool,
    key: Option<Key>,
    keylock: Keylock,
    /// A MOVX the board has nothing at.
    refused: Option<u16>,
}

impl Ports for PanelBoard {
    fn code(&mut self, _: u16) -> Result<u8, Unanswered> {
        // the firmware is fetched by Panel, which holds it; never asked here
        Err(Unanswered)
    }
    fn read_data(&mut self, addr: u16) -> Result<u8, Unanswered> {
        Ok(match addr {
            0x2000 => self.port_a & !self.keylock.pin(),
            // power good follows the power the panel turned on (a stand-in's choice)
            0x2001 => (self.port_b & !0x20) | if self.latch & 0x40 != 0 { 0x20 } else { 0 },
            0x2002 => (self.port_c & 0xF0) | (self.c_out & 0x0F),
            0x2003 => self.mode,
            // never busy: the address counter
            0x4002 => self.lcd.address & 0x7F,
            0x4003 => {
                let v = self.lcd.ddram[usize::from(self.lcd.address) % 80];
                self.lcd.step();
                v
            }
            _ => {
                self.refused = Some(addr);
                return Err(Unanswered);
            }
        })
    }
    fn write_data(&mut self, addr: u16, v: u8) -> Result<(), Unanswered> {
        match addr {
            0x2002 => self.c_out = v,
            0x2003 if v & 0x80 != 0 => {
                // a mode word clears the outputs
                self.mode = v;
                self.c_out = 0;
            }
            0x2003 => {
                let bit = (v >> 1) & 7;
                if v & 1 != 0 {
                    self.c_out |= 1 << bit;
                } else {
                    self.c_out &= !(1 << bit);
                }
            }
            0x4000 => self.lcd.command(v),
            0x4001 => {
                self.lcd.ddram[usize::from(self.lcd.address) % 80] = v;
                self.lcd.step();
            }
            _ => {
                self.refused = Some(addr);
                return Err(Unanswered);
            }
        }
        Ok(())
    }
    fn pins(&mut self, port: Port, latch: u8) -> u8 {
        match port {
            Port::P1 => {
                let closed = latch & 0x08 != 0 && self.key.is_some_and(|k| k as u8 == latch & 7);
                (latch & 0x77) | if self.p1_7 { 0x80 } else { 0 } | if closed { 0 } else { latch & 0x08 }
            }
            Port::P3 => latch & if self.p3_4 { 0xFF } else { !0x10 },
            _ => latch,
        }
    }
    fn latch_written(&mut self, port: Port, v: u8) {
        match port {
            Port::P1 => {
                self.p1 = v;
                // the latch follows while P1.6 is low
                if v & 0x40 == 0 {
                    let (a, d) = (v & 7, v & 0x10 != 0);
                    let old = self.latch;
                    if d {
                        self.latch |= 1 << a;
                    } else {
                        self.latch &= !(1 << a);
                    }
                    if self.latch != old && d {
                        self.ack3 |= a == 3;
                        self.ack1 |= a == 1;
                    }
                }
            }
            Port::P3 => self.p3 = v,
            _ => {}
        }
    }
    fn serial_out(&mut self, ch: Char) {
        self.out.push_back(ch);
    }
}

/// A frame the panel takes in its idle state without answering it.  `04 80`, `04 84` and
/// `04 88` are the card's power-off: the firmware takes them this way only (sent as a request
/// it does not know them and refuses).
fn takes_without_answer(f: &[u8; 4]) -> bool {
    match f[0] {
        0x00 | 0x01 => true,
        0x04 => matches!(f[1], 0x80 | 0x84 | 0x88),
        0x03 => f[1..] != [0, 0, 0],
        b => b >= 0x05,
    }
}

/// The ninth bit that gives a byte even parity.
fn parity(b: u8) -> bool {
    b.count_ones() % 2 == 1
}

/// The 2507's side of the link and the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Link {
    tx: Vec<u8>,
    frame: [u8; 4],
    sending: VecDeque<u8>,
    busy: bool,
    started: bool,
    /// Sent in the P3.5-high way.
    high: bool,
    request: bool,
    acked: Option<Time>,
    rx_part: Vec<u8>,
    rx: VecDeque<u8>,
    control: u8,
    errors: u8,
    interrupt_control: u8,
    /// The link has a frame or an error for the card (bit 4 of 400001).
    raised: bool,
    /// The acknowledge pulse: from, until (machine cycles), on P3.4 (else P1.7).
    pulse: Option<(u64, u64, bool)>,
    /// Since when the time-out count runs, and whether its first step was raised.
    counting: Option<(Time, bool)>,
    /// The card asks for the line no sooner than this ([`HOLD_OFF_NS`] after a frame the panel
    /// took without answering).
    quiet_until: Option<Time>,
}

/// The far end of the link: the panel's 8031 on its firmware, or the emulator's stand-in.
enum Far {
    Firmware(Box<Firmware>),
    StandIn(Box<StandIn>),
}

struct Firmware {
    rom: Vec<u8>,
    cpu: Mcs51,
    board: PanelBoard,
}

/// The stand-in and its frames under way: a frame of the card's is with the panel at
/// `arrives`; its answer is with the card at `reply`'s time, or it just ends at `ends`
/// (machine cycles).
struct StandIn {
    state: State,
    arrives: Option<u64>,
    reply: Option<(u64, [u8; 4])>,
    ends: Option<u64>,
}

/// A frame of four characters on the line (eleven bits each at 9,600 baud: 64 machine cycles a
/// bit, whatever the crystal).
const ARRIVES_AFTER: u64 = 2_816;
/// The stand-in's answer after the card's frame, and the end of a frame it does not answer:
/// as measured on the panel's firmware.
const REPLY_AFTER: u64 = 6_100;
const ENDS_AFTER: u64 = 3_100;

/// What stopped the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelStop {
    /// Its 8031, on its firmware.
    Firmware(solstice_cpu_mcs51::Stop),
    /// Something the stand-in does not have.
    StandIn(NotProvided),
}

pub struct Panel {
    far: Far,
    link: Link,
    /// Machine cycles run.
    cycles: u64,
    /// Every frame on the link, in order.
    pub frames: Vec<Frame>,
}

/// The panel's 8031 fetching from its firmware.
struct Fetching<'a> {
    rom: &'a [u8],
    board: &'a mut PanelBoard,
}

impl Ports for Fetching<'_> {
    fn code(&mut self, addr: u16) -> Result<u8, Unanswered> {
        self.rom.get(usize::from(addr)).copied().ok_or(Unanswered)
    }
    fn read_data(&mut self, addr: u16) -> Result<u8, Unanswered> {
        self.board.read_data(addr)
    }
    fn write_data(&mut self, addr: u16, v: u8) -> Result<(), Unanswered> {
        self.board.write_data(addr, v)
    }
    fn pins(&mut self, port: Port, latch: u8) -> u8 {
        self.board.pins(port, latch)
    }
    fn latch_written(&mut self, port: Port, v: u8) {
        self.board.latch_written(port, v)
    }
    fn serial_out(&mut self, ch: Char) {
        self.board.serial_out(ch)
    }
}

/// A firmware image that is not one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirmwareError(pub String);

fn fresh_link() -> Link {
    Link { tx: Vec::new(), frame: [0; 4], sending: VecDeque::new(), busy: false, started: false, high: false, request: false, acked: None, rx_part: Vec::new(), rx: VecDeque::new(), control: 0, errors: 0, interrupt_control: CONTROL_AT_POWER_ON, raised: false, pulse: None, counting: None, quiet_until: None }
}

impl Panel {
    /// The panel with its firmware (8 KB), just powered: its 8031 out of reset.
    pub fn new(firmware: &[u8]) -> Result<Panel, FirmwareError> {
        if firmware.len() != ROM_LEN {
            return Err(FirmwareError(format!("the panel's firmware is 8 KB; this is {:#x} bytes", firmware.len())));
        }
        let board = PanelBoard { port_a: 0xFF, port_b: 0xFE, port_c: 0xFF, mode: 0, c_out: 0, lcd: Lcd { ddram: [b' '; 80], address: 0, increment: true }, latch: 0, p1: 0xFF, p3: 0xFF, p1_7: true, p3_4: true, out: VecDeque::new(), ack3: false, ack1: false, key: None, keylock: Keylock::Normal, refused: None };
        let far = Far::Firmware(Box::new(Firmware { rom: firmware.to_vec(), cpu: Mcs51::new(), board }));
        Ok(Panel { far, link: fresh_link(), cycles: 0, frames: Vec::new() })
    }

    /// The panel as the emulator's stand-in ([`crate::panel_standin`]), its standby power just
    /// come.
    pub fn stand_in() -> Panel {
        let far = Far::StandIn(Box::new(StandIn { state: State::new(), arrives: None, reply: None, ends: None }));
        Panel { far, link: fresh_link(), cycles: 0, frames: Vec::new() }
    }

    /// Whether the far end is the stand-in.
    pub fn is_stand_in(&self) -> bool {
        matches!(self.far, Far::StandIn(_))
    }

    /// The operator presses a key (one at a time: a second press replaces the first).
    pub fn press(&mut self, key: Key) {
        match &mut self.far {
            Far::Firmware(f) => f.board.key = Some(key),
            Far::StandIn(s) => s.state.press(key),
        }
    }

    pub fn release(&mut self, key: Key) {
        match &mut self.far {
            Far::Firmware(f) if f.board.key == Some(key) => f.board.key = None,
            Far::Firmware(_) => {}
            Far::StandIn(s) => s.state.release(key),
        }
    }

    /// The keylock turned (it starts in Normal).
    pub fn set_keylock(&mut self, position: Keylock) {
        match &mut self.far {
            Far::Firmware(f) => f.board.keylock = position,
            Far::StandIn(s) => s.state.set_keylock(position),
        }
    }

    pub fn keylock(&self) -> Keylock {
        match &self.far {
            Far::Firmware(f) => f.board.keylock,
            Far::StandIn(s) => s.state.keylock(),
        }
    }

    /// The panel's time.
    pub fn time(&self) -> Time {
        Time::from_ns(cycles_ns(self.cycles))
    }

    /// The system's power, as the panel switched it (latch output 6).
    pub fn system_power(&self) -> bool {
        match &self.far {
            Far::Firmware(f) => f.board.latch & 0x40 != 0,
            Far::StandIn(s) => s.state.system_power(),
        }
    }

    /// The panel is ready for the card: the system's power is on and the firmware takes
    /// characters from the link.  A stand-in's choice: the card leaves reset then (a frame sent
    /// before the firmware takes characters would be lost).
    pub fn ready_for_card(&self) -> bool {
        match &self.far {
            Far::Firmware(f) => self.system_power() && f.cpu.sfr(sfr::IE) & 0x10 != 0,
            Far::StandIn(s) => s.state.ready_for_card(),
        }
    }

    /// The two bytes of the panel's storage its firmware keeps through every start (2Eh: how
    /// the system last came on; 2Fh: the IPL type): its start-up tests them without changing
    /// them and clears every other byte.  The panel's storage is battery backed: these outlast
    /// the loss of all power.
    pub fn kept_memory(&self) -> [u8; 2] {
        match &self.far {
            Far::Firmware(f) => {
                let m = f.cpu.iram();
                [m[0x2E], m[0x2F]]
            }
            Far::StandIn(s) => s.state.kept(),
        }
    }

    /// Those two bytes as the battery kept them, into a panel whose power has just come back.
    pub fn restore_memory(&mut self, kept: [u8; 2]) {
        match &mut self.far {
            Far::Firmware(f) => {
                let m = f.cpu.iram_mut();
                (m[0x2E], m[0x2F]) = (kept[0], kept[1]);
            }
            Far::StandIn(s) => s.state.set_kept(kept),
        }
    }

    /// The card's end of the link as a card just built has it (the panel's end is its own).
    pub fn fresh_link(&mut self) {
        self.link = fresh_link();
        match &mut self.far {
            Far::Firmware(f) => {
                f.board.p1_7 = true;
                f.board.p3_4 = true;
            }
            Far::StandIn(s) => (s.arrives, s.reply, s.ends) = (None, None, None),
        }
    }

    /// The IPL type put into the panel's storage (2Fh bits 0-1; 0 = A ... 3 = D), as function
    /// 02's second Enter or the card's set-type frame leaves it.  A stand-in's shortcut for the
    /// operator's keys.  Returns the byte before and after.
    pub fn hold_ipl_type(&mut self, ipl_type: u8) -> (u8, u8) {
        match &mut self.far {
            Far::Firmware(f) => {
                let cell = &mut f.cpu.iram_mut()[0x2F];
                let before = *cell;
                *cell = (before & !3) | (ipl_type & 3);
                (before, *cell)
            }
            Far::StandIn(s) => s.state.hold_ipl_type(ipl_type),
        }
    }

    /// The panel's state for a snapshot: which far end it is, that end's state and the link
    /// (not its firmware, which the caller gives again, nor the log of frames).
    pub fn save(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.is_stand_in());
        match &self.far {
            Far::Firmware(f) => {
                w.put(&f.cpu);
                let b = &f.board;
                w.put(&((b.port_a, b.port_b, b.port_c, b.mode), (b.c_out, b.latch, b.p1, b.p3)));
                w.put(&(b.lcd.ddram, b.lcd.address, b.lcd.increment));
                w.put(&(b.p1_7, b.p3_4, b.ack3, b.ack1, b.refused));
                w.put(&b.out.iter().map(|c| (c.data, c.ninth)).collect::<Vec<_>>());
                w.put(&(b.key.map(|k| k as u8), b.keylock as u8));
            }
            Far::StandIn(s) => {
                s.state.save(w);
                w.put(&(s.arrives, s.reply, s.ends));
            }
        }
        let l = &self.link;
        w.put(&((l.tx.clone(), l.frame, l.sending.clone()), (l.busy, l.started, l.high, l.request)));
        w.put(&((l.acked, l.rx_part.clone(), l.rx.clone()), (l.control, l.errors, l.interrupt_control, l.raised, l.pulse)));
        w.put(&(l.counting, l.quiet_until));
        w.u64(self.cycles);
    }

    pub fn load(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let stand_in: bool = r.get()?;
        if stand_in != self.is_stand_in() {
            return Err(r.error(if stand_in { "the state is of the panel's stand-in; this panel runs its firmware" } else { "the state is of a panel on its firmware; this panel is the stand-in" }));
        }
        match &mut self.far {
            Far::Firmware(f) => {
                f.cpu = r.get()?;
                let b = &mut f.board;
                ((b.port_a, b.port_b, b.port_c, b.mode), (b.c_out, b.latch, b.p1, b.p3)) = r.get()?;
                (b.lcd.ddram, b.lcd.address, b.lcd.increment) = r.get()?;
                (b.p1_7, b.p3_4, b.ack3, b.ack1, b.refused) = r.get()?;
                let out: Vec<(u8, bool)> = r.get()?;
                b.out = out.into_iter().map(|(data, ninth)| Char { data, ninth }).collect();
                let (key, keylock): (Option<u8>, u8) = r.get()?;
                const KEYS: [Key; 5] = [Key::SelectDown, Key::SelectUp, Key::Enter, Key::DelayedOff, Key::PowerOn];
                const LOCKS: [Keylock; 4] = [Keylock::Secure, Keylock::Manual, Keylock::Normal, Keylock::Auto];
                b.key = match key {
                    Some(k) => Some(*KEYS.get(usize::from(k)).ok_or_else(|| r.error("not a key"))?),
                    None => None,
                };
                b.keylock = *LOCKS.get(usize::from(keylock)).ok_or_else(|| r.error("not a keylock position"))?;
            }
            Far::StandIn(s) => {
                s.state.load(r)?;
                (s.arrives, s.reply, s.ends) = r.get()?;
            }
        }
        let l = &mut self.link;
        ((l.tx, l.frame, l.sending), (l.busy, l.started, l.high, l.request)) = r.get()?;
        ((l.acked, l.rx_part, l.rx), (l.control, l.errors, l.interrupt_control, l.raised, l.pulse)) = r.get()?;
        (l.counting, l.quiet_until) = r.get()?;
        self.cycles = r.u64()?;
        Ok(())
    }

    /// The frames logged so far, taken from the log.
    pub fn take_frames(&mut self) -> Vec<Frame> {
        std::mem::take(&mut self.frames)
    }

    /// The characters the firmware cut off by writing its serial port while they went out
    /// (the firmware's instruction address and the character), since the last look.  The
    /// stand-in cuts none off.
    pub fn take_cut_off(&mut self) -> Vec<(u16, u8)> {
        match &mut self.far {
            Far::Firmware(f) => f.cpu.take_cut_off().into_iter().map(|(pc, c)| (pc, c.data)).collect(),
            Far::StandIn(_) => Vec::new(),
        }
    }

    /// How often the card's answer to the operator's Enter came too late for the panel (it
    /// then shows `11     0000 CCCC`), since the last look.  Counted by the stand-in; the
    /// firmware's own display tells.
    pub fn take_late(&mut self) -> u64 {
        match &mut self.far {
            Far::Firmware(_) => 0,
            Far::StandIn(s) => s.state.take_late(),
        }
    }

    /// The IPL type the panel holds, 0-3 for A-D: the low two bits of its second kept byte,
    /// which the type selection at function 02 and the card's `01 02 tt ..` frame set (what
    /// the panel answers the card's `02 ..` frame with).
    pub fn held_ipl_type(&self) -> u8 {
        self.kept_memory()[1] & 3
    }

    pub fn display(&self) -> String {
        let cells: [u8; 16] = match &self.far {
            Far::Firmware(f) => f.board.lcd.ddram[..16].try_into().expect("sixteen cells"),
            Far::StandIn(s) => s.state.display(),
        };
        cells.iter().map(|&c| if (0x20..0x7F).contains(&c) { c as char } else { '?' }).collect()
    }

    /// The level-3 request's source, `400001` bit 4, raised since the last look.
    pub fn take_raised(&mut self) -> bool {
        std::mem::take(&mut self.link.raised)
    }

    /// Whether the link still has what requests level 3: a frame waiting, an error not read,
    /// or its time-out count running past its first step.
    /// A stand-in's reading: the request follows the link's state, so a request whose cause
    /// the card's code has taken (the frame read, the status read) asks no more.
    pub fn has_cause(&self, now: Time) -> bool {
        !self.link.rx.is_empty() || self.link.errors != 0 || self.count(now) > 0
    }

    /// Run the panel up to `now`.
    pub fn run_to(&mut self, now: Time) -> Result<(), PanelStop> {
        let target = ns_cycles(now.ns());
        if self.is_stand_in() {
            return self.stand_in_to(target);
        }
        while self.cycles < target {
            let Far::Firmware(f) = &mut self.far else { unreachable!("the firmware's loop") };
            let n = f.cpu.step(&mut Fetching { rom: &f.rom, board: &mut f.board }).map_err(PanelStop::Firmware)?;
            self.cycles += u64::from(n);
            self.service();
        }
        Ok(())
    }

    /// Where the panel's quiet stretch from `now` ends, on the stand-in: the first time at which
    /// [`Panel::run_to`] has something to do (its next tick, frame or time-out step), or at which
    /// [`Panel::has_cause`] changes by the time-out count alone.  Until then a run is a move of
    /// its clock only, and runs may be left out and made up at once.  `None` on the firmware,
    /// which runs all the time.
    pub fn quiet_until(&self, now: Time) -> Option<Time> {
        let Far::StandIn(s) = &self.far else { return None };
        let tick = (self.cycles / TICK_CYCLES + 1) * TICK_CYCLES;
        let step = match self.link.counting {
            Some((from, false)) => Some(ns_cycles(from.ns() + TIME_OUT_NS)),
            _ => None,
        };
        let next = [Some(tick), s.arrives, s.reply.map(|r| r.0), s.ends, step].into_iter().flatten().min()?.max(self.cycles);
        // the first time whose cycles reach `next`: run_to(t) does nothing for every earlier t
        let at = Time::from_ns(((u128::from(next) * 12_000_000_000 + u128::from(CRYSTAL_HZ) - 1) / u128::from(CRYSTAL_HZ)) as u64);
        // the count passes 0 when the link has counted TIME_OUT_NS
        let cause = self.link.counting.map(|(from, _)| Time::from_ns(from.ns() + TIME_OUT_NS)).filter(|&t| t > now);
        Some(cause.map_or(at, |c| c.min(at)))
    }

    /// The stand-in up to cycle `target`: its ticks and its frames, each at its time.
    fn stand_in_to(&mut self, target: u64) -> Result<(), PanelStop> {
        loop {
            let Far::StandIn(s) = &mut self.far else { unreachable!("the stand-in's loop") };
            let tick = (self.cycles / TICK_CYCLES + 1) * TICK_CYCLES;
            // the time-out count's first step, which requests level 3 as it does on the firmware
            let step = match self.link.counting {
                Some((from, false)) => Some(ns_cycles(from.ns() + TIME_OUT_NS)),
                _ => None,
            };
            let next = [Some(tick), s.arrives, s.reply.map(|r| r.0), s.ends, step].into_iter().flatten().min().expect("a tick").max(self.cycles);
            if next > target {
                self.cycles = self.cycles.max(target);
                return Ok(());
            }
            self.cycles = next;
            let now = Time::from_ns(cycles_ns(next));
            let l = &mut self.link;
            if let (Some((from, false)), true) = (l.counting, step.is_some_and(|at| at <= next)) {
                l.counting = Some((from, true));
                l.raised = true;
            }
            if s.arrives == Some(next) {
                s.arrives = None;
                match s.state.frame(l.frame).map_err(PanelStop::StandIn)? {
                    Taken::Reply(bytes) => s.reply = Some((next + REPLY_AFTER - ARRIVES_AFTER, bytes)),
                    Taken::Ended => s.ends = Some(next + ENDS_AFTER - ARRIVES_AFTER),
                    Taken::Lost => {}
                }
            }
            if s.ends == Some(next) {
                s.ends = None;
                l.busy = false;
                l.started = false;
            }
            let mut to_card = None;
            if let Some((_, bytes)) = s.reply.filter(|r| r.0 == next) {
                s.reply = None;
                l.busy = false;
                l.started = false;
                to_card = Some(bytes);
            }
            if next == tick {
                s.state.tick();
                if let Some(stop) = s.state.take_stop() {
                    return Err(PanelStop::StandIn(stop));
                }
            }
            // a frame of the panel's own goes when the line is free, and takes its time on it
            if to_card.is_none() && !l.busy && s.reply.is_none() && s.state.ready_for_card() {
                if let Some(bytes) = s.state.take_out() {
                    s.reply = Some((next + ARRIVES_AFTER, bytes));
                }
            }
            if let Some(bytes) = to_card {
                if !l.rx.is_empty() {
                    l.errors |= 0x20;
                    l.rx.clear();
                }
                l.rx.extend(bytes.iter());
                l.raised = true;
                crate::log(&mut self.frames, Frame { at: now, from: From::Panel, bytes });
            }
        }
    }

    /// Bit 4 of `403001` is `on` from `now`: the time-out count runs while it is set.
    pub fn set_counting(&mut self, on: bool, now: Time) {
        match (on, self.link.counting) {
            (true, None) => self.link.counting = Some((now, false)),
            (false, _) => self.link.counting = None,
            _ => {}
        }
    }

    /// The time-out count at `now` (0-3).
    fn count(&self, now: Time) -> u8 {
        self.link.counting.map_or(0, |(from, _)| (now.since(from) / TIME_OUT_NS).min(3) as u8)
    }

    fn service(&mut self) {
        let now = self.time();
        let cycles = self.cycles;
        if let Some((from, false)) = self.link.counting {
            if now.since(from) >= TIME_OUT_NS {
                self.link.counting = Some((from, true));
                self.link.raised = true;
            }
        }
        let Far::Firmware(f) = &mut self.far else { return };
        let l = &mut self.link;
        let b = &mut f.board;
        while let Some(ch) = b.out.pop_front() {
            if ch.ninth != parity(ch.data) {
                l.errors |= 0x08;
                l.raised = true;
            }
            l.rx_part.push(ch.data);
            if l.rx_part.len() == 4 {
                let f = std::mem::take(&mut l.rx_part);
                if !l.rx.is_empty() {
                    l.errors |= 0x20;
                    l.rx.clear();
                }
                l.rx.extend(f.iter());
                l.raised = true;
                // the reply ends the exchange
                if l.busy && l.acked.is_some() {
                    l.busy = false;
                    l.started = false;
                    l.acked = None;
                }
                l.pulse = Some((cycles + ACK_DELAY, cycles + ACK_DELAY + ACK_WIDTH, b.p3 & 0x20 == 0));
                crate::log(&mut self.frames, Frame { at: now, from: From::Panel, bytes: [f[0], f[1], f[2], f[3]] });
            }
        }
        let (a3, a1) = (std::mem::take(&mut b.ack3), std::mem::take(&mut b.ack1));
        if a3 || a1 {
            let quiet = l.sending.is_empty() && !f.cpu.receiving();
            if l.busy && l.high && a3 && quiet {
                l.busy = false;
                l.started = false;
                l.high = false;
                l.quiet_until = Some(now.after(HOLD_OFF_NS));
            } else if l.busy && !l.high && quiet && l.started && l.acked.is_none() {
                l.acked = Some(now);
            }
        }
        if l.acked.is_some_and(|t| now.since(t) > NO_REPLY_NS) {
            l.busy = false;
            l.started = false;
            l.acked = None;
        }
        let p35_high = b.p3 & 0x20 != 0;
        if l.busy && !l.started && takes_without_answer(&l.frame) && p35_high && !l.request {
            l.started = true;
            l.high = true;
            l.sending.extend(l.frame.iter());
        }
        if l.busy && !l.started {
            if l.request && !p35_high {
                l.request = false;
                l.started = true;
                l.sending.extend(l.frame.iter());
            } else if p35_high && l.quiet_until.map_or(true, |t| now >= t) {
                l.request = true;
                l.quiet_until = None;
            }
        }
        if !f.cpu.receiving() {
            if let Some(d) = l.sending.pop_front() {
                // the receiver is free: a character never meets another
                let _ = f.cpu.serial_in(Char { data: d, ninth: parity(d) });
            }
        }
        let mut p17 = !(l.high && l.busy);
        let mut p34 = !l.request;
        if let Some((from, until, on34)) = l.pulse {
            if cycles >= until {
                l.pulse = None;
            } else if cycles >= from {
                if on34 {
                    p34 = false;
                } else {
                    p17 = false;
                }
            }
        }
        b.p1_7 = p17;
        b.p3_4 = p34;
    }

    fn status(&self, now: Time) -> u8 {
        let l = &self.link;
        let count = self.count(now);
        let count = if count & 1 != 0 { COUNT_LOW } else { 0 } | if count & 2 != 0 { COUNT_HIGH } else { 0 };
        (l.control & 0x06) | l.errors | count | if l.rx.is_empty() { 0 } else { 0x80 } | u8::from(l.busy)
    }

    /// A MOVX of the firmware the panel's board has nothing at.
    pub fn refused(&self) -> Option<u16> {
        match &self.far {
            Far::Firmware(f) => f.board.refused,
            Far::StandIn(_) => None,
        }
    }

    pub fn read(&mut self, addr: u32, now: Time) -> Result<u8, NotModelled> {
        match addr {
            FIFO => Ok(self.link.rx.pop_front().unwrap_or_else(|| {
                self.link.errors |= 0x10;
                self.link.raised = true;
                0
            })),
            STATUS => {
                let s = self.status(now);
                self.link.errors = 0;
                Ok(s)
            }
            CONTROL => Ok(self.link.interrupt_control),
            _ => Err(NotModelled),
        }
    }

    pub fn write(&mut self, addr: u32, v: u8, now: Time) -> Result<(), NotModelled> {
        let l = &mut self.link;
        match addr {
            FIFO => {
                l.tx.push(v);
                if l.tx.len() == 4 {
                    l.frame.copy_from_slice(&l.tx);
                    l.tx.clear();
                    l.busy = true;
                    l.started = false;
                    if let Far::StandIn(s) = &mut self.far {
                        l.started = true;
                        s.arrives = Some(ns_cycles(now.ns()) + ARRIVES_AFTER);
                    }
                    crate::log(&mut self.frames, Frame { at: now, from: From::Card, bytes: l.frame });
                }
            }
            STATUS => {
                l.control = v & 0x06;
                l.errors = 0;
            }
            CONTROL => l.interrupt_control = v,
            _ => return Err(NotModelled),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// The card's power-off frames go to the panel as frames it takes without answering (the
    /// only way its firmware knows them); the other `04` frames are requests.
    #[test]
    fn the_cards_power_off_frame_is_taken_without_an_answer() {
        for b in [0x80, 0x84, 0x88] {
            assert!(super::takes_without_answer(&[0x04, b, 0, 0]));
        }
        assert!(!super::takes_without_answer(&[0x04, 0x08, 0, 0]));
        assert!(!super::takes_without_answer(&[0x04, 0x00, 0, 0]));
    }

    use super::*;

    impl Panel {
        fn firmware(&mut self) -> &mut Firmware {
            match &mut self.far {
                Far::Firmware(f) => f,
                Far::StandIn(_) => panic!("the panel is the stand-in"),
            }
        }
    }

    /// Firmware written for the test: set up the serial port in mode 3 at a bit time of two
    /// cycles, echo every frame of four characters back with its first byte + 0xF0, and show
    /// the bytes received on the LCD.
    fn firmware() -> Vec<u8> {
        let mut rom = vec![0u8; ROM_LEN];
        let program: &[u8] = &[
            0x75, 0x89, 0x20, // MOV TMOD,#20
            0x75, 0x8D, 0xFF, // MOV TH1,#FF
            0x75, 0x87, 0x80, // MOV PCON,#80 (SMOD: 16 overflows a bit)
            0xD2, 0x8E, // SETB TR1
            0x75, 0x98, 0xD0, // MOV SCON,#D0 (mode 3, REN)
            0x75, 0xA8, 0x00, // MOV IE,#00 (polled)
            0x78, 0x30, // MOV R0,#30
            0x90, 0x40, 0x01, // MOV DPTR,#4001 (LCD data)
            // 0x0016 wait: JNB RI,$
            0x30, 0x98, 0xFD, //
            0xC2, 0x98, // CLR RI
            0xE5, 0x99, // MOV A,SBUF
            0xF6, // MOV @R0,A
            0xF0, // MOVX @DPTR,A (to the LCD)
            0x08, // INC R0
            0xB8, 0x34, 0xF3, // CJNE R0,#34,wait
            // reply: four characters from 30, the first + F0
            0x78, 0x30, // MOV R0,#30
            0xE6, // 0x0025 MOV A,@R0
            0xB8, 0x30, 0x02, // CJNE R0,#30,+2
            0x44, 0xF0, // ORL A,#F0
            0xA2, 0xD0, // MOV C,P
            0x92, 0x9B, // MOV TB8,C (even parity)
            0xF5, 0x99, // MOV SBUF,A
            0x30, 0x99, 0xFD, // JNB TI,$
            0xC2, 0x99, // CLR TI
            0x08, // INC R0
            0xB8, 0x34, 0xEB, // CJNE R0,#34,0x0025
            0x80, 0xFE, // SJMP $
        ];
        rom[..program.len()].copy_from_slice(program);
        rom
    }

    #[test]
    fn a_received_frame_requests_its_interrupt_whatever_404005_holds() {
        let mut p = Panel::new(&firmware()).unwrap();
        // in the panel's machine cycles
        let t = |c: u64| Time::from_ns(cycles_ns(c));
        p.write(CONTROL, 0, t(10)).unwrap();
        p.run_to(t(50)).unwrap();
        for b in [0x12, 0x00, 0x34, 0x56] {
            p.write(FIFO, b, t(50)).unwrap();
        }
        p.run_to(t(2_000)).unwrap();
        assert!(p.has_cause(t(2_000)), "the reply waits and asks for level 3 with 404005 at 0");
        for _ in 0..4 {
            p.read(FIFO, t(2_000)).unwrap();
        }
        assert!(!p.has_cause(t(2_000)), "taken: no more");
    }

    #[test]
    fn a_frame_goes_to_the_panel_and_its_reply_comes_back() {
        let mut p = Panel::new(&firmware()).unwrap();
        // the test firmware never drops P3.5: a frame whose first byte is 10 or more goes
        // in the panel's machine cycles
        let t = |c: u64| Time::from_ns(cycles_ns(c));
        p.run_to(t(50)).unwrap();
        for b in [0x12, 0x00, 0x34, 0x56] {
            p.write(FIFO, b, t(50)).unwrap();
        }
        assert_eq!(p.read(STATUS, t(50)), Ok(0x01), "outstanding");
        p.run_to(t(2_000)).unwrap();
        assert_eq!(&p.display()[..4], "??4V");
        assert_eq!(p.frames.iter().map(|f| (f.from, f.bytes)).collect::<Vec<_>>(), vec![(From::Card, [0x12, 0, 0x34, 0x56]), (From::Panel, [0xF2, 0, 0x34, 0x56])]);
        assert!(p.take_raised());
        assert_eq!(p.read(STATUS, t(2_000)).map(|s| s & 0x80), Ok(0x80));
        let reply: Vec<u8> = (0..4).map(|_| p.read(FIFO, t(2_000)).unwrap()).collect();
        assert_eq!(reply, vec![0xF2, 0, 0x34, 0x56]);
        p.read(FIFO, t(2_000)).unwrap();
        assert_eq!(p.read(STATUS, t(2_000)).map(|s| s & 0x10), Ok(0x10), "an empty read is reported");
        assert_eq!(p.read(STATUS, t(2_000)).map(|s| s & 0x78), Ok(0), "and dropped by the read");
    }

    #[test]
    fn keys_are_read_through_the_multiplexer_and_the_keylock_on_port_a() {
        assert!(Panel::new(&[0; 100]).is_err());
        let mut p = Panel::new(&firmware()).unwrap();
        assert_eq!(p.firmware().board.read_data(0x2000), Ok(0xFB), "Normal");
        p.set_keylock(Keylock::Manual);
        assert_eq!(p.firmware().board.read_data(0x2000), Ok(0xFD));
        p.press(Key::PowerOn);
        assert_eq!(p.firmware().board.pins(Port::P1, 0xFC) & 0x08, 0, "address 4 closed");
        assert_eq!(p.firmware().board.pins(Port::P1, 0xFB) & 0x08, 0x08, "address 3 open");
        p.release(Key::PowerOn);
        assert_eq!(p.firmware().board.pins(Port::P1, 0xFC) & 0x08, 0x08);
        p.firmware().board.p1_7 = true;
        assert_eq!(p.firmware().board.pins(Port::P1, 0x7F) & 0x80, 0x80, "P1.7 is the 2507's line, not the latch");
        assert!(takes_without_answer(&[0x03, 0x0D, 0x1A, 0]) && !takes_without_answer(&[0x03, 0, 0, 0]) && !takes_without_answer(&[0x02, 0, 0, 0]));
        assert_eq!(p.firmware().board.read_data(0x6000), Err(Unanswered));
        assert_eq!(p.read(CONTROL, Time::ZERO), Ok(0x80));
    }

    #[test]
    fn the_time_out_count_steps_while_it_runs_and_is_dropped_with_its_bit() {
        let mut p = Panel::new(&firmware()).unwrap();
        let ms = |n: u64| Time::from_ns(n * 1_000_000);
        p.set_counting(true, ms(10));
        p.set_counting(true, ms(50));
        let mut seen = Vec::new();
        for at in [100, 114, 115, 200, 219, 220, 330, 400] {
            p.run_to(ms(at)).unwrap();
            seen.push((at, p.read(STATUS, ms(at)).unwrap() & 0x60, p.take_raised()));
        }
        assert_eq!(seen, [(100, 0, false), (114, 0, false), (115, 0x40, true), (200, 0x40, false), (219, 0x40, false), (220, 0x20, false), (330, 0x60, false), (400, 0x60, false)], "counted from its first setting; a read keeps it");
        p.set_counting(false, ms(400));
        assert_eq!(p.read(STATUS, ms(400)).map(|s| s & 0x60), Ok(0));
        p.run_to(ms(600)).unwrap();
        assert!(!p.take_raised());
    }

    /// After a frame the panel took without answering (acknowledged on latch output 3), the
    /// card's next command asks for the line (P3.4 low) only a tick of the panel's timer later.
    #[test]
    fn the_stand_ins_time_out_count_requests_level_3_at_its_first_step() {
        let mut p = Panel::stand_in();
        let ms = |n: u64| Time::from_ns(n * 1_000_000);
        p.set_counting(true, ms(10));
        let mut seen = Vec::new();
        for at in [100, 114, 115, 200, 220, 330] {
            p.run_to(ms(at)).unwrap();
            seen.push((at, p.read(STATUS, ms(at)).unwrap() & 0x60, p.take_raised()));
        }
        assert_eq!(seen, [(100, 0, false), (114, 0, false), (115, 0x40, true), (200, 0x40, false), (220, 0x20, false), (330, 0x60, false)], "as the firmware panel's link does");
        p.set_counting(false, ms(400));
        p.set_counting(true, ms(500));
        p.run_to(ms(604)).unwrap();
        assert!(!p.take_raised());
        p.run_to(ms(605)).unwrap();
        assert!(p.take_raised(), "each count has its own first step");
        p.set_counting(false, ms(700));
        p.run_to(ms(900)).unwrap();
        assert!(!p.take_raised());
    }

    #[test]
    fn a_command_after_a_frame_taken_without_an_answer_waits_a_tick_for_the_line() {
        let mut rom = vec![0u8; ROM_LEN];
        let program: &[u8] = &[
            0x75, 0x89, 0x20, // MOV TMOD,#20
            0x75, 0x8D, 0xFF, // MOV TH1,#FF
            0x75, 0x87, 0x80, // MOV PCON,#80
            0xD2, 0x8E, // SETB TR1
            0x75, 0x98, 0xD0, // MOV SCON,#D0
            0x75, 0xA8, 0x00, // MOV IE,#00
            0x78, 0x30, // MOV R0,#30
            0x30, 0x98, 0xFD, // 0x0013 JNB RI,$
            0xC2, 0x98, // CLR RI
            0xE5, 0x99, // MOV A,SBUF
            0x08, // INC R0
            0xB8, 0x34, 0xF5, // CJNE R0,#34,0x0013
            0x75, 0x90, 0xBB, // MOV P1,#BB: latch output 3 high (P1.6 low strobes)
            0x75, 0x90, 0xFF, // MOV P1,#FF
            0x80, 0xFE, // SJMP $ (P3.5 stays high)
        ];
        rom[..program.len()].copy_from_slice(program);
        let mut p = Panel::new(&rom).unwrap();
        // in the panel's machine cycles
        let us = |c: u64| Time::from_ns(cycles_ns(c));
        p.run_to(us(50)).unwrap();
        for b in [0x12, 0x00, 0x34, 0x56] {
            p.write(FIFO, b, us(50)).unwrap();
        }
        p.run_to(us(2_000)).unwrap();
        assert_eq!(p.read(STATUS, us(2_000)).map(|s| s & 1), Ok(0), "taken and acknowledged");
        for b in [0x02, 0x00, 0x00, 0x00] {
            p.write(FIFO, b, us(2_000)).unwrap();
        }
        p.run_to(us(10_000)).unwrap();
        assert!(p.firmware().board.p3_4, "no request inside the tick");
        p.run_to(us(25_000)).unwrap();
        assert!(!p.firmware().board.p3_4, "the request once the tick has passed");
    }
}
