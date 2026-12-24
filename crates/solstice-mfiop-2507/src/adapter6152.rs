//! A two-port communications adapter card (the 6152 type, the Comm Adaptor) in one of the card's
//! slots: its port registers, its timer, its two DMA channels a port (B transmits, A receives), its
//! leads, and its identification ROS.
//!
//! The card in slot `k` answers in a 32 KB window at `600000 + 0x8000 (k - 1)`.  Below
//! `+4000` are the ports' registers (port = address bit 7, register = bits 0-5; the blocks
//! repeat through the window's first half); from `+4000` the ROS, one byte at each odd address
//! (`+4000 + 2n + 1` = byte n; the even ones read FF).  Port registers:
//!
//! | reg | what |
//! |---|---|
//! | `+01` | status: bit 7 channel A's count ran out, bit 6 a channel-B block ended (not the last), bits 0-5 other reports (2A: a write with wrong parity; 05: attention); each dropped by writing it |
//! | `+03` | transmit status: bit 0 the frame ended, `48` underrun; dropped by writing |
//! | `+05` | receive status: bit 6 overrun, bit 5 the line went idle (the carrier fell, or 15 ones came after a frame that nothing followed), the frame-end codes (`01`, `81`, `0A`); dropped by writing |
//! | `+07` | bits 0-1 the timer ran out, bits 4-7 the leads changed (7/6 `+09` bit 7 rose/fell, 5/4 bit 6), bits 2-3 the loop's third lead (`+17` bit 0) fell/rose; dropped by writing |
//! | `+09` | the input leads |
//! | `+0B` | the timer: counts down one a [`TIMER_UNIT_NS`] from what is written (0 stops it) |
//! | `+11` | command: bit 7 resets the port, bit 0 asks the board for attention |
//! | `+17` | the output leads (bit 7 DTR, bit 6 RTS); bit 3 wraps the transmitter to the receiver; bit 7 falling latches a wrap plug's leads |
//! | `+1E` | bits 0-1 (of the byte) the card's internal loop: the transmitter wraps to the receiver and the output leads to the inputs, the line and the modem left out |
//! | `+2F` | the cable's sense, read after a reset: `2B` a wrap plug, `2D` an EIA-232 / V.24 cable |
//! | `+21`, `+23`, `+25`, `+27` | the enables of `+01`, `+03`, `+05`, `+07` |
//! | `+28` / `+37` | channel A: count (word), address (three bytes) |
//! | `+30` / `+33` | channel B: count (word), address (three bytes) |
//! | `+3B` | channel B's go (bit 7; bit 4: this block ends the frame; bit 5: it ends the frame and the next block, given at this one's end (`+01` bit 6), begins another) |
//! | `+3F` | the port's first interrupt vector |
//! | others | they hold what is written |
//!
//! In the internal loop a change of the output leads reaches `+07` [`LOOP_LEAD_NS`] after the
//! write that made it.
//!
//! The port interrupts at level 6 on vector `+3F` plus: 1 a lead change, 2 the timer, 3
//! receive status, 4 transmit status, 5 a channel-B block, 6 channel A's count, 7 other
//! reports.

use crate::{NotModelled, Time};
use solstice_cpu_m68k::Size;

pub const LEVEL: u8 = 6;
/// One unit of a port's timer: a stand-in's choice.
pub const TIMER_UNIT_NS: u64 = 100_000;
/// The line's speed when none is set: 9,600 bits a second.
pub const SPEED: u32 = 9_600;
/// The speeds a port's line takes, in bits a second: an EIA-232 / V.24 line's.
pub const SPEEDS: std::ops::RangeInclusive<u32> = 600..=19_200;
pub const PORTS: usize = 2;
/// What `+2F` reads with a wrap plug on the port.
pub const SENSE_WRAP_PLUG: u8 = 0x2B;
/// What `+2F` reads with an EIA-232 / V.24 cable on the port: a stand-in's choice.  Its low
/// four bits reach the system as the port's cable identifier (the ROS's "CO" code), and OS/400
/// V1R1 takes 4, 6 or E for an `*RS232V24` line, any other as the wrong cable; the card's
/// start-up test takes anything but the plug as a cable.
pub const SENSE_EIA232: u8 = 0x24;
/// How long a lead change takes through the internal loop to `+07`: a stand-in's choice (the
/// card's test clears `+07` just after the write, then waits for the change).
pub const LOOP_LEAD_NS: u64 = TIMER_UNIT_NS;
/// One byte through a wrap or the internal loop, which the card clocks itself: a stand-in's
/// choice (the card's test times a looped frame of up to 14 bytes against a 2E-unit timer, so
/// a loop at a line's speed would fail it).
pub const LOOP_BYTE_NS: u64 = 64_000;
const WINDOW: u32 = 0x8000;
const ROS_AT: u32 = 0x4000;
const W1C: [usize; 4] = [0x01, 0x03, 0x05, 0x07];

/// The slot's window.
pub fn window(slot: u8) -> std::ops::Range<u32> {
    let base = 0x60_0000 + WINDOW * (u32::from(slot) - 1);
    base..base + WINDOW
}

/// What the port's leads are connected to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leads {
    /// A wrap plug: the output leads come back as inputs (on the strobe).
    Wrap,
    /// A modem: the input leads are its data set ready (`+09` bit 7, following our data terminal
    /// ready, `+17` bit 7), its clear to send (bit 6, following our request to send, bit 6, when
    /// it gives one) and its carrier (bit 4).  The card's line code waits for bit 6 to rise
    /// after raising request to send, and its internal loop wraps `+17` bit 6 to `+09` bit 6.
    Modem { carrier: bool, clear_to_send: bool },
}

/// What a port's line has at its far end, when it has one: the signals the other end holds up.
/// Behind the modem a far end shows as the modem's carrier (`+09` bit 4) while it requests to
/// send, and it can withhold clear to send; data set ready stays the modem's own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Far {
    pub dtr: bool,
    pub rts: bool,
    pub cts_down: bool,
}

/// What a port puts on its line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineOut {
    /// A frame, at its end (the closing flag): its address (`+13` then) and the rest.
    /// `followed`: the transmitter goes straight on into another frame.
    Frame { address: u8, bytes: Vec<u8>, followed: bool },
    /// The port's data terminal ready and request to send changed to these.
    Leads(Far),
}

