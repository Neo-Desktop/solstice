//! The processor: registers, the instruction step, interrupts.

use crate::sfr::*;

/// One of the four ports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Port {
    P0,
    P1,
    P2,
    P3,
}

impl Port {
    fn of(addr: u8) -> Option<Port> {
        match addr {
            P0 => Some(Port::P0),
            P1 => Some(Port::P1),
            P2 => Some(Port::P2),
            P3 => Some(Port::P3),
            _ => None,
        }
    }
}

/// A character on the serial line: eight data bits and, in the nine-bit modes, the ninth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Char {
    pub data: u8,
    pub ninth: bool,
}

/// The board refused an access: nothing answers there.  The board keeps what it knows of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unanswered;

/// What the chip sees of its board.
pub trait Ports {
    /// A byte of program memory.
    fn code(&mut self, addr: u16) -> Result<u8, Unanswered>;
    /// `MOVX` read; the `@Ri` forms put the latch of port 2 on the high byte.
    fn read_data(&mut self, addr: u16) -> Result<u8, Unanswered>;
    fn write_data(&mut self, addr: u16, value: u8) -> Result<(), Unanswered>;
    /// The levels of a port's pins with the chip's latch at `latch`: what an instruction that
    /// reads the port sees.  On a quasi-bidirectional pin either side pulls it low (`latch &`
    /// what the board drives); a pin the board drives push-pull reads the board's level.
    fn pins(&mut self, port: Port, latch: u8) -> u8;
    /// A port's latch was written (also with the value it held).
    fn latch_written(&mut self, port: Port, value: u8);
    /// The serial port has shifted a character out.
    fn serial_out(&mut self, ch: Char);
}

/// Why the chip cannot go on.  The program counter is left at the instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// Opcode A5, which the MCS-51 does not define.
    Undefined { pc: u16 },
    /// A special function register the 8051 does not have.
    NoRegister { pc: u16, addr: u8, write: bool },
    /// An indirect access (or the stack) at 0x80 or above: the 8031 and 8051 have 128 bytes.
    NoRam { pc: u16, addr: u8, write: bool },
    /// The board did not answer an access to program or external data memory.
    External { pc: u16, addr: u16, write: bool, code: bool },
}

/// The chip's state of operation (`PCON` bits 0 and 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Running,
    /// The processor stands; the timers, the serial port and the interrupts run.  An enabled
    /// interrupt ends it.
    Idle,
    /// Everything stands until a reset.
    PowerDown,
}

/// A character being shifted in or out: what it is and the bit times left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shift {
    pub ch: Char,
    pub bits: u32,
}

/// The interrupt sources in their order of polling within a level: (vector, enable bit).
pub(crate) const SOURCES: [(u16, u8); 5] = [(0x03, 0x01), (0x0B, 0x02), (0x13, 0x04), (0x1B, 0x08), (0x23, 0x10)];

/// The two levels in service, as bits.
pub(crate) const LOW: u8 = 1;
pub(crate) const HIGH: u8 = 2;

/// PSW bits.
const CY: u8 = 0x80;
const AC: u8 = 0x40;
const OV: u8 = 0x04;

/// Machine cycles by opcode (Intel's table).
const fn cycles_of(op: u8) -> u8 {
    match op {
        0x84 | 0xA4 => 4,
        _ if op & 0x1F == 0x01 || op & 0x1F == 0x11 => 2,
        0x02 | 0x12 | 0x10 | 0x20 | 0x30 | 0x22 | 0x32 | 0x40 | 0x50 | 0x60 | 0x70 | 0x43 | 0x53 | 0x63 | 0x72 | 0x73 | 0x75 | 0x80 | 0x82 | 0x83 | 0x85..=0x8F | 0x90 | 0x92 | 0x93 | 0xA0 | 0xA3 | 0xA6..=0xAF | 0xB0 | 0xB4..=0xBF | 0xC0 | 0xD0 | 0xD5 | 0xD8..=0xDF | 0xE0 | 0xE2 | 0xE3 | 0xF0 | 0xF2 | 0xF3 => 2,
        _ => 1,
    }
}

