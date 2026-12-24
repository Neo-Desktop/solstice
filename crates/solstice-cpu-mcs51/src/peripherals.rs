//! Timers 0 and 1, the serial port and the interrupt system, run a machine cycle at a time.

use crate::cpu::{Char, Mcs51, Mode, Port, Ports, Shift, Stop, HIGH, LOW, SOURCES};
use crate::sfr::*;

/// TCON bits.
const IT0: u8 = 0x01;
const IE0: u8 = 0x02;
const IT1: u8 = 0x04;
const IE1: u8 = 0x08;
const TR0: u8 = 0x10;
const TF0: u8 = 0x20;
const TR1: u8 = 0x40;
const TF1: u8 = 0x80;
/// SCON bits.
const RI: u8 = 0x01;
const TI: u8 = 0x02;
const RB8: u8 = 0x04;
const TB8: u8 = 0x08;
pub(crate) const TB8_BIT: u8 = TB8;
const REN: u8 = 0x10;
const SM2: u8 = 0x20;
/// PCON's SMOD: the serial port's rate doubled.
const SMOD: u8 = 0x80;

/// A character arriving while another is still arriving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Busy;

/// A 13-, 16- or 8-bit reloading count moved on by `inc`: the new (high, low) and the overflows.
fn count(mode: u8, th: u8, tl: u8, inc: u32) -> (u8, u8, u32) {
    match mode {
        0 => {
            let v = u32::from(th) << 5 | u32::from(tl & 0x1F);
            let s = v + inc;
            (((s & 0x1FFF) >> 5) as u8, (tl & 0xE0) | (s & 0x1F) as u8, s >> 13)
        }
        1 => {
            let s = (u32::from(th) << 8 | u32::from(tl)) + inc;
            (((s & 0xFFFF) >> 8) as u8, s as u8, s >> 16)
        }
        _ => {
            // mode 2: TL counts, reloaded from TH at each overflow
            let to_first = 0x100 - u32::from(tl);
            if inc < to_first {
                return (th, tl + inc as u8, 0);
            }
            let period = 0x100 - u32::from(th);
            let past = inc - to_first;
            (th, (u32::from(th) + past % period) as u8, 1 + past / period)
        }
    }
}

impl Mcs51 {
    /// The serial port's mode, `SCON` bits 7-6.
    pub(crate) fn uart_mode(&self) -> u8 {
        self.s(SCON) >> 6
    }

    /// The bit times of a character, start and stop bits counted.
    fn frame_bits(&self) -> u32 {
        match self.uart_mode() {
            0 => 8,
            1 => 10,
            _ => 11,
        }
    }

    pub(crate) fn start_transmit(&mut self, data: u8) {
        let ninth = self.uart_mode() >= 2 && self.s(SCON) & TB8 != 0;
        self.tx = Some(Shift { ch: Char { data, ninth }, bits: self.frame_bits() });
    }

    /// A character starts arriving on RXD now: it is in the receive buffer after its bit times
    /// (if the receiver takes it).  In mode 1 the ninth bit stands for the stop bit, taken as 1.
    pub fn serial_in(&mut self, ch: Char) -> Result<(), Busy> {
        if self.rx.is_some() {
            return Err(Busy);
        }
        self.rx = Some(Shift { ch, bits: self.frame_bits() });
        Ok(())
    }

    /// A character is arriving.
    pub fn receiving(&self) -> bool {
        self.rx.is_some()
    }

    /// A character is being sent.
    pub fn transmitting(&self) -> bool {
        self.tx.is_some()
    }

    /// `n` machine cycles pass: the external interrupt pins, the timers and the serial port.
    pub(crate) fn tick(&mut self, n: u32, bus: &mut dyn Ports) {
        self.cycles += u64::from(n);
        let p3 = bus.pins(Port::P3, self.s(P3));
        let mut tcon = self.s(TCON);
        // INT0/INT1 (P3.2, P3.3): by edge a falling edge sets the flag; by level it follows the pin
        for (i, it, flag) in [(0, IT0, IE0), (1, IT1, IE1)] {
            let pin = p3 & (4 << i) != 0;
            if tcon & it != 0 {
                if self.int_pins[i] && !pin {
                    tcon |= flag;
                }
            } else if pin {
                tcon &= !flag;
            } else {
                tcon |= flag;
            }
            self.int_pins[i] = pin;
        }
        // T0/T1 (P3.4, P3.5): a counter counts the falling edges, sampled once a step
        let mut edges = [0u32; 2];
        for (i, e) in edges.iter_mut().enumerate() {
            let pin = p3 & (0x10 << i) != 0;
            *e = u32::from(self.t_pins[i] && !pin);
            self.t_pins[i] = pin;
        }
        let tmod = self.s(TMOD);
        let gate_open = |i: usize| tmod >> (4 * i) & 8 == 0 || p3 & (4 << i) != 0;
        let input = |i: usize| if tmod >> (4 * i) & 4 != 0 { edges[i] } else { n };
        let t0_mode = tmod & 3;
        let t1_mode = tmod >> 4 & 3;
        // timer 0
        if tcon & TR0 != 0 && gate_open(0) {
            let inc = input(0);
            if t0_mode == 3 {
                let (_, tl, o) = count(2, 0, self.s(TL0), inc);
                self.set_sfr(TL0, tl);
                if o > 0 {
                    tcon |= TF0;
                }
            } else {
                let (th, tl, o) = count(t0_mode, self.s(TH0), self.s(TL0), inc);
                self.set_sfr(TH0, th);
                self.set_sfr(TL0, tl);
                if o > 0 {
                    tcon |= TF0;
                }
            }
        }
        // timer 0 in mode 3: TH0 is a timer of machine cycles on TR1 and TF1
        if t0_mode == 3 && tcon & TR1 != 0 {
            let (_, th, o) = count(2, 0, self.s(TH0), n);
            self.set_sfr(TH0, th);
            if o > 0 {
                tcon |= TF1;
            }
        }
        // timer 1: stands in its own mode 3; with timer 0 in mode 3 it runs without TR1 and
        // without a flag (its overflows still time the serial port)
        let t1_runs = t1_mode != 3 && gate_open(1) && (t0_mode == 3 || tcon & TR1 != 0);
        if t1_runs {
            let (th, tl, o) = count(t1_mode, self.s(TH1), self.s(TL1), input(1));
            self.set_sfr(TH1, th);
            self.set_sfr(TL1, tl);
            if o > 0 {
                if t0_mode != 3 {
                    tcon |= TF1;
                }
                self.t1_overflows += o;
            }
        }
        self.set_sfr(TCON, tcon);
        // the serial port's bit times
        let smod = self.s(PCON) & SMOD != 0;
        let bits = match self.uart_mode() {
            0 => n,
            2 => {
                self.osc_part += 12 * n;
                let per = if smod { 32 } else { 64 };
                let bits = self.osc_part / per;
                self.osc_part %= per;
                bits
            }
            _ => {
                let per = if smod { 16 } else { 32 };
                let bits = self.t1_overflows / per;
                self.t1_overflows %= per;
                bits
            }
        };
        if self.tx.is_none() && self.rx.is_none() {
            return;
        }
        for _ in 0..bits {
            self.bit_time(bus);
        }
    }