/// One thing a port put on its line, and when in the card's time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub port: usize,
    pub at: Time,
    pub what: LineOut,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Line {
    tx_next: Option<Time>,
    tx_last: bool,
    /// The block ends the frame and the program is told at the block's end, to start the
    /// next frame behind it (`+3B` bit 5).
    tx_chain: bool,
    /// A block has ended that was not the transmission's last: the next `+3B` goes on.
    tx_more: bool,
    underrun_due: Option<Time>,
    end_due: Option<Time>,
    rx_frame: bool,
    tx_frame: Vec<u8>,
    /// The internal loop's lead changes on their way to `+07`: when, the change bits, the
    /// inputs then.
    lead_due: Option<(Time, u8, u8)>,
    /// Frames come from the line for the receiver (each without its address), the first one
    /// coming in now: the next of its bytes and when it comes.
    rx_in: std::collections::VecDeque<Vec<u8>>,
    rx_at: usize,
    rx_next: Option<Time>,
    /// The last frame from the line was followed straight on by another: the line is not idle
    /// after it.
    rx_followed: bool,
    /// When the line, idle after its last frame, shows it (`+05` bit 5).
    idle_due: Option<Time>,
    /// The other end of the line, if there is one.
    far: Option<Far>,
    /// The frame coming in is the receiver's.
    rx_taken: bool,
    /// The last frame's address, which `+15` reads (writes to it are the port's own address).
    rx_address: Option<u8>,
}

/// The frame check of SDLC (CRC-16 of X.25, bits low first), before it is complemented.
fn crc_x25(bytes: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &b in bytes {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { crc >> 1 ^ 0x8408 } else { crc >> 1 };
        }
    }
    crc
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    slot: u8,
    ros: Vec<u8>,
    /// What `+2F` reads after a reset: the interface the port senses.
    sense: u8,
    leads: Leads,
    /// The line's bits a second, in the card's time.
    speed: u32,
    regs: [[u8; 0x40]; PORTS],
    timer_due: [Option<Time>; PORTS],
    lines: [Line; PORTS],
    /// The board forces wrong parity on writes to the card (board control `401001` bit 4).
    pub parity_forced: bool,
    /// The card asked the board for attention.
    attention: bool,
    /// What each port put on its line (no wrap), in the order of the card's time.
    pub sent: Vec<Sent>,
}

fn get24(r: &[u8; 0x40], o: usize) -> u32 {
    u32::from(r[o]) << 16 | u32::from(r[o + 1]) << 8 | u32::from(r[o + 2])
}

fn set24(r: &mut [u8; 0x40], o: usize, v: u32) {
    r[o..o + 3].copy_from_slice(&v.to_be_bytes()[1..]);
}

fn get16(r: &[u8; 0x40], o: usize) -> u16 {
    u16::from_be_bytes([r[o], r[o + 1]])
}

fn set16(r: &mut [u8; 0x40], o: usize, v: u16) {
    r[o..o + 2].copy_from_slice(&v.to_be_bytes());
}

impl Adapter {
    /// What port `p`'s `+13` holds: the SDLC address the port sends ahead of a frame's data
    /// (the card's line code writes it just before the transmitter starts).
    pub fn address(&self, p: usize) -> u8 {
        self.regs[p][0x13]
    }

    /// What the ports put on their lines so far, taken from the log.
    pub fn take_sent(&mut self) -> Vec<Sent> {
        std::mem::take(&mut self.sent)
    }

    fn put_frame(&mut self, p: usize, at: Time, bytes: Vec<u8>, followed: bool) {
        let address = self.address(p);
        crate::log(&mut self.sent, Sent { port: p, at, what: LineOut::Frame { address, bytes, followed } });
    }

    /// Port `p`'s `+17` was `was`: a change of its DTR or RTS goes on the line now (not in the
    /// internal loop, which keeps the leads to itself).
    fn put_leads(&mut self, p: usize, was: u8, now: Time) {
        if (was ^ self.regs[p][0x17]) & 0xC0 != 0 && !self.looped(p) {
            let leads = LineOut::Leads(self.signals(p));
            crate::log(&mut self.sent, Sent { port: p, at: now, what: leads });
        }
    }

    /// The card in `slot` (1-7) with its ROS image, the interface its ports sense and their
    /// leads.
    pub fn new(slot: u8, ros: Vec<u8>, sense: u8, leads: Leads) -> Adapter {
        let mut a = Adapter { slot, ros, sense, leads, speed: SPEED, regs: [[0; 0x40]; PORTS], timer_due: [None; PORTS], lines: Default::default(), parity_forced: false, attention: false, sent: Vec::new() };
        for p in 0..PORTS {
            a.reset_port(p);
        }
        a
    }

    /// The line's speed, in bits a second of the card's time ([`SPEEDS`]).
    pub fn set_speed(&mut self, bits_per_second: u32) {
        self.speed = bits_per_second.max(1);
    }

    pub fn speed(&self) -> u32 {
        self.speed
    }

    /// One byte on the line, in ns of the card's time: eight bit times at the line's speed
    /// (the bits the transmitter inserts after five ones are not counted).
    pub fn byte_ns(&self) -> u64 {
        8_000_000_000 / u64::from(self.speed)
    }

    pub fn slot(&self) -> u8 {
        self.slot
    }

    pub fn window(&self) -> std::ops::Range<u32> {
        window(self.slot)
    }

    /// The card asked for attention since the last look.
    pub fn take_attention(&mut self) -> bool {
        std::mem::take(&mut self.attention)
    }

    /// Port `p`'s line has `far` at its other end, or nobody (`None`).
    pub fn set_far(&mut self, p: usize, far: Option<Far>) {
        if self.lines[p].far == far {
            return;
        }
        self.lines[p].far = far;
        if !self.looped(p) {
            self.modem_leads(p);
        }
    }

    /// Port `p`'s leads reach its line: not while the internal loop keeps them to itself.
    pub fn leads_on_line(&self, p: usize) -> bool {
        !self.looped(p)
    }

    /// The signals port `p` holds up to its line: data terminal ready (`+17` bit 7) and request
    /// to send (bit 6).
    pub fn signals(&self, p: usize) -> Far {
        let out = self.regs[p][0x17];
        Far { dtr: out & 0x80 != 0, rts: out & 0x40 != 0, cts_down: false }
    }

    /// When the last of the frames queued for port `p`'s receiver ends (the closing flag after
    /// its last byte), if any are queued.
    pub fn received_by(&self, p: usize) -> Option<Time> {
        let l = &self.lines[p];
        let byte_ns = self.byte_ns();
        let mut at = l.rx_next?;
        for (i, frame) in l.rx_in.iter().enumerate() {
            // the first frame from the byte now due; each next one after an opening flag
            let from = if i == 0 { l.rx_at } else { at = at.after(byte_ns); 0 };
            at = at.after((frame.len() - from) as u64 * byte_ns);
        }
        Some(at)
    }

