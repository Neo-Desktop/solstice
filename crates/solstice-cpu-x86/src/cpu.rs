//! The processor: an 80286 in real mode, running [`Op`]s against a [`Bus`].
//!
//! Real mode only: an address is segment x 16 + offset (24 bits, no wrap at 1 MB, as on a 286).
//! LIDT moves the interrupt vector table (base and limit), as it does in real mode.  The FLAGS
//! bits 12-15 read as zero, as on a 286 in real mode.  PUSH SP pushes SP as it was before the
//! push (the 286's rule, not the 8086's).  Shift and rotate counts are taken modulo 32 (186+).
//! A divide error, BOUND and INTO raise their interrupts with the return address at the
//! faulting instruction.
//!
//! What the processor does not do it says, by name ([`Stop`]): an x87 escape, a protected-mode
//! instruction, a byte that is no instruction.

use crate::decode::{decode, Alu, Base, Count, Flag, Insn, Loc, Mem, Op, Port, Rep, Seg, Shift, Str, System, Unary, Val};

/// What the processor reads and writes.
pub trait Bus {
    fn read8(&mut self, linear: u32) -> u8;
    fn write8(&mut self, linear: u32, v: u8);
    fn read16(&mut self, linear: u32) -> u16 {
        u16::from_le_bytes([self.read8(linear), self.read8(linear.wrapping_add(1))])
    }
    fn write16(&mut self, linear: u32, v: u16) {
        let [lo, hi] = v.to_le_bytes();
        self.write8(linear, lo);
        self.write8(linear.wrapping_add(1), hi);
    }
    /// An IN; the default is a bus that answers all ones.
    fn input(&mut self, _port: u16, w: bool) -> u16 {
        if w {
            0xFFFF
        } else {
            0xFF
        }
    }
    fn output(&mut self, _port: u16, _w: bool, _v: u16) {}
    /// The sixteen bytes an instruction fetch at CS:IP looks at, IP wrapping within the segment:
    /// [`Bus::read8`] of each.  A bus whose storage answers them as stored may give them at once.
    fn fetch16(&mut self, cs: u16, ip: u16) -> [u8; 16] {
        let mut bytes = [0u8; 16];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = self.read8(Cpu::linear(cs, ip.wrapping_add(i as u16)));
        }
        bytes
    }
    /// Called before each instruction: the bus may carry out what sits at CS:IP itself (a board
    /// ROM service it stands in for) by changing the processor and answering [`Intercept::Done`],
    /// or stop the run.
    fn intercept(&mut self, _cpu: &mut Cpu) -> Intercept {
        Intercept::Run
    }
}

/// A bus's answer to [`Bus::intercept`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intercept {
    /// Run the instruction at CS:IP.
    Run,
    /// The bus did the work; nothing to run this step.
    Done,
    Stop(String),
}

/// Why [`Cpu::step`] did not run an instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// An instruction this processor does not carry out, named, at its CS:IP.
    Unsupported { cs: u16, ip: u16, what: String },
    /// The interrupt vector is beyond the IDT's limit.
    VectorOutsideIdt(u8),
    /// HLT with interrupts off: nothing can wake the processor.
    HaltedForGood,
    /// The bus stopped the run.
    Bus(String),
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stop::Unsupported { cs, ip, what } => write!(f, "{cs:04x}:{ip:04x}: {what} is not carried out"),
            Stop::VectorOutsideIdt(n) => write!(f, "interrupt {n:02x}h lies beyond the IDT's limit"),
            Stop::HaltedForGood => f.write_str("HLT with interrupts disabled"),
            Stop::Bus(why) => f.write_str(why),
        }
    }
}

/// FLAGS bits.
pub mod flag {
    pub const CF: u16 = 1 << 0;
    pub const PF: u16 = 1 << 2;
    pub const AF: u16 = 1 << 4;
    pub const ZF: u16 = 1 << 6;
    pub const SF: u16 = 1 << 7;
    pub const TF: u16 = 1 << 8;
    pub const IF: u16 = 1 << 9;
    pub const DF: u16 = 1 << 10;
    pub const OF: u16 = 1 << 11;
}
use flag::*;

/// The register file.  `r` is AX CX DX BX SP BP SI DI; `s` is ES CS SS DS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cpu {
    pub r: [u16; 8],
    pub s: [u16; 4],
    pub ip: u16,
    pub flags: u16,
    /// The IDT (LIDT): base and limit.
    pub idt: (u32, u16),
    pub halted: bool,
    /// Instructions run.
    pub count: u64,
    /// An interrupt is held off for one instruction (after MOV SS or POP SS).
    shadow: bool,
    /// Instructions decoded before: not state (see [`Decoded`]).
    decoded: Decoded,
}