/// The chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mcs51 {
    pub(crate) iram: [u8; 128],
    pub(crate) sfr: [u8; 128],
    pub(crate) pc: u16,
    /// The receive buffer (what `SBUF` reads), apart from the transmit register.
    pub(crate) rx_buffer: u8,
    /// The interrupt levels in service ([`LOW`], [`HIGH`]).
    pub(crate) in_service: u8,
    /// No interrupt is taken before one more instruction has run: after `RETI` or a write to
    /// `IE` or `IP`.
    pub(crate) hold_off: bool,
    pub(crate) tx: Option<Shift>,
    pub(crate) rx: Option<Shift>,
    /// Timer 1 overflows since the serial port's last bit time.
    pub(crate) t1_overflows: u32,
    /// Oscillator periods since the last bit time in mode 2.
    pub(crate) osc_part: u32,
    /// The INT0/INT1 and T0/T1 pins at the last machine cycle (edge detection).
    pub(crate) int_pins: [bool; 2],
    pub(crate) t_pins: [bool; 2],
    pub(crate) mode: Mode,
    pub(crate) cycles: u64,
    /// Characters cut off by a write to `SBUF` while they were going out, with the write's
    /// address, not yet taken ([`Mcs51::take_cut_off`]).
    pub(crate) cut_off: Vec<(u16, Char)>,
    /// A character written while another went out: it goes next.
    pub(crate) tx_next: Option<Char>,
}

impl Default for Mcs51 {
    fn default() -> Mcs51 {
        Mcs51::new()
    }
}

impl Mcs51 {
    /// The characters a write to `SBUF` cut off while they were going out since the last look:
    /// (the writing instruction's address, the character); the receiver gets none of them.
    pub fn take_cut_off(&mut self) -> Vec<(u16, Char)> {
        std::mem::take(&mut self.cut_off)
    }

    /// A chip just out of reset.
    pub fn new() -> Mcs51 {
        let mut c = Mcs51 { iram: [0; 128], sfr: [0; 128], pc: 0, rx_buffer: 0, in_service: 0, hold_off: false, tx: None, rx: None, t1_overflows: 0, osc_part: 0, int_pins: [true; 2], t_pins: [true; 2], mode: Mode::Running, cycles: 0, cut_off: Vec::new(), tx_next: None };
        c.reset();
        c
    }

    /// Reset: the registers to their reset values (ports FF, SP 07, the rest 0), the program
    /// counter to 0.  The internal RAM keeps its contents.
    pub fn reset(&mut self) {
        self.sfr = [0; 128];
        self.set_sfr(SP, 7);
        for p in [P0, P1, P2, P3] {
            self.set_sfr(p, 0xFF);
        }
        self.pc = 0;
        self.in_service = 0;
        self.hold_off = false;
        self.tx = None;
        self.rx = None;
        self.t1_overflows = 0;
        self.osc_part = 0;
        self.mode = Mode::Running;
    }

    pub fn pc(&self) -> u16 {
        self.pc
    }

    pub fn set_pc(&mut self, pc: u16) {
        self.pc = pc;
    }