    /// A frame comes in on port `p`'s line now (`followed`: its transmitter went straight on
    /// into another, so the line is not idle after it) (address, control, information), one byte a
    /// byte time.  The address does not go to storage: the port shows it at `+15` and in `+05`
    /// bit 7; when the port recognises its own (`+1D` bit 1) a frame for another station is
    /// passed over.  The control, the information and the two bytes of the frame check follow
    /// into channel A, and then the frame ends (`+05` = 81).  The receiver takes a frame only if
    /// it is on (`+1D` bit 7) as the bytes come.  A frame of no more than its address is none.
    /// While the transmitter comes back to the receiver (a wrap or the internal loop) the line
    /// is not heard: its frames are lost.
    pub fn from_line(&mut self, p: usize, frame: &[u8], followed: bool, now: Time) {
        if frame.len() < 2 || self.wrapped(p) {
            return;
        }
        let fcs = !crc_x25(frame);
        let byte_ns = self.byte_ns();
        let l = &mut self.lines[p];
        l.rx_in.push_back([frame, &fcs.to_le_bytes()].concat());
        (l.rx_followed, l.idle_due) = (followed, None);
        if l.rx_next.is_none() {
            // after the opening flag
            l.rx_next = Some(now.after(byte_ns));
            l.rx_at = 0;
        }
    }

    /// The line's bytes due by `now` into the receiver, and the ends of their frames.
    fn rx_line(&mut self, p: usize, now: Time, ram: &mut [u8]) {
        let byte_ns = self.byte_ns();
        if self.wrapped(p) {
            // the line's frames still to come in are lost to the wrap
            let l = &mut self.lines[p];
            if l.rx_next.take().is_some() {
                l.rx_in.clear();
                (l.rx_at, l.rx_taken, l.idle_due) = (0, false, None);
            }
            return;
        }
        while let Some(d) = self.lines[p].rx_next.filter(|&d| d <= now) {
            let l = &mut self.lines[p];
            let Some(frame) = l.rx_in.front() else {
                l.rx_next = None;
                break;
            };
            if l.rx_at < frame.len() {
                let b = frame[l.rx_at];
                l.rx_at += 1;
                // the last byte is followed by the closing flag
                l.rx_next = Some(d.after(byte_ns));
                if l.rx_at == 1 {
                    self.rx_address(p, b);
                } else if l.rx_taken {
                    self.rx_byte(p, b, ram);
                }
            } else {
                l.rx_in.pop_front();
                l.rx_at = 0;
                // the next frame after its opening flag
                l.rx_next = (!l.rx_in.is_empty()).then(|| d.after(byte_ns));
                // or, after a frame nothing follows, the line idle: fifteen ones after its flag
                if l.rx_in.is_empty() && !l.rx_followed {
                    l.idle_due = Some(d.after(2 * byte_ns));
                }
                if std::mem::take(&mut l.rx_taken) {
                    // the frame from the line ends well: its address and its end
                    self.lines[p].rx_frame = false;
                    self.regs[p][0x05] |= 0x81;
                }
            }
        }
    }

    /// A frame's address comes in: the frame is taken if the receiver is on and, when the port
    /// recognises its own address (`+1D` bit 1), it is the port's (`+15` as written) or all
    /// stations'.
    fn rx_address(&mut self, p: usize, address: u8) {
        let r = &self.regs[p];
        let on = r[0x1D] & 0x80 != 0;
        let ours = r[0x1D] & 0x02 == 0 || address == r[0x15] || address == 0xFF;
        self.lines[p].rx_taken = on && ours;
        if on && ours {
            self.lines[p].rx_address = Some(address);
            self.regs[p][0x05] |= 0x80;
        }
    }

    fn reset_port(&mut self, p: usize) {
        let keep = self.regs[p][0x15];
        let r = &mut self.regs[p];
        *r = [0; 0x40];
        r[0x15] = keep;
        r[0x3F] = 0x40;
        r[0x1B] = 0x40;
        r[0x2F] = self.sense;
        // the interface sense decides the reset value of +3D and +17
        let wrap_pair = self.sense == SENSE_WRAP_PLUG;
        r[0x3D] = if wrap_pair { 0x08 } else { 0x00 };
        r[0x17] = if wrap_pair { 0x05 } else { 0x01 };
        self.timer_due[p] = None;
        let far = self.lines[p].far;
        self.lines[p] = Line { far, ..Line::default() };
    }

    fn port_reg(&self, addr: u32) -> Result<(usize, usize), NotModelled> {
        let o = addr - self.window().start;
        let r = (o % 0x80) as usize;
        if o >= ROS_AT || r >= 0x40 {
            return Err(NotModelled);
        }
        Ok((((o / 0x80) & 1) as usize, r))
    }

    pub fn read(&mut self, addr: u32, size: Size, now: Time) -> Result<u32, NotModelled> {
        let o = addr - self.window().start;
        let mut v = 0u32;
        for i in 0..size.bytes() {
            let b = if o + i >= ROS_AT {
                let k = o + i - ROS_AT;
                if k & 1 == 1 { self.ros.get((k / 2) as usize).copied().unwrap_or(0xFF) } else { 0xFF }
            } else {
                let (p, r) = self.port_reg(addr + i)?;
                match r {
                    0x15 => self.lines[p].rx_address.unwrap_or(self.regs[p][0x15]),
                    0x0B => match self.timer_due[p] {
                        Some(d) if d > now => ((d.since(now) + TIMER_UNIT_NS - 1) / TIMER_UNIT_NS) as u8,
                        _ => 0,
                    },
                    _ => self.regs[p][r],
                }
            };
            v = v << 8 | u32::from(b);
        }
        Ok(v)
    }

    pub fn write(&mut self, addr: u32, size: Size, value: u32, now: Time) -> Result<(), NotModelled> {
        let o = addr - self.window().start;
        if o >= ROS_AT {
            return Err(NotModelled);
        }
        if self.parity_forced {
            // a write with wrong parity is not done; every port reports it
            for port in &mut self.regs {
                port[0x01] |= 0x2A;
            }
            return Ok(());
        }
        let n = size.bytes();
        for i in 0..n {
            let (p, r) = self.port_reg(addr + i)?;
            let b = (value >> (8 * (n - 1 - i))) as u8;
            match r {
                _ if W1C.contains(&r) => {
                    self.regs[p][r] &= !b;
                    // the line's idle is shown again while it lasts (the program drops it to wait
                    // for the far end to stop)
                    let l = &self.lines[p];
                    if r == 0x05 && b & 0x20 != 0 && l.rx_in.is_empty() && !l.rx_followed && !self.looped(p) && !self.wrapped(p) {
                        self.lines[p].idle_due = Some(now.after(2 * self.byte_ns()));
                    }
                }
                0x11 if b & 0x80 != 0 => {
                    let was = self.regs[p][0x17];
                    self.reset_port(p);
                    self.regs[p][0x11] = b;
                    self.put_leads(p, was, now);
                }
                0x11 => {
                    self.regs[p][0x11] = b;
                    if b & 1 != 0 {
                        self.regs[p][0x01] |= 0x05;
                        self.attention = true;
                    }
                }
                0x3B => {
                    self.regs[p][r] = b;
                    // bit 7 starts a transmission; behind a block that has ended, any value goes on with the next
                    if b & 0xB0 != 0 || self.lines[p].tx_more {
                        let first = now.after(self.tx_byte_ns(p));
                        let l = &mut self.lines[p];
                        l.tx_next = Some(first);
                        l.tx_last = b & 0x10 != 0;
                        l.tx_chain = b & 0x20 != 0;
                        l.tx_more = false;
                        l.underrun_due = None;
                    }
                }
                0x17 => {
                    let was = self.regs[p][0x17];
                    self.regs[p][0x17] = b;
                    self.put_leads(p, was, now);
                    if self.looped(p) {
                        self.loop_leads(p, was, now);
                        continue;
                    }
                    match self.leads {
                        Leads::Wrap if was & 0x80 != 0 && b & 0x80 == 0 => self.wrap_strobe(p, b),
                        Leads::Modem { .. } => self.modem_leads(p),
                        _ => {}
                    }
                }
                0x0B => {
                    self.regs[p][r] = b;
                    self.timer_due[p] = (b != 0).then(|| now.after(u64::from(b) * TIMER_UNIT_NS));
                }
                0x1E => {
                    let was = self.looped(p);
                    self.regs[p][r] = b;
                    if was && !self.looped(p) {
                        self.lines[p].lead_due = None;
                        if let Leads::Modem { .. } = self.leads {
                            self.modem_leads(p);
                        }
                    }
                }
                _ => self.regs[p][r] = b,
            }
        }
        Ok(())
    }