/// The entries of [`Decoded`]: a power of two.
const DECODED: usize = 4096;

/// Instructions decoded before, each with the sixteen bytes its fetch read, one entry for
/// each IP modulo [`DECODED`].  A fetch reads its bytes as before; only the decoding is left
/// out when they are the bytes an instruction at that IP was decoded from (the decoder looks
/// at nothing else).  Not state: processors that differ only in it are equal.
#[derive(Clone)]
struct Decoded(Box<[Option<Entry>]>);

/// An IP, the bytes its fetch read, and the instruction decoded from them.
type Entry = (u16, [u8; 16], Insn);

impl Default for Decoded {
    fn default() -> Decoded {
        Decoded(vec![None; DECODED].into_boxed_slice())
    }
}

impl PartialEq for Decoded {
    fn eq(&self, _: &Decoded) -> bool {
        true
    }
}

impl Eq for Decoded {}

impl std::fmt::Debug for Decoded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} instructions decoded before", self.0.iter().flatten().count())
    }
}

const AX: usize = 0;
const CX: usize = 1;
const DX: usize = 2;
const BX: usize = 3;
const SP: usize = 4;
const BP: usize = 5;
const SI: usize = 6;
const DI: usize = 7;

fn parity(v: u8) -> bool {
    v.count_ones() % 2 == 0
}

impl Default for Cpu {
    fn default() -> Self {
        Cpu::new()
    }
}

impl Cpu {
    /// The processor at reset: CS:IP = F000:FFF0, the IDT at 0 with limit 3FF.
    pub fn new() -> Cpu {
        Cpu { r: [0; 8], s: [0, 0xF000, 0, 0], ip: 0xFFF0, flags: 0x0002, idt: (0, 0x3FF), halted: false, count: 0, shadow: false, decoded: Decoded::default() }
    }

    pub fn seg(&self, s: Seg) -> u16 {
        self.s[s as usize]
    }

    pub fn set_seg(&mut self, s: Seg, v: u16) {
        self.s[s as usize] = v;
    }

    /// Segment:offset as a linear address.
    pub fn linear(seg: u16, off: u16) -> u32 {
        (u32::from(seg) << 4) + u32::from(off)
    }

    /// The linear address of CS:IP.
    pub fn pc(&self) -> u32 {
        Cpu::linear(self.s[1], self.ip)
    }

    fn get8(&self, r: u8) -> u8 {
        let v = self.r[usize::from(r & 3)];
        if r < 4 {
            v as u8
        } else {
            (v >> 8) as u8
        }
    }

    fn set8(&mut self, r: u8, v: u8) {
        let x = &mut self.r[usize::from(r & 3)];
        *x = if r < 4 { (*x & 0xFF00) | u16::from(v) } else { (*x & 0x00FF) | (u16::from(v) << 8) };
    }

    fn set(&mut self, f: u16, on: bool) {
        if on {
            self.flags |= f;
        } else {
            self.flags &= !f;
        }
    }

    fn is(&self, f: u16) -> bool {
        self.flags & f != 0
    }

    /// The flags as PUSHF and an interrupt save them (bits 12-15 zero, bit 1 one).
    fn flags_word(&self) -> u16 {
        (self.flags & 0x0FD5) | 0x0002
    }

    fn effective(&self, m: &Mem) -> u16 {
        let r = &self.r;
        let b = match m.base {
            Base::BxSi => r[BX].wrapping_add(r[SI]),
            Base::BxDi => r[BX].wrapping_add(r[DI]),
            Base::BpSi => r[BP].wrapping_add(r[SI]),
            Base::BpDi => r[BP].wrapping_add(r[DI]),
            Base::Si => r[SI],
            Base::Di => r[DI],
            Base::Bp => r[BP],
            Base::Bx => r[BX],
            Base::Direct => 0,
        };
        b.wrapping_add(m.disp)
    }

    fn address(&self, m: &Mem) -> u32 {
        Cpu::linear(self.seg(m.segment()), self.effective(m))
    }

    fn read(&self, bus: &mut dyn Bus, l: &Loc, w: bool) -> u16 {
        match l {
            Loc::Reg(r) if w => self.r[usize::from(*r)],
            Loc::Reg(r) => u16::from(self.get8(*r)),
            Loc::Mem(m) if w => bus.read16(self.address(m)),
            Loc::Mem(m) => u16::from(bus.read8(self.address(m))),
        }
    }