    /// Machine cycles since the chip was made.
    pub fn cycles(&self) -> u64 {
        self.cycles
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// A special function register as it stands (a port's latch, not its pins).
    pub fn sfr(&self, addr: u8) -> u8 {
        if addr == PSW {
            self.psw()
        } else {
            self.sfr[usize::from(addr & 0x7F)]
        }
    }

    pub fn iram(&self) -> &[u8; 128] {
        &self.iram
    }

    pub fn iram_mut(&mut self) -> &mut [u8; 128] {
        &mut self.iram
    }

    pub(crate) fn s(&self, a: u8) -> u8 {
        self.sfr[usize::from(a & 0x7F)]
    }

    pub(crate) fn set_sfr(&mut self, a: u8, v: u8) {
        self.sfr[usize::from(a & 0x7F)] = v;
    }

    fn psw(&self) -> u8 {
        (self.s(PSW) & 0xFE) | (self.acc().count_ones() as u8 & 1)
    }

    fn acc(&self) -> u8 {
        self.s(ACC)
    }

    fn set_acc(&mut self, v: u8) {
        self.set_sfr(ACC, v);
    }

    fn cy(&self) -> bool {
        self.s(PSW) & CY != 0
    }

    fn set_cy(&mut self, c: bool) {
        let p = self.s(PSW);
        self.set_sfr(PSW, if c { p | CY } else { p & !CY });
    }

    fn rn_addr(&self, n: u8) -> u8 {
        (self.s(PSW) & 0x18) | (n & 7)
    }

    fn rn(&self, n: u8) -> u8 {
        self.iram[usize::from(self.rn_addr(n))]
    }

    fn set_rn(&mut self, n: u8, v: u8) {
        let a = self.rn_addr(n);
        self.iram[usize::from(a)] = v;
    }

    fn fetch(&mut self, bus: &mut dyn Ports) -> Result<u8, Stop> {
        let at = self.pc;
        self.pc = self.pc.wrapping_add(1);
        bus.code(at).map_err(|_| Stop::External { pc: at, addr: at, write: false, code: true })
    }

    fn indirect(&self, a: u8, write: bool, pc: u16) -> Result<usize, Stop> {
        if a >= 0x80 {
            return Err(Stop::NoRam { pc, addr: a, write });
        }
        Ok(usize::from(a))
    }

    /// A direct read; `rmw` = for a read-modify-write instruction: a port reads its latch.
    fn dread(&mut self, a: u8, rmw: bool, bus: &mut dyn Ports, pc: u16) -> Result<u8, Stop> {
        if a < 0x80 {
            return Ok(self.iram[usize::from(a)]);
        }
        if !exists(a) {
            return Err(Stop::NoRegister { pc, addr: a, write: false });
        }
        Ok(match a {
            PSW => self.psw(),
            SBUF => self.rx_buffer,
            _ => match Port::of(a) {
                Some(p) if !rmw => bus.pins(p, self.s(a)),
                _ => self.s(a),
            },
        })
    }

    fn dwrite(&mut self, a: u8, v: u8, bus: &mut dyn Ports, pc: u16) -> Result<(), Stop> {
        if a < 0x80 {
            self.iram[usize::from(a)] = v;
            return Ok(());
        }
        if !exists(a) {
            return Err(Stop::NoRegister { pc, addr: a, write: true });
        }
        match a {
            SBUF => {
                self.set_sfr(SBUF, v);
                if let Some(going) = self.tx {
                    // a character is still going out: the new one follows it (a stand-in's
                    // reading of the chip; counted)
                    self.cut_off.push((pc, going.ch));
                    let ninth = self.uart_mode() >= 2 && self.s(SCON) & crate::peripherals::TB8_BIT != 0;
                    self.tx_next = Some(Char { data: v, ninth });
                } else {
                    self.start_transmit(v);
                }
            }
            PSW => self.set_sfr(PSW, v & 0xFE),
            IE | IP => {
                self.set_sfr(a, v);
                self.hold_off = true;
            }
            PCON => {
                self.set_sfr(PCON, v);
                if v & 2 != 0 {
                    self.mode = Mode::PowerDown;
                } else if v & 1 != 0 {
                    self.mode = Mode::Idle;
                }
            }
            _ => {
                self.set_sfr(a, v);
                if let Some(p) = Port::of(a) {
                    bus.latch_written(p, v);
                }
            }
        }
        Ok(())
    }

    fn bit_addr(b: u8) -> (u8, u8) {
        if b < 0x80 {
            (0x20 + (b >> 3), b & 7)
        } else {
            (b & 0xF8, b & 7)
        }
    }

    fn bread(&mut self, b: u8, rmw: bool, bus: &mut dyn Ports, pc: u16) -> Result<bool, Stop> {
        let (a, n) = Self::bit_addr(b);
        Ok(self.dread(a, rmw, bus, pc)? >> n & 1 != 0)
    }

    /// A bit written: the byte is read (a port's latch) and written back.
    fn bwrite(&mut self, b: u8, v: bool, bus: &mut dyn Ports, pc: u16) -> Result<(), Stop> {
        let (a, n) = Self::bit_addr(b);
        let old = self.dread(a, true, bus, pc)?;
        self.dwrite(a, if v { old | 1 << n } else { old & !(1 << n) }, bus, pc)
    }

    pub(crate) fn push(&mut self, v: u8, pc: u16) -> Result<(), Stop> {
        let sp = self.s(SP).wrapping_add(1);
        let at = self.indirect(sp, true, pc)?;
        self.set_sfr(SP, sp);
        self.iram[at] = v;
        Ok(())
    }

    fn pop(&mut self, pc: u16) -> Result<u8, Stop> {
        let sp = self.s(SP);
        let v = self.iram[self.indirect(sp, false, pc)?];
        self.set_sfr(SP, sp.wrapping_sub(1));
        Ok(v)
    }

    fn rel(&mut self, off: u8) {
        self.pc = self.pc.wrapping_add(off as i8 as i16 as u16);
    }

    fn dptr(&self) -> u16 {
        u16::from(self.s(DPH)) << 8 | u16::from(self.s(DPL))
    }

    fn set_flags(&mut self, cy: bool, ac: bool, ov: bool) {
        let mut p = self.s(PSW) & !(CY | AC | OV);
        if cy {
            p |= CY;
        }
        if ac {
            p |= AC;
        }
        if ov {
            p |= OV;
        }
        self.set_sfr(PSW, p);
    }

    fn add(&mut self, b: u8, with_carry: bool) {
        let a = self.acc();
        let c = u8::from(with_carry && self.cy());
        let wide = u16::from(a) + u16::from(b) + u16::from(c);
        let r = wide as u8;
        self.set_flags(wide > 0xFF, (a & 0xF) + (b & 0xF) + c > 0xF, (a ^ r) & (b ^ r) & 0x80 != 0);
        self.set_acc(r);
    }

    fn subb(&mut self, b: u8) {
        let a = self.acc();
        let c = u8::from(self.cy());
        let wide = i16::from(a) - i16::from(b) - i16::from(c);
        let r = wide as u8;
        self.set_flags(wide < 0, (a & 0xF) < (b & 0xF) + c, (a ^ b) & (a ^ r) & 0x80 != 0);
        self.set_acc(r);
    }

    /// The source operand of the arithmetic and logic columns: 4 = #data, 5 = direct,
    /// 6/7 = @Ri, 8-F = Rn.
    fn src(&mut self, op: u8, bus: &mut dyn Ports, pc: u16) -> Result<u8, Stop> {
        Ok(match op & 0xF {
            4 => self.fetch(bus)?,
            5 => {
                let d = self.fetch(bus)?;
                self.dread(d, false, bus, pc)?
            }
            6 | 7 => {
                let r = self.rn(op & 1);
                self.iram[self.indirect(r, false, pc)?]
            }
            _ => self.rn(op & 7),
        })
    }

    fn data_read(&mut self, addr: u16, bus: &mut dyn Ports, pc: u16) -> Result<u8, Stop> {
        bus.read_data(addr).map_err(|_| Stop::External { pc, addr, write: false, code: false })
    }

    fn data_write(&mut self, addr: u16, v: u8, bus: &mut dyn Ports, pc: u16) -> Result<(), Stop> {
        bus.write_data(addr, v).map_err(|_| Stop::External { pc, addr, write: true, code: false })
    }

    fn code_read(&mut self, addr: u16, bus: &mut dyn Ports, pc: u16) -> Result<u8, Stop> {
        bus.code(addr).map_err(|_| Stop::External { pc, addr, write: false, code: true })
    }

    /// Run one instruction, or one machine cycle in IDLE or POWER DOWN, and what an interrupt
    /// asks; the machine cycles it took.  On a stop the program counter is left at the
    /// instruction (what it did before the access it stopped at stands).
    pub fn step(&mut self, bus: &mut dyn Ports) -> Result<u32, Stop> {
        match self.mode {
            Mode::PowerDown => {
                self.cycles += 1;
                return Ok(1);
            }
            Mode::Idle => {
                self.tick(1, bus);
                return Ok(1 + self.interrupt(bus)?);
            }
            Mode::Running => {}
        }
        let pc = self.pc;
        match self.execute(bus, pc) {
            Ok(n) => {
                self.tick(n, bus);
                Ok(n + self.interrupt(bus)?)
            }
            Err(stop) => {
                self.pc = pc;
                Err(stop)
            }
        }
    }

    fn execute(&mut self, bus: &mut dyn Ports, pc: u16) -> Result<u32, Stop> {
        let op = self.fetch(bus)?;
        match op {
            0x00 => {}
            0xA5 => return Err(Stop::Undefined { pc }),
            _ if op & 0x1F == 0x01 => {
                let lo = self.fetch(bus)?;
                self.pc = (self.pc & 0xF800) | u16::from(op >> 5) << 8 | u16::from(lo);
            }
            _ if op & 0x1F == 0x11 => {
                let lo = self.fetch(bus)?;
                let ret = self.pc;
                self.push(ret as u8, pc)?;
                self.push((ret >> 8) as u8, pc)?;
                self.pc = (self.pc & 0xF800) | u16::from(op >> 5) << 8 | u16::from(lo);
            }
            0x02 | 0x12 => {
                let h = self.fetch(bus)?;
                let l = self.fetch(bus)?;
                if op == 0x12 {
                    let ret = self.pc;
                    self.push(ret as u8, pc)?;
                    self.push((ret >> 8) as u8, pc)?;
                }
                self.pc = u16::from(h) << 8 | u16::from(l);
            }
            0x03 => self.set_acc(self.acc().rotate_right(1)),
            0x13 => {
                let a = self.acc();
                let c = self.cy();
                self.set_cy(a & 1 != 0);
                self.set_acc(a >> 1 | if c { 0x80 } else { 0 });
            }
            0x23 => self.set_acc(self.acc().rotate_left(1)),
            0x33 => {
                let a = self.acc();
                let c = self.cy();
                self.set_cy(a & 0x80 != 0);
                self.set_acc(a << 1 | u8::from(c));
            }
            0x04 => self.set_acc(self.acc().wrapping_add(1)),
            0x14 => self.set_acc(self.acc().wrapping_sub(1)),
            0x05 | 0x15 => {
                let d = self.fetch(bus)?;
                let v = self.dread(d, true, bus, pc)?;
                self.dwrite(d, if op == 0x05 { v.wrapping_add(1) } else { v.wrapping_sub(1) }, bus, pc)?;
            }
            0x06 | 0x07 | 0x16 | 0x17 => {
                let at = self.indirect(self.rn(op & 1), true, pc)?;
                self.iram[at] = if op < 0x10 { self.iram[at].wrapping_add(1) } else { self.iram[at].wrapping_sub(1) };
            }
            0x08..=0x0F => self.set_rn(op & 7, self.rn(op & 7).wrapping_add(1)),
            0x18..=0x1F => self.set_rn(op & 7, self.rn(op & 7).wrapping_sub(1)),
            0x10 | 0x20 | 0x30 => {
                // JBC / JB / JNB bit, rel: JBC reads the latch (it writes the bit back)
                let b = self.fetch(bus)?;
                let r = self.fetch(bus)?;
                let v = self.bread(b, op == 0x10, bus, pc)?;
                if op == 0x10 && v {
                    self.bwrite(b, false, bus, pc)?;
                }
                if v != (op == 0x30) {
                    self.rel(r);
                }
            }
            0x22 | 0x32 => {
                let h = self.pop(pc)?;
                let l = self.pop(pc)?;
                self.pc = u16::from(h) << 8 | u16::from(l);
                if op == 0x32 {
                    // RETI: the higher level in service ends
                    self.in_service &= if self.in_service & HIGH != 0 { !HIGH } else { !LOW };
                    self.hold_off = true;
                }
            }
            0x24..=0x2F => {
                let v = self.src(op, bus, pc)?;
                self.add(v, false);
            }
            0x34..=0x3F => {
                let v = self.src(op, bus, pc)?;
                self.add(v, true);
            }
            0x40 | 0x50 | 0x60 | 0x70 => {
                let r = self.fetch(bus)?;
                let take = match op {
                    0x40 => self.cy(),
                    0x50 => !self.cy(),
                    0x60 => self.acc() == 0,
                    _ => self.acc() != 0,
                };
                if take {
                    self.rel(r);
                }
            }
            0x42 | 0x52 | 0x62 | 0x43 | 0x53 | 0x63 => {
                let d = self.fetch(bus)?;
                let k = if op & 1 != 0 { self.fetch(bus)? } else { self.acc() };
                let v = self.dread(d, true, bus, pc)?;
                let r = match op & 0xF0 {
                    0x40 => v | k,
                    0x50 => v & k,
                    _ => v ^ k,
                };
                self.dwrite(d, r, bus, pc)?;
            }
            0x44..=0x4F => {
                let v = self.src(op, bus, pc)?;
                self.set_acc(self.acc() | v);
            }
            0x54..=0x5F => {
                let v = self.src(op, bus, pc)?;
                self.set_acc(self.acc() & v);
            }
            0x64..=0x6F => {
                let v = self.src(op, bus, pc)?;
                self.set_acc(self.acc() ^ v);
            }
            0x72 | 0x82 | 0xA0 | 0xB0 => {
                let b = self.fetch(bus)?;
                let v = self.bread(b, false, bus, pc)?;
                let c = self.cy();
                self.set_cy(match op {
                    0x72 => c | v,
                    0x82 => c & v,
                    0xA0 => c | !v,
                    _ => c & !v,
                });
            }
            0x73 => self.pc = self.dptr().wrapping_add(u16::from(self.acc())),
            0x74 => {
                let v = self.fetch(bus)?;
                self.set_acc(v);
            }
            0x75 => {
                let d = self.fetch(bus)?;
                let v = self.fetch(bus)?;
                self.dwrite(d, v, bus, pc)?;
            }
            0x76 | 0x77 => {
                let v = self.fetch(bus)?;
                let at = self.indirect(self.rn(op & 1), true, pc)?;
                self.iram[at] = v;
            }
            0x78..=0x7F => {
                let v = self.fetch(bus)?;
                self.set_rn(op & 7, v);
            }
            0x80 => {
                let r = self.fetch(bus)?;
                self.rel(r);
            }
            0x83 => {
                let v = self.code_read(self.pc.wrapping_add(u16::from(self.acc())), bus, pc)?;
                self.set_acc(v);
            }
            0x93 => {
                let v = self.code_read(self.dptr().wrapping_add(u16::from(self.acc())), bus, pc)?;
                self.set_acc(v);
            }
            0x84 => {
                let (a, b) = (self.acc(), self.s(B));
                let p = self.s(PSW) & !(CY | OV);
                match (a.checked_div(b), a.checked_rem(b)) {
                    (Some(q), Some(r)) => {
                        self.set_acc(q);
                        self.set_sfr(B, r);
                        self.set_sfr(PSW, p);
                    }
                    _ => self.set_sfr(PSW, p | OV),
                }
            }
            0xA4 => {
                let r = u16::from(self.acc()) * u16::from(self.s(B));
                self.set_acc(r as u8);
                self.set_sfr(B, (r >> 8) as u8);
                let p = self.s(PSW) & !(CY | OV);
                self.set_sfr(PSW, if r > 0xFF { p | OV } else { p });
            }
            0x85 => {
                // MOV direct,direct: the source's byte comes first
                let s = self.fetch(bus)?;
                let d = self.fetch(bus)?;
                let v = self.dread(s, false, bus, pc)?;
                self.dwrite(d, v, bus, pc)?;
            }
            0x86 | 0x87 => {
                let d = self.fetch(bus)?;
                let v = self.iram[self.indirect(self.rn(op & 1), false, pc)?];
                self.dwrite(d, v, bus, pc)?;
            }
            0x88..=0x8F => {
                let d = self.fetch(bus)?;
                self.dwrite(d, self.rn(op & 7), bus, pc)?;
            }
            0x90 => {
                let h = self.fetch(bus)?;
                let l = self.fetch(bus)?;
                self.set_sfr(DPH, h);
                self.set_sfr(DPL, l);
            }
            0x92 => {
                let b = self.fetch(bus)?;
                let c = self.cy();
                self.bwrite(b, c, bus, pc)?;
            }
            0x94..=0x9F => {
                let v = self.src(op, bus, pc)?;
                self.subb(v);
            }
            0xA2 => {
                let b = self.fetch(bus)?;
                let v = self.bread(b, false, bus, pc)?;
                self.set_cy(v);
            }
            0xA3 => {
                let d = self.dptr().wrapping_add(1);
                self.set_sfr(DPH, (d >> 8) as u8);
                self.set_sfr(DPL, d as u8);
            }
            0xA6 | 0xA7 => {
                let d = self.fetch(bus)?;
                let v = self.dread(d, false, bus, pc)?;
                let at = self.indirect(self.rn(op & 1), true, pc)?;
                self.iram[at] = v;
            }
            0xA8..=0xAF => {
                let d = self.fetch(bus)?;
                let v = self.dread(d, false, bus, pc)?;
                self.set_rn(op & 7, v);
            }
            0xB2 => {
                let b = self.fetch(bus)?;
                let v = self.bread(b, true, bus, pc)?;
                self.bwrite(b, !v, bus, pc)?;
            }
            0xB3 => self.set_cy(!self.cy()),
            0xB4..=0xBF => {
                let (l, r) = match op {
                    0xB4 => (self.acc(), self.fetch(bus)?),
                    0xB5 => {
                        let d = self.fetch(bus)?;
                        (self.acc(), self.dread(d, false, bus, pc)?)
                    }
                    0xB6 | 0xB7 => {
                        let l = self.iram[self.indirect(self.rn(op & 1), false, pc)?];
                        (l, self.fetch(bus)?)
                    }
                    _ => (self.rn(op & 7), self.fetch(bus)?),
                };
                let off = self.fetch(bus)?;
                self.set_cy(l < r);
                if l != r {
                    self.rel(off);
                }
            }
            0xC0 => {
                let d = self.fetch(bus)?;
                let v = self.dread(d, false, bus, pc)?;
                self.push(v, pc)?;
            }
            0xD0 => {
                let d = self.fetch(bus)?;
                let v = self.pop(pc)?;
                self.dwrite(d, v, bus, pc)?;
            }
            0xC2 | 0xD2 => {
                let b = self.fetch(bus)?;
                self.bwrite(b, op == 0xD2, bus, pc)?;
            }
            0xC3 => self.set_cy(false),
            0xD3 => self.set_cy(true),
            0xC4 => self.set_acc(self.acc().rotate_left(4)),
            0xC5 => {
                // XCH is not one of the read-modify-write instructions: a port reads its pins
                let d = self.fetch(bus)?;
                let v = self.dread(d, false, bus, pc)?;
                let a = self.acc();
                self.dwrite(d, a, bus, pc)?;
                self.set_acc(v);
            }
            0xC6 | 0xC7 => {
                let at = self.indirect(self.rn(op & 1), true, pc)?;
                let v = self.iram[at];
                self.iram[at] = self.acc();
                self.set_acc(v);
            }
            0xC8..=0xCF => {
                let v = self.rn(op & 7);
                self.set_rn(op & 7, self.acc());
                self.set_acc(v);
            }
            0xD4 => {
                let mut a = u16::from(self.acc());
                let p = self.s(PSW);
                if a & 0xF > 9 || p & AC != 0 {
                    a += 6;
                }
                let mut c = p & CY != 0 || a > 0xFF;
                if a & 0x1F0 > 0x90 || c {
                    a += 0x60;
                }
                c |= a > 0xFF;
                self.set_acc(a as u8);
                self.set_cy(c);
            }
            0xD5 => {
                let d = self.fetch(bus)?;
                let r = self.fetch(bus)?;
                let v = self.dread(d, true, bus, pc)?.wrapping_sub(1);
                self.dwrite(d, v, bus, pc)?;
                if v != 0 {
                    self.rel(r);
                }
            }
            0xD6 | 0xD7 => {
                let at = self.indirect(self.rn(op & 1), true, pc)?;
                let (v, a) = (self.iram[at], self.acc());
                self.iram[at] = (v & 0xF0) | (a & 0x0F);
                self.set_acc((a & 0xF0) | (v & 0x0F));
            }
            0xD8..=0xDF => {
                let r = self.fetch(bus)?;
                let v = self.rn(op & 7).wrapping_sub(1);
                self.set_rn(op & 7, v);
                if v != 0 {
                    self.rel(r);
                }
            }
            0xE0 => {
                let v = self.data_read(self.dptr(), bus, pc)?;
                self.set_acc(v);
            }
            0xE2 | 0xE3 => {
                let a = u16::from(self.s(P2)) << 8 | u16::from(self.rn(op & 1));
                let v = self.data_read(a, bus, pc)?;
                self.set_acc(v);
            }
            0xF0 => self.data_write(self.dptr(), self.acc(), bus, pc)?,
            0xF2 | 0xF3 => {
                let a = u16::from(self.s(P2)) << 8 | u16::from(self.rn(op & 1));
                self.data_write(a, self.acc(), bus, pc)?;
            }
            0xE4 => self.set_acc(0),
            0xE5 => {
                let d = self.fetch(bus)?;
                let v = self.dread(d, false, bus, pc)?;
                self.set_acc(v);
            }
            0xE6 | 0xE7 => {
                let v = self.iram[self.indirect(self.rn(op & 1), false, pc)?];
                self.set_acc(v);
            }
            0xE8..=0xEF => self.set_acc(self.rn(op & 7)),
            0xF4 => self.set_acc(!self.acc()),
            0xF5 => {
                let d = self.fetch(bus)?;
                self.dwrite(d, self.acc(), bus, pc)?;
            }
            0xF6 | 0xF7 => {
                let at = self.indirect(self.rn(op & 1), true, pc)?;
                self.iram[at] = self.acc();
            }
            0xF8..=0xFF => self.set_rn(op & 7, self.acc()),
            // every opcode is one of the arms above; the column patterns are matched first
            _ => unreachable!("opcode {op:02x}"),
        }
        Ok(u32::from(cycles_of(op)))
    }
}

impl solstice_formats::state::State for Mcs51 {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.raw(&self.iram);
        w.raw(&self.sfr);
        w.put(&(self.pc, self.rx_buffer, self.in_service, self.hold_off));
        for s in [self.tx, self.rx] {
            w.put(&s.map(|s| (s.ch.data, s.ch.ninth, s.bits)));
        }
        w.put(&(self.t1_overflows, self.osc_part, self.int_pins, self.t_pins));
        w.u8(match self.mode {
            Mode::Running => 0,
            Mode::Idle => 1,
            Mode::PowerDown => 2,
        });
        w.u64(self.cycles);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        let mut c = Mcs51::new();
        c.iram.copy_from_slice(r.take(128)?);
        c.sfr.copy_from_slice(r.take(128)?);
        (c.pc, c.rx_buffer, c.in_service, c.hold_off) = r.get()?;
        let shift = |s: Option<(u8, bool, u32)>| s.map(|(data, ninth, bits)| Shift { ch: Char { data, ninth }, bits });
        c.tx = shift(r.get()?);
        c.rx = shift(r.get()?);
        (c.t1_overflows, c.osc_part, c.int_pins, c.t_pins) = r.get()?;
        c.mode = match r.u8()? {
            0 => Mode::Running,
            1 => Mode::Idle,
            2 => Mode::PowerDown,
            _ => return Err(r.error("not a state of operation of the chip")),
        };
        c.cycles = r.u64()?;
        Ok(c)
    }
}