    fn bit_time(&mut self, bus: &mut dyn Ports) {
        if let Some(t) = self.tx.as_mut() {
            t.bits -= 1;
            if t.bits == 0 {
                let ch = t.ch;
                self.tx = None;
                self.set_sfr(SCON, self.s(SCON) | TI);
                bus.serial_out(ch);
                if let Some(next) = self.tx_next.take() {
                    self.tx = Some(Shift { ch: next, bits: self.frame_bits() });
                }
            }
        }
        if let Some(r) = self.rx.as_mut() {
            r.bits -= 1;
            if r.bits == 0 {
                let ch = r.ch;
                self.rx = None;
                let scon = self.s(SCON);
                let mode = self.uart_mode();
                // mode 1 loads RB8 with the stop bit; modes 2 and 3 with the ninth bit; with SM2
                // a character whose RB8 would be 0 is not taken
                let rb8 = mode == 1 || (mode >= 2 && ch.ninth);
                let taken = scon & REN != 0 && scon & RI == 0 && (mode == 0 || scon & SM2 == 0 || rb8);
                if taken {
                    self.rx_buffer = ch.data;
                    let rb = if mode == 0 { scon & RB8 } else if rb8 { RB8 } else { 0 };
                    self.set_sfr(SCON, (scon & !RB8) | rb | RI);
                }
            }
        }
    }

    /// Take the interrupt that is due, if any: the machine cycles of its call (0 if none).
    pub(crate) fn interrupt(&mut self, bus: &mut dyn Ports) -> Result<u32, Stop> {
        if self.hold_off {
            self.hold_off = false;
            return Ok(0);
        }
        let ie = self.s(IE);
        if ie & 0x80 == 0 {
            return Ok(0);
        }
        let tcon = self.s(TCON);
        let scon = self.s(SCON);
        let ip = self.s(IP);
        let pending = [tcon & IE0 != 0, tcon & TF0 != 0, tcon & IE1 != 0, tcon & TF1 != 0, scon & (RI | TI) != 0];
        let pick = [true, false].into_iter().find_map(|high| (0..5).find(|&k| pending[k] && ie & SOURCES[k].1 != 0 && (ip & SOURCES[k].1 != 0) == high).map(|k| (k, high)));
        let Some((k, high)) = pick else { return Ok(0) };
        // a high level interrupts a low one; nothing interrupts a high one
        if self.in_service & HIGH != 0 || (!high && self.in_service & LOW != 0) {
            return Ok(0);
        }
        let pc = self.pc;
        self.push(pc as u8, pc)?;
        self.push((pc >> 8) as u8, pc)?;
        // an interrupt that ends idle clears PCON's IDL bit (the chip's hardware does)
        if self.mode == Mode::Idle {
            let pcon = self.s(PCON) & !1;
            self.set_sfr(PCON, pcon);
        }
        self.mode = Mode::Running;
        // the flag is cleared as the call is made: the timers' always, the pins' when by edge
        let clear = match k {
            0 if tcon & IT0 != 0 => IE0,
            1 => TF0,
            2 if tcon & IT1 != 0 => IE1,
            3 => TF1,
            _ => 0,
        };
        self.set_sfr(TCON, self.s(TCON) & !clear);
        self.pc = SOURCES[k].0;
        self.in_service |= if high { HIGH } else { LOW };
        self.tick(2, bus);
        Ok(2)
    }
}

#[cfg(test)]
mod tests {
    use super::count;

    #[test]
    fn a_reloading_count_overflows_once_a_period() {
        assert_eq!(count(2, 0xFE, 0xFD, 1), (0xFE, 0xFE, 0));
        assert_eq!(count(2, 0xFE, 0xFF, 1), (0xFE, 0xFE, 1));
        assert_eq!(count(2, 0xFE, 0xFF, 5), (0xFE, 0xFE, 3));
        assert_eq!(count(1, 0xFF, 0xFF, 2), (0, 1, 1));
        assert_eq!(count(0, 0xFF, 0x1F, 1), (0, 0, 1));
        assert_eq!(count(0, 0, 0xE0, 0x21), (1, 0xE1, 0));
    }
}