    fn write(&mut self, bus: &mut dyn Bus, l: &Loc, w: bool, v: u16) {
        match l {
            Loc::Reg(r) if w => self.r[usize::from(*r)] = v,
            Loc::Reg(r) => self.set8(*r, v as u8),
            Loc::Mem(m) if w => bus.write16(self.address(m), v),
            Loc::Mem(m) => bus.write8(self.address(m), v as u8),
        }
    }

    fn value(&self, bus: &mut dyn Bus, v: &Val, w: bool) -> u16 {
        match v {
            Val::Loc(l) => self.read(bus, l, w),
            Val::Imm(i) if w => *i,
            Val::Imm(i) => *i & 0xFF,
        }
    }

    pub fn push(&mut self, bus: &mut dyn Bus, v: u16) {
        self.r[SP] = self.r[SP].wrapping_sub(2);
        bus.write16(Cpu::linear(self.s[2], self.r[SP]), v);
    }

    pub fn pop(&mut self, bus: &mut dyn Bus) -> u16 {
        let v = bus.read16(Cpu::linear(self.s[2], self.r[SP]));
        self.r[SP] = self.r[SP].wrapping_add(2);
        v
    }

    /// SF, ZF, PF from a result of width `w`.
    fn szp(&mut self, v: u16, w: bool) {
        let (sign, zero) = if w { (v & 0x8000 != 0, v == 0) } else { (v & 0x80 != 0, v & 0xFF == 0) };
        self.set(SF, sign);
        self.set(ZF, zero);
        self.set(PF, parity(v as u8));
    }

    /// An ALU operation's result and flags (CMP's result is not written by the caller).
    fn alu(&mut self, op: Alu, a: u16, b: u16, w: bool) -> u16 {
        let (mask, top) = if w { (0xFFFFu32, 0x8000u32) } else { (0xFF, 0x80) };
        let (a, b) = (u32::from(a) & mask, u32::from(b) & mask);
        let c = u32::from(self.is(CF));
        let r = match op {
            Alu::Add | Alu::Adc => {
                let carry = if op == Alu::Adc { c } else { 0 };
                let r = a + b + carry;
                self.set(CF, r > mask);
                self.set(AF, (a ^ b ^ r) & 0x10 != 0);
                self.set(OF, (!(a ^ b) & (a ^ r) & top) != 0);
                r & mask
            }
            Alu::Sub | Alu::Sbb | Alu::Cmp => {
                let borrow = if op == Alu::Sbb { c } else { 0 };
                let r = a.wrapping_sub(b).wrapping_sub(borrow) & mask;
                self.set(CF, b + borrow > a);
                self.set(AF, (a ^ b ^ r) & 0x10 != 0);
                self.set(OF, ((a ^ b) & (a ^ r) & top) != 0);
                r
            }
            Alu::And | Alu::Or | Alu::Xor => {
                let r = match op {
                    Alu::And => a & b,
                    Alu::Or => a | b,
                    _ => a ^ b,
                };
                self.set(CF, false);
                self.set(OF, false);
                self.set(AF, false);
                r
            }
        };
        self.szp(r as u16, w);
        r as u16
    }

    /// Raise interrupt `n`: FLAGS, CS, IP pushed (IP as given), IF and TF off, the vector
    /// taken from the IDT.
    pub fn interrupt(&mut self, bus: &mut dyn Bus, n: u8, ip: u16) -> Result<(), Stop> {
        let at = u32::from(n) * 4;
        if at + 3 > u32::from(self.idt.1) {
            return Err(Stop::VectorOutsideIdt(n));
        }
        let f = self.flags_word();
        self.push(bus, f);
        let cs = self.s[1];
        self.push(bus, cs);
        self.push(bus, ip);
        self.set(IF, false);
        self.set(TF, false);
        let v = self.idt.0 + at;
        self.ip = bus.read16(v);
        self.s[1] = bus.read16(v + 2);
        self.halted = false;
        Ok(())
    }

    /// A hardware interrupt, `n`, if interrupts are enabled and not held off; whether taken.
    pub fn external(&mut self, bus: &mut dyn Bus, n: u8) -> Result<bool, Stop> {
        if !self.is(IF) || self.shadow {
            return Ok(false);
        }
        let ip = self.ip;
        self.interrupt(bus, n, ip)?;
        Ok(true)
    }

    /// The instruction at CS:IP, decoded.
    pub fn fetch(&self, bus: &mut dyn Bus) -> Insn {
        let (cs, ip) = (self.s[1], self.ip);
        let bytes = bus.fetch16(cs, ip);
        decode(ip, |i| bytes.get(usize::from(i)).copied().unwrap_or(0))
    }