    /// The card's internal loop is on (the byte at `+1E`, bits 0-1).
    fn looped(&self, p: usize) -> bool {
        self.regs[p][0x1E] & 0x03 != 0
    }

    /// The transmitter comes back to the receiver: a wrap by `+17` bit 3, or the internal loop.
    fn wrapped(&self, p: usize) -> bool {
        self.regs[p][0x17] & 0x08 != 0 || self.looped(p)
    }

    /// One byte of port `p`'s transmitter: the line's speed, or the loop's own clock.
    fn tx_byte_ns(&self, p: usize) -> u64 {
        if self.wrapped(p) {
            LOOP_BYTE_NS
        } else {
            self.byte_ns()
        }
    }

    /// The internal loop's leads: `+09` bit 7 is `+17` bit 7, bit 6 bit 6; `+17` bit 0 is the
    /// third lead.  Their changes reach `+07` [`LOOP_LEAD_NS`] later.
    fn loop_leads(&mut self, p: usize, was_out: u8, now: Time) {
        let out = self.regs[p][0x17];
        let (pending, from) = match self.lines[p].lead_due {
            Some((_, c, i)) => (c, i),
            None => (0, self.regs[p][0x09]),
        };
        let i9 = (from & 0x3F) | (out & 0xC0);
        let mut changed = 0;
        if (from ^ i9) & 0x80 != 0 {
            changed |= if i9 & 0x80 != 0 { 0x80 } else { 0x40 };
        }
        if (from ^ i9) & 0x40 != 0 {
            changed |= if i9 & 0x40 != 0 { 0x20 } else { 0x10 };
        }
        if (was_out ^ out) & 0x01 != 0 {
            changed |= if out & 0x01 != 0 { 0x08 } else { 0x04 };
        }
        if changed | pending != 0 {
            self.lines[p].lead_due = Some((now.after(LOOP_LEAD_NS), changed | pending, i9));
        }
    }

    /// The wrap plug's wiring: output bit 4 to input 3, 2 to 5, 0 and 6 to 7, 6 and 2; `+07`
    /// takes input 7 and 6 high or low.
    fn wrap_strobe(&mut self, p: usize, out: u8) {
        let i9 = (if out & 0x10 != 0 { 0x08 } else { 0 }) | (if out & 0x04 != 0 { 0x20 } else { 0 }) | (if out & 0x41 != 0 { 0xC4 } else { 0 });
        let i7 = (if i9 & 0x80 != 0 { 0x80 } else { 0x40 }) | (if i9 & 0x40 != 0 { 0x20 } else { 0x10 });
        self.regs[p][0x09] = i9;
        self.regs[p][0x07] = (self.regs[p][0x07] & 0x0F) | i7;
    }

    /// The modem's leads: data set ready following data terminal ready, clear to send following
    /// request to send (unless the modem or the far end withholds it), carrier while the far end
    /// requests to send.
    fn modem_leads(&mut self, p: usize) {
        let Leads::Modem { carrier, clear_to_send } = self.leads else { return };
        let far = self.lines[p].far;
        let carrier = carrier || far.is_some_and(|f| f.rts);
        let clear_to_send = clear_to_send && !far.is_some_and(|f| f.cts_down);
        let out = self.regs[p][0x17];
        let was = self.regs[p][0x09];
        let i9 = (out & 0x80) | (if clear_to_send && out & 0x40 != 0 { 0x40 } else { 0 }) | (if carrier { 0x10 } else { 0 });
        self.regs[p][0x09] = i9;
        let mut changed = 0;
        if (was ^ i9) & 0x80 != 0 {
            changed |= if i9 & 0x80 != 0 { 0x80 } else { 0x40 };
        }
        if (was ^ i9) & 0x40 != 0 {
            changed |= if i9 & 0x40 != 0 { 0x20 } else { 0x10 };
        }
        self.regs[p][0x07] |= changed;
        // the carrier's fall: the line is idle
        if was & 0x10 != 0 && i9 & 0x10 == 0 {
            self.regs[p][0x05] |= 0x20;
        }
    }

    fn rx_byte(&mut self, p: usize, b: u8, ram: &mut [u8]) {
        let r = &mut self.regs[p];
        if r[0x1D] & 0x80 == 0 {
            return;
        }
        self.lines[p].rx_frame = true;
        let c = get16(r, 0x28);
        if c == 0 {
            r[0x05] |= 0x40;
            return;
        }
        let a = get24(r, 0x37);
        if let Some(x) = ram.get_mut(a as usize) {
            *x = b;
        }
        set24(r, 0x37, a + 1);
        set16(r, 0x28, c - 1);
        if c == 1 {
            r[0x01] |= 0x80;
        }
    }

    fn rx_end(&mut self, p: usize) {
        if !self.lines[p].rx_frame {
            return;
        }
        self.lines[p].rx_frame = false;
        let r = &mut self.regs[p];
        // the frame-end code by the framing +1F selects: SDLC (bit 6) or the other
        r[0x05] |= if r[0x1F] & 0x40 != 0 { 0x01 | if r[0x1D] & 0x20 != 0 { 0x80 } else { 0 } } else { 0x0A };
    }

    pub fn next_event(&self) -> Option<Time> {
        // asked before every instruction of the card's processor: no allocation
        let lines = self.lines.iter().flat_map(|l| [l.tx_next, l.end_due, l.underrun_due, l.lead_due.map(|d| d.0), l.rx_next, l.idle_due]);
        self.timer_due.iter().copied().chain(lines).flatten().min()
    }