    /// [`Cpu::fetch`], the decoding left out when the bytes read are those of the instruction
    /// decoded at this IP before.
    fn fetch_decoded(&mut self, bus: &mut dyn Bus) -> Insn {
        let (cs, ip) = (self.s[1], self.ip);
        let bytes = bus.fetch16(cs, ip);
        let slot = &mut self.decoded.0[usize::from(ip) & (DECODED - 1)];
        if let Some((at, b, insn)) = slot {
            if *at == ip && *b == bytes {
                return *insn;
            }
        }
        let insn = decode(ip, |i| bytes.get(usize::from(i)).copied().unwrap_or(0));
        *slot = Some((ip, bytes, insn));
        insn
    }

    /// One instruction (or nothing, when halted).
    pub fn step(&mut self, bus: &mut dyn Bus) -> Result<(), Stop> {
        if self.halted {
            return if self.is(IF) { Ok(()) } else { Err(Stop::HaltedForGood) };
        }
        match bus.intercept(self) {
            Intercept::Run => {}
            Intercept::Done => {
                self.shadow = false;
                return Ok(());
            }
            Intercept::Stop(why) => return Err(Stop::Bus(why)),
        }
        let insn = self.fetch_decoded(bus);
        let here = self.ip;
        self.ip = here.wrapping_add(insn.len);
        self.shadow = false;
        self.count += 1;
        let r = self.execute(bus, &insn.op, here);
        if let Err(Stop::Unsupported { .. }) = r {
            // the run stops at the instruction it could not carry out
            self.ip = here;
            self.count -= 1;
        }
        r
    }

    fn unsupported(&self, here: u16, what: impl Into<String>) -> Stop {
        Stop::Unsupported { cs: self.s[1], ip: here, what: what.into() }
    }

    fn condition(&self, c: u8) -> bool {
        let t = match c >> 1 {
            0 => self.is(OF),
            1 => self.is(CF),
            2 => self.is(ZF),
            3 => self.is(CF) || self.is(ZF),
            4 => self.is(SF),
            5 => self.is(PF),
            6 => self.is(SF) != self.is(OF),
            _ => self.is(ZF) || (self.is(SF) != self.is(OF)),
        };
        t != (c & 1 == 1)
    }