    pub fn advance(&mut self, now: Time, ram: &mut [u8]) {
        for p in 0..PORTS {
            let byte_ns = self.tx_byte_ns(p);
            while let Some(d) = self.lines[p].tx_next.filter(|&d| d <= now) {
                let c = get16(&self.regs[p], 0x30);
                let a = get24(&self.regs[p], 0x33);
                if c == 0 {
                    self.lines[p].tx_next = None;
                    break;
                }
                let b = ram.get(a as usize).copied().unwrap_or(0);
                set24(&mut self.regs[p], 0x33, a + 1);
                set16(&mut self.regs[p], 0x30, c - 1);
                if self.wrapped(p) {
                    self.rx_byte(p, b, ram);
                } else {
                    self.lines[p].tx_frame.push(b);
                }
                let l = &mut self.lines[p];
                if c == 1 {
                    l.tx_next = None;
                    if l.tx_last {
                        l.end_due = Some(d.after(2 * byte_ns));
                    } else if l.tx_chain {
                        l.tx_more = true;
                        let frame = std::mem::take(&mut l.tx_frame);
                        self.regs[p][0x01] |= 0x40;
                        if !frame.is_empty() {
                            self.put_frame(p, d, frame, true);
                        }
                    } else {
                        l.tx_more = true;
                        self.regs[p][0x01] |= 0x40;
                        l.underrun_due = Some(d.after(2 * byte_ns));
                    }
                } else {
                    l.tx_next = Some(d.after(byte_ns));
                }
            }
            if let Some(d) = self.lines[p].end_due.filter(|&d| d <= now) {
                self.lines[p].end_due = None;
                // SDLC framing (+1F bit 1 clear) reports the frame's end in +03 bit 0
                if self.regs[p][0x1F] & 0x02 == 0 {
                    self.regs[p][0x03] |= 0x01;
                }
                let frame = std::mem::take(&mut self.lines[p].tx_frame);
                if !frame.is_empty() {
                    self.put_frame(p, d, frame, false);
                }
                if self.wrapped(p) {
                    self.rx_end(p);
                }
            }
            if self.lines[p].underrun_due.is_some_and(|d| d <= now) {
                // the frame is aborted: none of it reaches the line, and nothing goes on with it
                let l = &mut self.lines[p];
                (l.underrun_due, l.tx_more) = (None, false);
                l.tx_frame.clear();
                self.regs[p][0x03] |= 0x48;
                if self.lines[p].rx_frame && self.wrapped(p) {
                    self.lines[p].rx_frame = false;
                    self.regs[p][0x05] |= 0x20;
                }
            }
            if let Some((d, changed, i9)) = self.lines[p].lead_due {
                if d <= now {
                    self.lines[p].lead_due = None;
                    self.regs[p][0x09] = i9;
                    self.regs[p][0x07] |= changed;
                }
            }
            self.rx_line(p, now, ram);
            if self.lines[p].idle_due.is_some_and(|d| d <= now) {
                self.lines[p].idle_due = None;
                self.regs[p][0x05] |= 0x20;
            }
            if self.timer_due[p].is_some_and(|d| d <= now) {
                self.timer_due[p] = None;
                self.regs[p][0x07] |= if self.regs[p][0x0F] & 2 != 0 { 3 } else { 1 };
            }
        }
    }

    /// The highest source pending on a port, and its vector offset.
    fn pending(&self) -> Option<(usize, u8)> {
        (0..PORTS).find_map(|p| {
            let r = &self.regs[p];
            let leads = r[0x07] & r[0x27];
            let s01 = r[0x01] & r[0x21];
            let offset = if leads & 0xFC != 0 {
                1
            } else if leads & 0x03 != 0 {
                2
            } else if r[0x05] & r[0x25] != 0 {
                3
            } else if s01 & 0x80 != 0 {
                6
            } else if s01 & 0x40 != 0 {
                5
            } else if r[0x03] & r[0x23] != 0 {
                4
            } else if s01 & 0x3F != 0 {
                7
            } else {
                return None;
            };
            Some((p, offset))
        })
    }

    pub fn requesting(&self) -> bool {
        self.pending().is_some()
    }

    /// The vector for an acknowledge at [`LEVEL`].
    pub fn vector(&self) -> Option<u8> {
        self.pending().map(|(p, t)| self.regs[p][0x3F].wrapping_add(t))
    }
}

impl solstice_formats::state::State for Adapter {
    /// Everything but the log of frames sent.
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&(self.slot, self.ros.clone(), self.sense, self.parity_forced, self.attention));
        w.put(&match self.leads {
            Leads::Wrap => (0u8, false, false),
            Leads::Modem { carrier, clear_to_send } => (1u8, carrier, clear_to_send),
        });
        w.put(&self.speed);
        w.put(&self.regs);
        w.put(&self.timer_due);
        for l in &self.lines {
            w.put(&(l.tx_chain, l.tx_more));
            w.put(&(l.tx_next, l.tx_last, l.underrun_due, l.end_due, l.rx_frame, l.tx_frame.clone()));
            w.put(&l.lead_due);
            w.put(&(l.rx_in.iter().cloned().collect::<Vec<Vec<u8>>>(), l.rx_at, l.rx_next));
            w.put(&l.far.map(|f| (f.dtr, f.rts, f.cts_down)));
            w.put(&(l.rx_taken, l.rx_address));
            w.put(&(l.rx_followed, l.idle_due));
        }
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let (slot, ros, sense, parity_forced, attention) = r.get()?;
        let (kind, carrier, clear_to_send): (u8, bool, bool) = r.get()?;
        let leads = if kind == 0 { Leads::Wrap } else { Leads::Modem { carrier, clear_to_send } };
        let speed = r.get()?;
        let regs = r.get()?;
        let timer_due = r.get()?;
        let mut lines: [Line; PORTS] = Default::default();
        for l in lines.iter_mut() {
            (l.tx_chain, l.tx_more) = r.get()?;
            (l.tx_next, l.tx_last, l.underrun_due, l.end_due, l.rx_frame, l.tx_frame) = r.get()?;
            l.lead_due = r.get()?;
            let (rx_in, rx_at, rx_next): (Vec<Vec<u8>>, usize, Option<Time>) = r.get()?;
            (l.rx_in, l.rx_at, l.rx_next) = (rx_in.into(), rx_at, rx_next);
            l.far = r.get::<Option<(bool, bool, bool)>>()?.map(|(dtr, rts, cts_down)| Far { dtr, rts, cts_down });
            (l.rx_taken, l.rx_address) = r.get()?;
            (l.rx_followed, l.idle_due) = r.get()?;
        }
        Ok(Adapter { slot, ros, sense, leads, speed, regs, timer_due, lines, parity_forced, attention, sent: Vec::new() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> (Adapter, u32) {
        let a = Adapter::new(2, vec![0, 0, 0, 2, 0, 0, 0, 0, 0x34], 0x2B, Leads::Wrap);
        let w = a.window().start;
        (a, w)
    }

    #[test]
    fn a_reset_port_reads_its_reset_values_and_the_ros_reads_on_odd_bytes() {
        let (mut a, w) = card();
        assert_eq!(w, 0x60_8000);
        let t = Time::ZERO;
        a.write(w + 0x11, Size::Byte, 0x80, t).unwrap();
        for (r, v) in [(0x1B, 0x40), (0x1D, 0), (0x3F, 0x40), (0x3D, 0x08), (0x17, 0x05), (0x2F, 0x2B), (0x01, 0)] {
            assert_eq!(a.read(w + r, Size::Byte, t), Ok(v), "+{r:02x}");
        }
        assert_eq!(a.read(w + 0x4011, Size::Byte, t), Ok(0x34));
        assert_eq!(a.read(w + 0x4010, Size::Word, t), Ok(0xFF34));
        assert_eq!(a.read(w + 0x40, Size::Byte, t), Err(NotModelled));
    }

    #[test]
    fn the_timer_counts_down_and_interrupts() {
        let (mut a, w) = card();
        let t = Time::ZERO;
        a.write(w + 0x27, Size::Byte, 0x03, t).unwrap();
        a.write(w + 0x0B, Size::Byte, 3, t).unwrap();
        assert_eq!(a.read(w + 0x0B, Size::Byte, t.after(TIMER_UNIT_NS)), Ok(2));
        a.advance(t.after(3 * TIMER_UNIT_NS), &mut []);
        assert_eq!(a.read(w + 0x07, Size::Byte, t), Ok(1));
        assert_eq!(a.vector(), Some(0x42));
    }

    #[test]
    fn a_frame_takes_eight_bit_times_a_byte_at_the_line_s_speed() {
        let (mut a, w) = card();
        assert_eq!((a.speed(), a.byte_ns()), (SPEED, 833_333));
        a.set_speed(2400);
        let mut ram = vec![0u8; 0x200];
        let t = Time::ZERO;
        a.write(w + 0x30, Size::Word, 3, t).unwrap();
        a.write(w + 0x34, Size::Word, 0x0100, t).unwrap();
        a.write(w + 0x3B, Size::Byte, 0x90, t).unwrap();
        // three bytes, then two byte times to the frame's end
        a.advance(t.after(5 * 3_333_333 - 1), &mut ram);
        assert!(a.sent.is_empty(), "not yet ended");
        a.advance(t.after(5 * 3_333_333), &mut ram);
        assert_eq!(a.sent, vec![Sent { port: 0, at: t.after(5 * 3_333_333), what: LineOut::Frame { address: 0, bytes: vec![0, 0, 0], followed: false } }]);
    }

    /// The line gets the port's lead changes as they are written and its frames as they end, each
    /// at its moment in the card's time.
    #[test]
    fn the_line_gets_leads_and_frames_in_the_card_s_order_and_time() {
        let mut a = Adapter::new(2, vec![], SENSE_EIA232, Leads::Modem { carrier: false, clear_to_send: true });
        let w = a.window().start;
        let mut ram = vec![0u8; 0x200];
        let t = Time::ZERO;
        a.write(w + 0x13, Size::Byte, 0xC1, t).unwrap();
        a.write(w + 0x17, Size::Byte, 0xC0, t).unwrap();
        a.write(w + 0x30, Size::Word, 2, t).unwrap();
        a.write(w + 0x34, Size::Word, 0x0100, t).unwrap();
        a.write(w + 0x3B, Size::Byte, 0x90, t).unwrap();
        let b = a.byte_ns();
        // two bytes, two byte times to the end
        let end = t.after(4 * b);
        a.advance(end, &mut ram);
        // request to send drops a byte time after the end, written with another bit
        a.write(w + 0x17, Size::Byte, 0x81, end.after(b)).unwrap();
        // a write that leaves DTR and RTS as they are is no change
        a.write(w + 0x17, Size::Byte, 0x80, end.after(2 * b)).unwrap();
        let up = Far { dtr: true, rts: true, cts_down: false };
        let down = Far { dtr: true, rts: false, cts_down: false };
        assert_eq!(
            a.take_sent(),
            vec![
                Sent { port: 0, at: t, what: LineOut::Leads(up) },
                Sent { port: 0, at: end, what: LineOut::Frame { address: 0xC1, bytes: vec![0, 0], followed: false } },
                Sent { port: 0, at: end.after(b), what: LineOut::Leads(down) },
            ]
        );
        // a reset drops them
        a.write(w + 0x11, Size::Byte, 0x80, end.after(3 * b)).unwrap();
        assert_eq!(a.take_sent(), vec![Sent { port: 0, at: end.after(3 * b), what: LineOut::Leads(Far::default()) }]);
    }

    /// Frames from the line come in one after another, each after an opening flag, its bytes and
    /// its frame check, and end a byte time after their last byte.
    #[test]
    fn frames_from_the_line_end_when_their_bytes_are_in() {
        let (mut a, _) = card();
        let b = a.byte_ns();
        let t = Time::ZERO;
        assert_eq!(a.received_by(0), None);
        // a, c, one byte: with the frame check, five bytes after the flag
        a.from_line(0, &[0xC1, 0x10, 7], false, t);
        assert_eq!(a.received_by(0), Some(t.after(6 * b)));
        a.from_line(0, &[0xC1, 0x11], false, t.after(b));
        assert_eq!(a.received_by(0), Some(t.after(11 * b)), "behind the first");
        a.advance(t.after(3 * b), &mut [0u8; 0x10]);
        assert_eq!(a.received_by(0), Some(t.after(11 * b)), "the same as it comes");
        a.advance(t.after(11 * b), &mut [0u8; 0x10]);
        assert_eq!(a.received_by(0), None);
    }

    /// With the carrier held up (a full-duplex line) the line's idle is what tells the program the
    /// far end has stopped: fifteen ones after a frame nothing follows, shown again while it lasts.
    #[test]
    fn the_line_goes_idle_after_a_frame_nothing_follows() {
        let mut a = Adapter::new(2, vec![], SENSE_EIA232, Leads::Modem { carrier: false, clear_to_send: true });
        let w = a.window().start;
        let mut ram = vec![0u8; 0x100];
        let b = a.byte_ns();
        let t = Time::ZERO;
        a.set_far(0, Some(Far { dtr: true, rts: true, cts_down: false }));
        let idle = |a: &mut Adapter, at: Time| a.read(w + 0x05, Size::Byte, at).map(|v| v & 0x20);
        // followed: no idle after it, even long after
        a.from_line(0, &[0xC1, 0x10], true, t);
        a.advance(t.after(100 * b), &mut ram);
        assert_eq!(idle(&mut a, t), Ok(0), "a frame followed by another");
        // the next, followed by nothing: idle two byte times after its end
        a.from_line(0, &[0xC1, 0x12], false, t.after(100 * b));
        let end = a.received_by(0).unwrap();
        a.advance(end.after(2 * b - 1), &mut ram);
        assert_eq!(idle(&mut a, t), Ok(0));
        a.advance(end.after(2 * b), &mut ram);
        assert_eq!(idle(&mut a, t), Ok(0x20), "fifteen ones after the flag");
        // dropped by the program while the line stays idle: shown again
        let then = end.after(10 * b);
        a.write(w + 0x05, Size::Byte, 0x20, then).unwrap();
        assert_eq!(idle(&mut a, then), Ok(0));
        a.advance(then.after(2 * b), &mut ram);
        assert_eq!(idle(&mut a, then), Ok(0x20), "still idle");
        assert!(a.next_event().is_none());
    }

    /// IBM's start-up test on a cable (its step 3): the third lead's fall and rise, then DTR and
    /// RTS out and back, each change reaching `+07` after the `+07 = FF` that follows the write.
    #[test]
    fn on_a_cable_the_internal_loop_echoes_the_leads_late() {
        let mut a = Adapter::new(2, vec![], SENSE_EIA232, Leads::Modem { carrier: true, clear_to_send: true });
        let w = a.window().start;
        let mut t = Time::ZERO;
        let wr = |a: &mut Adapter, r: u32, s: Size, v: u32, t: Time| a.write(w + r, s, v, t).unwrap();
        wr(&mut a, 0x11, Size::Byte, 0x80, t);
        assert_eq!((a.read(w + 0x3D, Size::Byte, t), a.read(w + 0x17, Size::Byte, t), a.read(w + 0x2F, Size::Byte, t)), (Ok(0), Ok(1), Ok(u32::from(SENSE_EIA232))), "a cable's reset values");
        wr(&mut a, 0x1E, Size::Word, 0x0320, t);
        for v in [0x01, 0x00, 0x01] {
            wr(&mut a, 0x17, Size::Byte, v, t);
        }
        wr(&mut a, 0x27, Size::Byte, 0x0D, t);
        t = t.after(LOOP_LEAD_NS);
        a.advance(t, &mut []);
        assert_eq!(a.read(w + 0x07, Size::Byte, t), Ok(0x0C), "the third lead fell and rose");
        assert_eq!(a.vector(), Some(0x41));
        wr(&mut a, 0x07, Size::Byte, 0xFF, t);
        wr(&mut a, 0x1E, Size::Word, 0x3340, t);
        for (out, change) in [(0x80, 0x80), (0x00, 0x40), (0x40, 0x20), (0x00, 0x10)] {
            wr(&mut a, 0x17, Size::Byte, out, t);
            wr(&mut a, 0x07, Size::Byte, 0xFF, t);
            assert_eq!(a.read(w + 0x07, Size::Byte, t), Ok(0), "not yet through the loop");
            t = t.after(LOOP_LEAD_NS);
            a.advance(t, &mut []);
            // (the first write also drops the third lead: the test's enables leave its bits out)
            assert_eq!(a.read(w + 0x07, Size::Byte, t).map(|v| v & 0xF0), Ok(change), "+17 = {out:02x}");
            wr(&mut a, 0x07, Size::Byte, 0xFF, t);
        }
        // a reset drops a change on its way
        wr(&mut a, 0x17, Size::Byte, 0x80, t);
        wr(&mut a, 0x11, Size::Byte, 0x80, t);
        a.advance(t.after(LOOP_LEAD_NS), &mut []);
        assert_eq!(a.read(w + 0x07, Size::Byte, t), Ok(0));
    }

    /// In the loop a frame comes back on channel A at the loop's own clock, and nothing goes to
    /// the line.
    #[test]
    fn a_looped_frame_comes_back_and_is_not_sent() {
        let mut a = Adapter::new(2, vec![], SENSE_EIA232, Leads::Modem { carrier: true, clear_to_send: true });
        let w = a.window().start;
        let mut ram = vec![0u8; 0x300];
        ram[0x100..0x107].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7]);
        let t = Time::ZERO;
        let wr = |a: &mut Adapter, r: u32, s: Size, v: u32| a.write(w + r, s, v, t).unwrap();
        wr(&mut a, 0x1E, Size::Word, 0x3340);
        wr(&mut a, 0x17, Size::Byte, 0xC0);
        wr(&mut a, 0x1D, Size::Byte, 0xB0);
        wr(&mut a, 0x30, Size::Word, 7);
        wr(&mut a, 0x34, Size::Word, 0x0100);
        wr(&mut a, 0x28, Size::Word, 0x0E);
        wr(&mut a, 0x38, Size::Word, 0x0200);
        wr(&mut a, 0x3B, Size::Byte, 0x90);
        // the far end polls meanwhile: the loop does not hear it, and keeps the leads to itself
        a.from_line(0, &[0xC1, 0x93], false, t);
        assert_eq!((a.received_by(0), a.leads_on_line(0)), (None, false));
        a.advance(t.after(9 * LOOP_BYTE_NS), &mut ram);
        assert_eq!(&ram[0x200..0x207], &[1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(ram[0x207], 0, "nothing of the line's frame behind it");
        assert_eq!((a.read(w + 0x03, Size::Byte, t), a.read(w + 0x05, Size::Byte, t)), (Ok(1), Ok(0x81)));
        assert!(a.sent.is_empty());
    }

    /// A block that ends with nothing to go on with underruns: the frame is aborted, none of it
    /// reaches the line, and the next frame goes out alone.
    #[test]
    fn an_underrun_aborts_the_frame() {
        let mut a = Adapter::new(2, vec![], SENSE_EIA232, Leads::Modem { carrier: true, clear_to_send: true });
        let w = a.window().start;
        let mut ram = vec![0u8; 0x200];
        ram[0x100..0x104].copy_from_slice(&[0xC1, 0x10, 0xC1, 0x93]);
        let b = a.byte_ns();
        let t = Time::ZERO;
        let wr = |a: &mut Adapter, r: u32, s: Size, v: u32, at: Time| a.write(w + r, s, v, at).unwrap();
        wr(&mut a, 0x17, Size::Byte, 0xC0, t);
        a.take_sent();
        // two bytes, not the frame's last block, and no next block in time
        wr(&mut a, 0x30, Size::Word, 2, t);
        wr(&mut a, 0x34, Size::Word, 0x0100, t);
        wr(&mut a, 0x3B, Size::Byte, 0x80, t);
        a.advance(t.after(5 * b), &mut ram);
        assert_eq!(a.read(w + 0x03, Size::Byte, t), Ok(0x48), "underrun");
        // a write that would have gone on with the block starts nothing
        wr(&mut a, 0x3B, Size::Byte, 0, t.after(5 * b));
        a.advance(t.after(20 * b), &mut ram);
        assert!(a.take_sent().is_empty());
        // the next frame, whole
        let u = t.after(20 * b);
        wr(&mut a, 0x30, Size::Word, 2, u);
        wr(&mut a, 0x34, Size::Word, 0x0102, u);
        wr(&mut a, 0x3B, Size::Byte, 0x90, u);
        a.advance(u.after(4 * b), &mut ram);
        assert_eq!(a.take_sent(), vec![Sent { port: 0, at: u.after(4 * b), what: LineOut::Frame { address: 0, bytes: vec![0xC1, 0x93], followed: false } }]);
    }

    #[test]
    fn the_wrap_loops_both_channels_and_the_leads() {
        let (mut a, w) = card();
        let mut ram = vec![0u8; 0x1000];
        ram[0x100..0x105].copy_from_slice(&[1, 2, 3, 4, 5]);
        let t = Time::ZERO;
        let wr = |a: &mut Adapter, r: u32, s: Size, v: u32| a.write(w + r, s, v, t).unwrap();
        wr(&mut a, 0x17, Size::Byte, 0x08);
        wr(&mut a, 0x1D, Size::Byte, 0xB0);
        wr(&mut a, 0x1E, Size::Word, 0x3040);
        wr(&mut a, 0x30, Size::Word, 5);
        wr(&mut a, 0x33, Size::Byte, 0);
        wr(&mut a, 0x34, Size::Word, 0x0100);
        wr(&mut a, 0x28, Size::Word, 5);
        wr(&mut a, 0x37, Size::Byte, 0);
        wr(&mut a, 0x38, Size::Word, 0x0200);
        wr(&mut a, 0x3B, Size::Byte, 0x90);
        a.advance(t.after(20 * a.byte_ns()), &mut ram);
        assert_eq!(&ram[0x200..0x205], &[1, 2, 3, 4, 5]);
        assert_eq!((a.read(w + 0x03, Size::Byte, t), a.read(w + 0x05, Size::Byte, t)), (Ok(1), Ok(0x81)));
        // the leads: out 1A latched -> in 08
        wr(&mut a, 0x17, Size::Byte, 0x9A);
        wr(&mut a, 0x17, Size::Byte, 0x1A);
        assert_eq!(a.read(w + 0x09, Size::Byte, t).map(|v| v & 0xFC), Ok(0x08));
        // attention to the board
        wr(&mut a, 0x11, Size::Byte, 0x01);
        assert!(a.take_attention());
        // a write with forced wrong parity is reported on every port
        a.parity_forced = true;
        wr(&mut a, 0x2A8A, Size::Word, 0);
        assert_eq!((a.read(w + 0x01, Size::Byte, t), a.read(w + 0x81, Size::Byte, t)), (Ok(0xAF), Ok(0x2A)), "channel A ran out, attention, and the parity report");
    }

    #[test]
    fn a_frame_from_the_line_comes_into_channel_a_at_the_line_s_speed() {
        let mut a = Adapter::new(2, vec![], SENSE_EIA232, Leads::Modem { carrier: false, clear_to_send: true });
        let w = a.window().start;
        let mut ram = vec![0u8; 0x300];
        let t = Time::ZERO;
        let wr = |a: &mut Adapter, r: u32, s: Size, v: u32| a.write(w + r, s, v, t).unwrap();
        wr(&mut a, 0x1E, Size::Word, 0x3020);
        wr(&mut a, 0x17, Size::Byte, 0x80);
        wr(&mut a, 0x07, Size::Byte, 0xFF);
        assert_eq!((a.read(w + 0x09, Size::Byte, t), a.signals(0)), (Ok(0x80), Far { dtr: true, rts: false, cts_down: false }));
        // the far end requests to send: the modem's carrier
        a.set_far(0, Some(Far { dtr: true, rts: true, cts_down: false }));
        assert_eq!(a.read(w + 0x09, Size::Byte, t), Ok(0x90));
        wr(&mut a, 0x15, Size::Byte, 0xC1);
        wr(&mut a, 0x1D, Size::Byte, 0xB0);
        wr(&mut a, 0x28, Size::Word, 0x0E6A);
        wr(&mut a, 0x38, Size::Word, 0x0200);
        a.from_line(0, &[0xC2, 0x73], false, t);
        let byte = a.byte_ns();
        a.advance(t.after(byte), &mut ram);
        assert_eq!((a.read(w + 0x05, Size::Byte, t), a.read(w + 0x15, Size::Byte, t), ram[0x200]), (Ok(0x80), Ok(0xC2), 0), "the address is shown, not stored");
        wr(&mut a, 0x05, Size::Byte, 0x80);
        a.advance(t.after(4 * byte), &mut ram);
        assert_eq!((&ram[0x200..0x203], a.read(w + 0x05, Size::Byte, t)), (&[0x73, !crc_x25(&[0xC2, 0x73]) as u8, (!crc_x25(&[0xC2, 0x73]) >> 8) as u8][..], Ok(0)), "the control and the frame check, then the closing flag");
        a.advance(t.after(5 * byte), &mut ram);
        assert_eq!((a.read(w + 0x05, Size::Byte, t), a.read(w + 0x28, Size::Word, t)), (Ok(0x81), Ok(0x0E67)));
        // recognising its own address, the port passes over a frame for another station
        wr(&mut a, 0x05, Size::Byte, 0xFF);
        wr(&mut a, 0x1D, Size::Byte, 0xB2);
        a.from_line(0, &[0xC2, 0x11], false, t.after(5 * byte));
        a.from_line(0, &[0xFF, 0x11], false, t.after(5 * byte));
        a.advance(t.after(20 * byte), &mut ram);
        // (and nothing follows the last: the line idle after it)
        assert_eq!((a.read(w + 0x05, Size::Byte, t), a.read(w + 0x28, Size::Word, t), ram[0x203]), (Ok(0xA1), Ok(0x0E64), 0x11));
        // with the receiver off nothing comes in
        wr(&mut a, 0x05, Size::Byte, 0xFF);
        wr(&mut a, 0x1D, Size::Byte, 0x30);
        a.from_line(0, &[0xC1, 0x11], false, t.after(20 * byte));
        a.advance(t.after(40 * byte), &mut ram);
        assert_eq!((a.read(w + 0x05, Size::Byte, t), a.read(w + 0x28, Size::Word, t)), (Ok(0x20), Ok(0x0E64)), "only the line's idle");
        // the far end stops requesting to send: no carrier, and the line is idle
        a.set_far(0, None);
        assert_eq!((a.read(w + 0x09, Size::Byte, t), a.read(w + 0x05, Size::Byte, t)), (Ok(0x80), Ok(0x20)));
    }
}