    fn execute(&mut self, bus: &mut dyn Bus, op: &Op, here: u16) -> Result<(), Stop> {
        match *op {
            Op::Alu { op, w, dst, src } => {
                let (a, b) = (self.read(bus, &dst, w), self.value(bus, &src, w));
                let r = self.alu(op, a, b, w);
                if op != Alu::Cmp {
                    self.write(bus, &dst, w, r);
                }
            }
            Op::Test { w, a, b } => {
                let (x, y) = (self.read(bus, &a, w), self.value(bus, &b, w));
                self.alu(Alu::And, x, y, w);
            }
            Op::Xchg { w, a, b } => {
                let (x, y) = (self.read(bus, &a, w), self.read(bus, &b, w));
                self.write(bus, &a, w, y);
                self.write(bus, &b, w, x);
            }
            Op::Mov { w, dst, src } => {
                let v = self.value(bus, &src, w);
                self.write(bus, &dst, w, v);
            }
            Op::MovToSeg { seg, src } => {
                let v = self.read(bus, &src, true);
                if seg == Seg::Cs {
                    return Err(self.unsupported(here, "mov cs"));
                }
                self.set_seg(seg, v);
                self.shadow = seg == Seg::Ss;
            }
            Op::MovFromSeg { dst, seg } => {
                let v = self.seg(seg);
                self.write(bus, &dst, true, v);
            }
            Op::MovAcc { w, mem, to_acc } => {
                let l = Loc::Mem(mem);
                if to_acc {
                    let v = self.read(bus, &l, w);
                    self.write(bus, &Loc::Reg(0), w, v);
                } else {
                    let v = self.read(bus, &Loc::Reg(0), w);
                    self.write(bus, &l, w, v);
                }
            }
            Op::Lea { reg, mem } => self.r[usize::from(reg)] = self.effective(&mem),
            Op::LoadFar { seg, reg, mem } => {
                let a = self.address(&mem);
                self.r[usize::from(reg)] = bus.read16(a);
                let s = bus.read16(a + 2);
                self.set_seg(seg, s);
            }
            Op::Inc { w, dst } | Op::Dec { w, dst } => {
                let v = self.read(bus, &dst, w);
                let cf = self.is(CF);
                let alu = if matches!(op, Op::Inc { .. }) { Alu::Add } else { Alu::Sub };
                let r = self.alu(alu, v, 1, w);
                self.set(CF, cf);
                self.write(bus, &dst, w, r);
            }
            Op::Push(v) => {
                let x = self.value(bus, &v, true);
                self.push(bus, x);
            }
            Op::PushSeg(s) => {
                let v = self.seg(s);
                self.push(bus, v);
            }
            Op::Pop(l) => {
                let v = self.pop(bus);
                self.write(bus, &l, true, v);
            }
            Op::PopSeg(s) => {
                let v = self.pop(bus);
                self.set_seg(s, v);
                self.shadow = s == Seg::Ss;
            }
            Op::Pusha => {
                let sp = self.r[SP];
                for i in 0..8 {
                    let v = if i == SP { sp } else { self.r[i] };
                    self.push(bus, v);
                }
            }
            Op::Popa => {
                for i in (0..8).rev() {
                    let v = self.pop(bus);
                    if i != SP {
                        self.r[i] = v;
                    }
                }
            }
            Op::Pushf => {
                let f = self.flags_word();
                self.push(bus, f);
            }
            Op::Popf => {
                let f = self.pop(bus);
                self.flags = (f & 0x0FD5) | 0x0002;
            }
            Op::Sahf => self.flags = (self.flags & 0xFF00) | u16::from(self.get8(4) & 0xD5) | 0x0002,
            Op::Lahf => self.set8(4, self.flags_word() as u8),
            Op::Shift { op, w, dst, count } => {
                let n = match count {
                    Count::One => 1,
                    Count::Cl => self.get8(1),
                    Count::Imm(n) => n,
                } & 0x1F;
                let v = self.read(bus, &dst, w);
                let r = self.shift(op, v, n, w);
                self.write(bus, &dst, w, r);
            }
            Op::Unary { op, w, src } => self.unary(bus, op, w, &src, here)?,
            Op::Imul3 { reg, src, imm } => {
                let p = i32::from(self.read(bus, &src, true) as i16) * i32::from(imm as i16);
                self.r[usize::from(reg)] = p as u16;
                let big = p != i32::from(p as i16);
                self.set(CF, big);
                self.set(OF, big);
            }
            Op::Jcc { cond, to } => {
                if self.condition(cond) {
                    self.ip = to;
                }
            }
            Op::Jmp(t) => self.ip = t,
            Op::JmpFar { seg, off } => {
                self.s[1] = seg;
                self.ip = off;
            }
            Op::JmpInd(l) => self.ip = self.read(bus, &l, true),
            Op::JmpFarInd(m) => {
                let a = self.address(&m);
                self.ip = bus.read16(a);
                self.s[1] = bus.read16(a + 2);
            }
            Op::Call(t) => {
                let ret = self.ip;
                self.push(bus, ret);
                self.ip = t;
            }
            Op::CallFar { seg, off } => {
                let (cs, ret) = (self.s[1], self.ip);
                self.push(bus, cs);
                self.push(bus, ret);
                self.s[1] = seg;
                self.ip = off;
            }
            Op::CallInd(l) => {
                let t = self.read(bus, &l, true);
                let ret = self.ip;
                self.push(bus, ret);
                self.ip = t;
            }
            Op::CallFarInd(m) => {
                let a = self.address(&m);
                let (off, seg) = (bus.read16(a), bus.read16(a + 2));
                let (cs, ret) = (self.s[1], self.ip);
                self.push(bus, cs);
                self.push(bus, ret);
                self.s[1] = seg;
                self.ip = off;
            }
            Op::Ret(n) => {
                self.ip = self.pop(bus);
                self.r[SP] = self.r[SP].wrapping_add(n);
            }
            Op::RetFar(n) => {
                self.ip = self.pop(bus);
                self.s[1] = self.pop(bus);
                self.r[SP] = self.r[SP].wrapping_add(n);
            }
            Op::Loop { kind, to } => {
                self.r[CX] = self.r[CX].wrapping_sub(1);
                let go = self.r[CX] != 0
                    && match kind {
                        0 => !self.is(ZF),
                        1 => self.is(ZF),
                        _ => true,
                    };
                if go {
                    self.ip = to;
                }
            }
            Op::Jcxz(t) => {
                if self.r[CX] == 0 {
                    self.ip = t;
                }
            }
            Op::Int(n) => {
                let ip = self.ip;
                self.interrupt(bus, n, ip)?;
            }
            Op::Into => {
                if self.is(OF) {
                    let ip = self.ip;
                    self.interrupt(bus, 4, ip)?;
                }
            }
            Op::Iret => {
                self.ip = self.pop(bus);
                self.s[1] = self.pop(bus);
                let f = self.pop(bus);
                self.flags = (f & 0x0FD5) | 0x0002;
            }
            Op::String { op, w, rep, seg } => self.string(bus, op, w, rep, seg),
            Op::Cbw => self.r[AX] = self.get8(0) as i8 as i16 as u16,
            Op::Cwd => self.r[DX] = if self.r[AX] & 0x8000 != 0 { 0xFFFF } else { 0 },
            Op::Flag(fl) => match fl {
                Flag::Clc => self.set(CF, false),
                Flag::Stc => self.set(CF, true),
                Flag::Cmc => self.set(CF, !self.is(CF)),
                Flag::Cli => self.set(IF, false),
                Flag::Sti => {
                    self.set(IF, true);
                    self.shadow = true;
                }
                Flag::Cld => self.set(DF, false),
                Flag::Std => self.set(DF, true),
            },
            Op::Hlt => {
                self.halted = true;
                if !self.is(IF) {
                    return Err(Stop::HaltedForGood);
                }
            }
            Op::Nop | Op::Wait => {}
            Op::Xlat(seg) => {
                let s = self.seg(seg.unwrap_or(Seg::Ds));
                let v = bus.read8(Cpu::linear(s, self.r[BX].wrapping_add(u16::from(self.get8(0)))));
                self.set8(0, v);
            }
            Op::Daa | Op::Das => {
                let (al, cf, af) = (self.get8(0), self.is(CF), self.is(AF));
                let up = matches!(op, Op::Daa);
                let mut r = al;
                let (mut ncf, mut naf) = (false, false);
                if al & 0x0F > 9 || af {
                    r = if up { r.wrapping_add(6) } else { r.wrapping_sub(6) };
                    naf = true;
                    // DAS keeps the low step's borrow (and the carry it came in with); DAA's carry
                    // is the high step's alone.  Both steps test the AL they were given.
                    ncf = !up && (cf || al < 6);
                }
                if al > 0x99 || cf {
                    r = if up { r.wrapping_add(0x60) } else { r.wrapping_sub(0x60) };
                    ncf = true;
                }
                self.set8(0, r);
                self.set(CF, ncf);
                self.set(AF, naf);
                self.szp(u16::from(r), false);
            }
            Op::Aaa | Op::Aas => {
                let up = matches!(op, Op::Aaa);
                if self.get8(0) & 0x0F > 9 || self.is(AF) {
                    let ax = self.r[AX];
                    self.r[AX] = if up { ax.wrapping_add(0x106) } else { ax.wrapping_sub(6).wrapping_sub(0x100) };
                    self.set(AF, true);
                    self.set(CF, true);
                } else {
                    self.set(AF, false);
                    self.set(CF, false);
                }
                let al = self.get8(0) & 0x0F;
                self.set8(0, al);
            }
            Op::Aam(n) => {
                if n == 0 {
                    return self.interrupt(bus, 0, here);
                }
                let al = self.get8(0);
                self.set8(4, al / n);
                self.set8(0, al % n);
                self.szp(u16::from(al % n), false);
            }
            Op::Aad(n) => {
                let v = self.get8(0).wrapping_add(self.get8(4).wrapping_mul(n));
                self.r[AX] = u16::from(v);
                self.szp(u16::from(v), false);
            }
            Op::Enter { size, level } => {
                let bp = self.r[BP];
                self.push(bus, bp);
                let frame = self.r[SP];
                let level = level & 0x1F;
                if level > 0 {
                    let mut b = bp;
                    for _ in 1..level {
                        b = b.wrapping_sub(2);
                        let v = bus.read16(Cpu::linear(self.s[2], b));
                        self.push(bus, v);
                    }
                    self.push(bus, frame);
                }
                self.r[BP] = frame;
                self.r[SP] = self.r[SP].wrapping_sub(size);
            }
            Op::Leave => {
                self.r[SP] = self.r[BP];
                self.r[BP] = self.pop(bus);
            }
            Op::Bound { reg, mem } => {
                let a = self.address(&mem);
                let (lo, hi) = (bus.read16(a) as i16, bus.read16(a + 2) as i16);
                let v = self.r[usize::from(reg)] as i16;
                if v < lo || v > hi {
                    return self.interrupt(bus, 5, here);
                }
            }
            Op::In { w, port } => {
                let p = self.port(port);
                let v = bus.input(p, w);
                self.write(bus, &Loc::Reg(0), w, v);
            }
            Op::Out { w, port } => {
                let p = self.port(port);
                let v = self.read(bus, &Loc::Reg(0), w);
                bus.output(p, w, v);
            }
            Op::System { op, src } => match (op, src) {
                (System::Lidt, Loc::Mem(m)) => {
                    let a = self.address(&m);
                    let limit = bus.read16(a);
                    let base = u32::from(bus.read16(a + 2)) | (u32::from(bus.read8(a + 4)) << 16);
                    self.idt = (base, limit);
                }
                (System::Sidt, Loc::Mem(m)) => {
                    let a = self.address(&m);
                    bus.write16(a, self.idt.1);
                    bus.write16(a + 2, self.idt.0 as u16);
                    bus.write8(a + 4, (self.idt.0 >> 16) as u8);
                    bus.write8(a + 5, 0xFF);
                }
                (System::Smsw, dst) => self.write(bus, &dst, true, 0xFFF0),
                _ => return Err(self.unsupported(here, op.name())),
            },
            Op::Esc(b) => return Err(self.unsupported(here, format!("x87 escape {b:02x}"))),
            Op::Invalid(b) => return Err(self.unsupported(here, format!("byte {b:02x}, no instruction"))),
        }
        Ok(())
    }

    fn port(&self, p: Port) -> u16 {
        match p {
            Port::Imm(n) => u16::from(n),
            Port::Dx => self.r[DX],
        }
    }

    fn shift(&mut self, op: Shift, v: u16, n: u8, w: bool) -> u16 {
        if n == 0 {
            return v;
        }
        let bits = if w { 16u32 } else { 8 };
        let mask = if w { 0xFFFFu32 } else { 0xFF };
        let top = 1u32 << (bits - 1);
        let mut x = u32::from(v) & mask;
        let mut cf = self.is(CF);
        for _ in 0..n {
            match op {
                Shift::Rol => {
                    cf = x & top != 0;
                    x = ((x << 1) | u32::from(cf)) & mask;
                }
                Shift::Ror => {
                    cf = x & 1 != 0;
                    x = (x >> 1) | if cf { top } else { 0 };
                }
                Shift::Rcl => {
                    let out = x & top != 0;
                    x = ((x << 1) | u32::from(cf)) & mask;
                    cf = out;
                }
                Shift::Rcr => {
                    let out = x & 1 != 0;
                    x = (x >> 1) | if cf { top } else { 0 };
                    cf = out;
                }
                Shift::Shl | Shift::Sal => {
                    cf = x & top != 0;
                    x = (x << 1) & mask;
                }
                Shift::Shr => {
                    cf = x & 1 != 0;
                    x >>= 1;
                }
                Shift::Sar => {
                    cf = x & 1 != 0;
                    x = (x >> 1) | (x & top);
                }
            }
        }
        self.set(CF, cf);
        let msb = x & top != 0;
        let of = match op {
            Shift::Rol | Shift::Rcl | Shift::Shl | Shift::Sal => msb != cf,
            Shift::Ror | Shift::Rcr => msb != (x & (top >> 1) != 0),
            Shift::Shr => u32::from(v) & top != 0,
            Shift::Sar => false,
        };
        self.set(OF, of);
        if !matches!(op, Shift::Rol | Shift::Ror | Shift::Rcl | Shift::Rcr) {
            self.szp(x as u16, w);
        }
        x as u16
    }

    fn unary(&mut self, bus: &mut dyn Bus, op: Unary, w: bool, src: &Loc, here: u16) -> Result<(), Stop> {
        let v = self.read(bus, src, w);
        match op {
            Unary::Not => self.write(bus, src, w, !v),
            Unary::Neg => {
                let r = self.alu(Alu::Sub, 0, v, w);
                self.set(CF, v & if w { 0xFFFF } else { 0xFF } != 0);
                self.write(bus, src, w, r);
            }
            Unary::Mul | Unary::Imul => {
                let signed = op == Unary::Imul;
                if w {
                    let p = if signed { (i32::from(self.r[AX] as i16) * i32::from(v as i16)) as u32 } else { u32::from(self.r[AX]) * u32::from(v) };
                    self.r[AX] = p as u16;
                    self.r[DX] = (p >> 16) as u16;
                    let big = if signed { (p as i32) != i32::from(p as i16) } else { p >> 16 != 0 };
                    self.set(CF, big);
                    self.set(OF, big);
                } else {
                    let a = self.get8(0);
                    let p = if signed { (i16::from(a as i8) * i16::from(v as u8 as i8)) as u16 } else { u16::from(a) * (v & 0xFF) };
                    self.r[AX] = p;
                    let big = if signed { (p as i16) != i16::from(p as u8 as i8) } else { p >> 8 != 0 };
                    self.set(CF, big);
                    self.set(OF, big);
                }
            }
            Unary::Div | Unary::Idiv => {
                let signed = op == Unary::Idiv;
                let ok = if w {
                    let n = (u32::from(self.r[DX]) << 16) | u32::from(self.r[AX]);
                    if signed {
                        let (n, d) = (n as i32, i32::from(v as i16));
                        if d == 0 {
                            None
                        } else {
                            let q = n.wrapping_div(d);
                            (q == i32::from(q as i16)).then_some((q as u16, n.wrapping_rem(d) as u16))
                        }
                    } else if v == 0 {
                        None
                    } else {
                        let q = n / u32::from(v);
                        (q <= 0xFFFF).then_some((q as u16, (n % u32::from(v)) as u16))
                    }
                    .map(|(q, r)| {
                        self.r[AX] = q;
                        self.r[DX] = r;
                    })
                } else {
                    let n = self.r[AX];
                    if signed {
                        let (n, d) = (n as i16, i16::from(v as u8 as i8));
                        if d == 0 {
                            None
                        } else {
                            let q = n.wrapping_div(d);
                            (q == i16::from(q as i8)).then_some((q as u8, n.wrapping_rem(d) as u8))
                        }
                    } else {
                        let d = v & 0xFF;
                        n.checked_div(d).filter(|q| *q <= 0xFF).map(|q| (q as u8, (n % d) as u8))
                    }
                    .map(|(q, r)| {
                        self.set8(0, q);
                        self.set8(4, r);
                    })
                };
                if ok.is_none() {
                    return self.interrupt(bus, 0, here);
                }
            }
        }
        Ok(())
    }

    /// A string operation, its repeats run to the end in one step.
    fn string(&mut self, bus: &mut dyn Bus, op: Str, w: bool, rep: Rep, seg: Option<Seg>) {
        let size: u16 = if w { 2 } else { 1 };
        let step = if self.is(DF) { size.wrapping_neg() } else { size };
        let src_seg = self.seg(seg.unwrap_or(Seg::Ds));
        loop {
            if rep != Rep::None && self.r[CX] == 0 {
                break;
            }
            let src = Cpu::linear(src_seg, self.r[SI]);
            let dst = Cpu::linear(self.s[0], self.r[DI]);
            let rd = |bus: &mut dyn Bus, a: u32| if w { bus.read16(a) } else { u16::from(bus.read8(a)) };
            let mut compared = false;
            match op {
                Str::Movs => {
                    let v = rd(bus, src);
                    if w { bus.write16(dst, v) } else { bus.write8(dst, v as u8) }
                    self.r[SI] = self.r[SI].wrapping_add(step);
                    self.r[DI] = self.r[DI].wrapping_add(step);
                }
                Str::Stos => {
                    let v = self.r[AX];
                    if w { bus.write16(dst, v) } else { bus.write8(dst, v as u8) }
                    self.r[DI] = self.r[DI].wrapping_add(step);
                }
                Str::Lods => {
                    let v = rd(bus, src);
                    self.write(bus, &Loc::Reg(0), w, v);
                    self.r[SI] = self.r[SI].wrapping_add(step);
                }
                Str::Cmps => {
                    let (a, b) = (rd(bus, src), rd(bus, dst));
                    self.alu(Alu::Cmp, a, b, w);
                    self.r[SI] = self.r[SI].wrapping_add(step);
                    self.r[DI] = self.r[DI].wrapping_add(step);
                    compared = true;
                }
                Str::Scas => {
                    let (a, b) = (self.read(bus, &Loc::Reg(0), w), rd(bus, dst));
                    self.alu(Alu::Cmp, a, b, w);
                    self.r[DI] = self.r[DI].wrapping_add(step);
                    compared = true;
                }
                Str::Ins => {
                    let v = bus.input(self.r[DX], w);
                    if w { bus.write16(dst, v) } else { bus.write8(dst, v as u8) }
                    self.r[DI] = self.r[DI].wrapping_add(step);
                }
                Str::Outs => {
                    let v = rd(bus, src);
                    bus.output(self.r[DX], w, v);
                    self.r[SI] = self.r[SI].wrapping_add(step);
                }
            }
            if rep == Rep::None {
                break;
            }
            self.r[CX] = self.r[CX].wrapping_sub(1);
            if compared && ((rep == Rep::Rep) != self.is(ZF)) {
                break;
            }
        }
    }
}
