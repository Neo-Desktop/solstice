//! The MC68000: registers, the instruction step and exception processing.
//!
//! The processor runs what [`crate::decode::decode`] returns.  Storage is the card's, behind
//! [`Bus`]; addresses are 24 bits.  Exceptions are taken as the 68000 takes them: the status
//! register and the return address on the supervisor stack (six bytes), and for a bus or an
//! address error the fourteen-byte frame.  A second bus or address error while one is being
//! stacked halts the processor ([`Stop::Halted`]), as the real one halts.
//!
//! Not modelled: the prefetch queue (an instruction that overwrites the next word runs the new
//! word) and bus timing.

use crate::decode::{decode, Bit, Cond, Ea, Index, Insn, Logic, Op, Shift, Size};

/// The card answered an access with a bus error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusError;

/// A device's answer to an interrupt acknowledge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vector {
    /// The level's autovector, 24 + level.
    Auto,
    /// The device's own vector number.
    Number(u8),
    /// No device answered: the spurious interrupt, vector 24.
    Spurious,
}

/// The card as the processor sees it.  `addr` is 24 bits; a word or a long is at an even
/// address (the processor takes the address error itself).
pub trait Bus {
    fn read(&mut self, addr: u32, size: Size) -> Result<u32, BusError>;
    fn write(&mut self, addr: u32, size: Size, value: u32) -> Result<(), BusError>;
    /// The acknowledge cycle of an interrupt at `level`.
    fn acknowledge(&mut self, _level: u8) -> Vector {
        Vector::Auto
    }
    /// The `RESET` instruction: the reset line to the card's devices.
    fn reset_devices(&mut self) {}
}

/// Why the processor cannot go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// A bus or address error while stacking a bus or address error, or at reset: halted until
    /// the next reset.
    Halted { pc: u32, addr: u32 },
}

/// Status register bits.
pub mod flag {
    pub const C: u16 = 0x0001;
    pub const V: u16 = 0x0002;
    pub const Z: u16 = 0x0004;
    pub const N: u16 = 0x0008;
    pub const X: u16 = 0x0010;
    /// The interrupt mask, bits 8-10.
    pub const MASK: u16 = 0x0700;
    pub const S: u16 = 0x2000;
    pub const T: u16 = 0x8000;
    /// The bits the 68000 has.
    pub const ALL: u16 = 0xA71F;
}
use flag::*;

/// An exception met inside an instruction.
#[derive(Clone, Copy, Debug)]
enum Exc {
    /// Bus (`true`) or address error at an address; `write`, and whether an instruction fetch.
    Access {
        bus: bool,
        addr: u32,
        write: bool,
        fetch: bool,
    },
    /// A vector taken with the address of the instruction itself stacked (illegal, privilege).
    Fault(u8),
    /// A vector taken with the address of the next instruction stacked (trap, divide, CHK).
    Trap(u8),
}

type R<T> = Result<T, Exc>;

/// Where an operand is, once its address is formed.
#[derive(Clone, Copy)]
enum Loc {
    D(u8),
    A(u8),
    Mem(u32),
    Imm(u32),
}

/// The processor.
#[derive(Clone, Debug)]
pub struct Cpu {
    pub d: [u32; 8],
    /// `a[7]` is the active stack pointer.
    pub a: [u32; 8],
    pub pc: u32,
    pub sr: u16,
    /// The stack pointer not in use: the user's in supervisor state, the supervisor's in user.
    pub other_sp: u32,
    /// After `STOP`, until an interrupt.
    pub stopped: bool,
    /// Halted by a double fault, until [`Cpu::reset`].
    pub halted: Option<Stop>,
    /// Instructions run.
    pub count: u64,
    /// Instructions decoded before, by address: not state (see [`Decoded`]).
    decoded: Decoded,
}

/// The entries of [`Decoded`]: a power of two.
const DECODED: usize = 4096;

/// Instructions decoded before, each with the words it was decoded from, one entry for each
/// address modulo [`DECODED`] halfwords.  An instruction is fetched as before (every word read
/// from the bus, at the same addresses, in the same order); only its decoding is left out
/// while the words read are those it was decoded from.  Not state: a processor without it runs
/// the same.
#[derive(Clone)]
struct Decoded(Box<[Option<Entry>]>);

#[derive(Clone, Copy)]
struct Entry {
    pc: u32,
    words: [u16; 5],
    insn: Insn,
}

impl Default for Decoded {
    fn default() -> Decoded {
        Decoded(vec![None; DECODED].into_boxed_slice())
    }
}

impl std::fmt::Debug for Decoded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} instructions decoded before", self.0.iter().flatten().count())
    }
}

impl Default for Cpu {
    fn default() -> Cpu {
        Cpu::new()
    }
}

impl Cpu {
    /// A processor in supervisor state with interrupts masked; [`Cpu::reset`] loads the stack
    /// pointer and the program counter.
    pub fn new() -> Cpu {
        Cpu {
            d: [0; 8],
            a: [0; 8],
            pc: 0,
            sr: S | MASK,
            other_sp: 0,
            stopped: false,
            halted: None,
            count: 0,
            decoded: Decoded::default(),
        }
    }

    /// Reset: supervisor state, interrupts masked, the stack pointer from address 0 and the
    /// program counter from address 4.
    pub fn reset<B: Bus + ?Sized>(&mut self, bus: &mut B) -> Result<(), Stop> {
        self.set_sr(S | MASK);
        self.stopped = false;
        self.halted = None;
        let fail = |addr| Stop::Halted { pc: 0, addr };
        self.a[7] = bus.read(0, Size::Long).map_err(|_| fail(0))?;
        self.pc = bus.read(4, Size::Long).map_err(|_| fail(4))?;
        Ok(())
    }

    pub fn supervisor(&self) -> bool {
        self.sr & S != 0
    }

    /// The interrupt mask, 0 to 7.
    pub fn mask(&self) -> u8 {
        ((self.sr & MASK) >> 8) as u8
    }

    /// The user stack pointer, whichever state the processor is in.
    pub fn usp(&self) -> u32 {
        if self.supervisor() {
            self.other_sp
        } else {
            self.a[7]
        }
    }

    /// Load the status register; a change of state changes the stack pointer in use.
    pub fn set_sr(&mut self, v: u16) {
        let v = v & ALL;
        if (self.sr ^ v) & S != 0 {
            std::mem::swap(&mut self.a[7], &mut self.other_sp);
        }
        self.sr = v;
    }

    fn set_ccr(&mut self, v: u16) {
        self.sr = (self.sr & 0xFF00) | (v & 0x1F);
    }

    fn flag(&self, f: u16) -> bool {
        self.sr & f != 0
    }

    fn put(&mut self, f: u16, on: bool) {
        if on {
            self.sr |= f;
        } else {
            self.sr &= !f;
        }
    }

    /// N and Z from a result, V and C cleared.
    fn logic_flags(&mut self, v: u32, size: Size) {
        self.put(N, v & size.sign() != 0);
        self.put(Z, v & size.mask() == 0);
        self.put(V | C, false);
    }

    pub fn condition(&self, c: Cond) -> bool {
        let (n, z, v, cy) = (self.flag(N), self.flag(Z), self.flag(V), self.flag(C));
        match c.0 & 15 {
            0 => true,
            1 => false,
            2 => !cy && !z,
            3 => cy || z,
            4 => !cy,
            5 => cy,
            6 => !z,
            7 => z,
            8 => !v,
            9 => v,
            10 => !n,
            11 => n,
            12 => n == v,
            13 => n != v,
            14 => !z && n == v,
            _ => z || n != v,
        }
    }

    // ---- storage ----

    fn read<B: Bus + ?Sized>(&mut self, bus: &mut B, addr: u32, size: Size) -> R<u32> {
        let addr = addr & 0xFF_FFFF;
        if size != Size::Byte && addr & 1 != 0 {
            return Err(Exc::Access {
                bus: false,
                addr,
                write: false,
                fetch: false,
            });
        }
        bus.read(addr, size)
            .map(|v| v & size.mask())
            .map_err(|_| Exc::Access {
                bus: true,
                addr,
                write: false,
                fetch: false,
            })
    }

    fn write<B: Bus + ?Sized>(&mut self, bus: &mut B, addr: u32, size: Size, v: u32) -> R<()> {
        let addr = addr & 0xFF_FFFF;
        if size != Size::Byte && addr & 1 != 0 {
            return Err(Exc::Access {
                bus: false,
                addr,
                write: true,
                fetch: false,
            });
        }
        bus.write(addr, size, v & size.mask())
            .map_err(|_| Exc::Access {
                bus: true,
                addr,
                write: true,
                fetch: false,
            })
    }

    fn push<B: Bus + ?Sized>(&mut self, bus: &mut B, size: Size, v: u32) -> R<()> {
        self.a[7] = self.a[7].wrapping_sub(size.bytes());
        self.write(bus, self.a[7], size, v)
    }

    fn pop<B: Bus + ?Sized>(&mut self, bus: &mut B, size: Size) -> R<u32> {
        let v = self.read(bus, self.a[7], size)?;
        self.a[7] = self.a[7].wrapping_add(size.bytes());
        Ok(v)
    }

    fn index(&self, x: Index) -> u32 {
        let v = if x.reg < 8 {
            self.d[usize::from(x.reg)]
        } else {
            self.a[usize::from(x.reg - 8)]
        };
        (if x.long { v } else { v as u16 as i16 as u32 }).wrapping_add(x.disp as u32)
    }

    /// The address a storage operand names, without the side effect of `(An)+` or `-(An)`.
    fn address(&self, ea: Ea) -> u32 {
        match ea {
            Ea::Ind(r) | Ea::PostInc(r) | Ea::PreDec(r) => self.a[usize::from(r)],
            Ea::Disp(r, d) => self.a[usize::from(r)].wrapping_add(d as u32),
            Ea::Indexed(r, x) => self.a[usize::from(r)].wrapping_add(self.index(x)),
            Ea::Abs(a, _) | Ea::Pc(a) => a,
            Ea::PcIndexed(base, x) => base.wrapping_add(self.index(x)),
            _ => 0,
        }
    }

    /// Form an operand's place, stepping the address register of `(An)+` and `-(An)`: by the
    /// size, and by two for a byte on the stack pointer.
    fn locate(&mut self, ea: Ea, size: Size) -> Loc {
        let step = |r: u8| {
            if r == 7 && size == Size::Byte {
                2
            } else {
                size.bytes()
            }
        };
        match ea {
            Ea::D(r) => Loc::D(r),
            Ea::A(r) => Loc::A(r),
            Ea::Imm(v) => Loc::Imm(v),
            Ea::PostInc(r) => {
                let a = self.a[usize::from(r)];
                self.a[usize::from(r)] = a.wrapping_add(step(r));
                Loc::Mem(a)
            }
            Ea::PreDec(r) => {
                let a = self.a[usize::from(r)].wrapping_sub(step(r));
                self.a[usize::from(r)] = a;
                Loc::Mem(a)
            }
            other => Loc::Mem(self.address(other)),
        }
    }

    fn load<B: Bus + ?Sized>(&mut self, bus: &mut B, loc: Loc, size: Size) -> R<u32> {
        Ok(match loc {
            Loc::D(r) => self.d[usize::from(r)] & size.mask(),
            Loc::A(r) => self.a[usize::from(r)] & size.mask(),
            Loc::Imm(v) => v & size.mask(),
            Loc::Mem(a) => self.read(bus, a, size)?,
        })
    }

    fn store<B: Bus + ?Sized>(&mut self, bus: &mut B, loc: Loc, size: Size, v: u32) -> R<()> {
        match loc {
            Loc::D(r) => {
                let d = &mut self.d[usize::from(r)];
                *d = (*d & !size.mask()) | (v & size.mask());
            }
            Loc::A(r) => self.a[usize::from(r)] = size.extend(v),
            Loc::Imm(_) => {}
            Loc::Mem(a) => self.write(bus, a, size, v)?,
        }
        Ok(())
    }

    fn get<B: Bus + ?Sized>(&mut self, bus: &mut B, ea: Ea, size: Size) -> R<u32> {
        let loc = self.locate(ea, size);
        self.load(bus, loc, size)
    }

    // ---- arithmetic ----

    /// `dst + src + x`, with the flags of an addition; Z is only cleared when `sticky`.
    fn add(&mut self, dst: u32, src: u32, x: bool, size: Size, sticky: bool) -> u32 {
        let (m, s) = (size.mask(), size.sign());
        let wide = u64::from(dst & m) + u64::from(src & m) + u64::from(x);
        let r = wide as u32 & m;
        let carry = wide > u64::from(m);
        self.put(C | X, carry);
        self.put(V, (!(dst ^ src) & (dst ^ r)) & s != 0);
        self.put(N, r & s != 0);
        if sticky {
            if r != 0 {
                self.put(Z, false);
            }
        } else {
            self.put(Z, r == 0);
        }
        r
    }

    /// `dst - src - x`; X is left alone for a compare.
    fn sub(&mut self, dst: u32, src: u32, x: bool, size: Size, sticky: bool, compare: bool) -> u32 {
        let (m, s) = (size.mask(), size.sign());
        let (dst, src) = (dst & m, src & m);
        let r = dst.wrapping_sub(src).wrapping_sub(u32::from(x)) & m;
        let borrow = u64::from(src) + u64::from(x) > u64::from(dst);
        self.put(if compare { C } else { C | X }, borrow);
        self.put(V, ((dst ^ src) & (dst ^ r)) & s != 0);
        self.put(N, r & s != 0);
        if sticky {
            if r != 0 {
                self.put(Z, false);
            }
        } else {
            self.put(Z, r == 0);
        }
        r
    }

    /// Packed decimal `dst + src + X`, a byte.
    fn abcd(&mut self, dst: u32, src: u32) -> u32 {
        let x = u32::from(self.flag(X));
        let mut lo = (dst & 0xF) + (src & 0xF) + x;
        let mut hi = (dst & 0xF0) + (src & 0xF0);
        if lo > 9 {
            lo += 6;
        }
        hi += lo & 0x1F0;
        let carry = hi > 0x90;
        if carry {
            hi += 0x60;
        }
        let r = (hi & 0xF0) | (lo & 0xF);
        self.put(C | X, carry);
        if r != 0 {
            self.put(Z, false);
        }
        self.put(N, r & 0x80 != 0);
        r
    }

    /// Packed decimal `dst - src - X`, a byte.
    fn sbcd(&mut self, dst: u32, src: u32) -> u32 {
        let x = i32::from(self.flag(X));
        let mut lo = (dst & 0xF) as i32 - (src & 0xF) as i32 - x;
        let mut hi = (dst >> 4 & 0xF) as i32 - (src >> 4 & 0xF) as i32;
        if lo < 0 {
            lo += 10;
            hi -= 1;
        }
        let borrow = hi < 0;
        if borrow {
            hi += 10;
        }
        let r = ((hi as u32 & 0xF) << 4) | (lo as u32 & 0xF);
        self.put(C | X, borrow);
        if r != 0 {
            self.put(Z, false);
        }
        self.put(N, r & 0x80 != 0);
        r
    }

    fn shift(&mut self, kind: Shift, left: bool, v: u32, count: u32, size: Size) -> u32 {
        let (m, s) = (size.mask(), size.sign());
        let mut v = v & m;
        let mut carry = false;
        let mut over = false;
        let mut x = self.flag(X);
        for _ in 0..count {
            let out;
            if left {
                out = v & s != 0;
                let fill = match kind {
                    Shift::As | Shift::Ls => 0,
                    Shift::Rox => u32::from(x),
                    Shift::Ro => u32::from(out),
                };
                let n = ((v << 1) | fill) & m;
                over |= (n ^ v) & s != 0;
                v = n;
            } else {
                out = v & 1 != 0;
                let fill = match kind {
                    Shift::As => v & s,
                    Shift::Ls => 0,
                    Shift::Rox => {
                        if x {
                            s
                        } else {
                            0
                        }
                    }
                    Shift::Ro => {
                        if out {
                            s
                        } else {
                            0
                        }
                    }
                };
                v = (v >> 1) | fill;
            }
            carry = out;
            if kind != Shift::Ro {
                x = out;
            }
        }
        if count == 0 {
            // No shift: C is cleared, or takes X for a rotate through it.
            carry = kind == Shift::Rox && x;
        }
        self.put(X, x);
        self.put(C, carry);
        self.put(V, kind == Shift::As && left && over);
        self.put(N, v & s != 0);
        self.put(Z, v == 0);
        v
    }

    // ---- exceptions ----

    /// Stack the six-byte frame and go through a vector.
    fn vector<B: Bus + ?Sized>(&mut self, bus: &mut B, n: u8, return_pc: u32, old_sr: u16) -> R<()> {
        self.push(bus, Size::Long, return_pc)?;
        self.push(bus, Size::Word, u32::from(old_sr))?;
        self.pc = self.read(bus, u32::from(n) * 4, Size::Long)?;
        Ok(())
    }

    /// Enter supervisor state for an exception, trace off; the status register as it was.
    fn enter(&mut self) -> u16 {
        let old = self.sr;
        self.set_sr((old | S) & !T);
        old
    }

    /// Take an exception met at the instruction at `at` whose successor is `next`.
    fn exception<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        e: Exc,
        at: u32,
        next: u32,
        word: u16,
    ) -> Result<(), Stop> {
        let old = self.enter();
        let halted = |pc, addr| Stop::Halted { pc, addr };
        let second = |e: Exc, pc| match e {
            Exc::Access { addr, .. } => halted(pc, addr),
            _ => halted(pc, 0),
        };
        match e {
            Exc::Fault(n) => self.vector(bus, n, at, old).map_err(|e| second(e, at)),
            Exc::Trap(n) => self.vector(bus, n, next, old).map_err(|e| second(e, at)),
            Exc::Access {
                bus: is_bus,
                addr,
                write,
                fetch,
            } => {
                // The fourteen-byte frame: the access's kind, its address, the instruction's
                // first word, the status register and the program counter.
                let function: u16 =
                    (if fetch { 2 } else { 1 }) | (if old & S != 0 { 4 } else { 0 });
                let kind = (word & 0xFFE0) | (if write { 0 } else { 0x10 }) | function;
                let frame = (|| {
                    self.push(bus, Size::Long, next)?;
                    self.push(bus, Size::Word, u32::from(old))?;
                    self.push(bus, Size::Word, u32::from(word))?;
                    self.push(bus, Size::Long, addr)?;
                    self.push(bus, Size::Word, u32::from(kind))?;
                    self.pc = self.read(bus, if is_bus { 8 } else { 12 }, Size::Long)?;
                    Ok(())
                })();
                frame.map_err(|e: Exc| second(e, at))
            }
        }
    }

    /// Offer an interrupt at `level` (1 to 7).  It is taken when the level is above the mask,
    /// or is 7; `true` then.  The device is asked for its vector through the bus.
    pub fn interrupt<B: Bus + ?Sized>(&mut self, bus: &mut B, level: u8) -> Result<bool, Stop> {
        if self.halted.is_some() || level == 0 || (level < 7 && level <= self.mask()) {
            return Ok(false);
        }
        self.stopped = false;
        let old = self.enter();
        self.sr = (self.sr & !MASK) | (u16::from(level.min(7)) << 8);
        let n = match bus.acknowledge(level) {
            Vector::Auto => 24 + level,
            Vector::Number(n) => n,
            Vector::Spurious => 24,
        };
        let pc = self.pc;
        self.vector(bus, n, pc, old).map_err(|e| {
            let stop = Stop::Halted {
                pc,
                addr: if let Exc::Access { addr, .. } = e {
                    addr
                } else {
                    0
                },
            };
            self.halted = Some(stop);
            stop
        })?;
        Ok(true)
    }

    /// A bus error the card signals between instructions, for an access already made (a device
    /// that checks late): the fourteen-byte frame, with the next instruction's address.
    pub fn bus_error<B: Bus + ?Sized>(&mut self, bus: &mut B, addr: u32, write: bool) -> Result<(), Stop> {
        if let Some(stop) = self.halted {
            return Err(stop);
        }
        self.stopped = false;
        let pc = self.pc;
        let word = bus.read(pc & 0xFF_FFFF, Size::Word).unwrap_or(0) as u16;
        let taken = self.exception(bus, Exc::Access { bus: true, addr: addr & 0xFF_FFFF, write, fetch: false }, pc, pc, word);
        if let Err(stop) = taken {
            self.halted = Some(stop);
        }
        taken
    }

    /// The instruction at the program counter, decoded and not run.
    pub fn fetch<B: Bus + ?Sized>(&self, bus: &mut B) -> Insn {
        decode(self.pc, |a| {
            bus.read(a & 0xFF_FFFF, Size::Word).unwrap_or(0) as u16
        })
    }

    /// Run one instruction, taking whatever exception it meets.  A stopped processor does
    /// nothing until an interrupt.
    pub fn step<B: Bus + ?Sized>(&mut self, bus: &mut B) -> Result<(), Stop> {
        if let Some(stop) = self.halted {
            return Err(stop);
        }
        if self.stopped {
            return Ok(());
        }
        let at = self.pc;
        let trace = self.sr & T != 0;
        let mut fault = None;
        let insn = if at & 1 != 0 {
            fault = Some(Exc::Access {
                bus: false,
                addr: at,
                write: false,
                fetch: true,
            });
            decode(at, |_| 0)
        } else {
            self.decode_at(bus, at, &mut fault)
        };
        let next = at.wrapping_add(insn.len);
        self.count += 1;
        let result = match fault {
            Some(e) => Err(e),
            None => {
                self.pc = next;
                self.execute(bus, &insn, next)
            }
        };
        let done = match result {
            Ok(()) if trace && !self.stopped => {
                let pc = self.pc;
                self.exception(bus, Exc::Trap(9), pc, pc, insn.word)
            }
            Ok(()) => Ok(()),
            Err(e) => self.exception(bus, e, at, next, insn.word),
        };
        if let Err(stop) = done {
            self.halted = Some(stop);
        }
        done
    }

    /// The instruction at `at` (even), its words read from the bus one by one as the decoder
    /// asks for them; a fetch the bus refuses leaves its fault in `fault` and reads as 0.
    /// While the words read are those of the instruction decoded at `at` before, that one is
    /// taken; at the first word that differs the rest is decoded afresh, from the words already
    /// read and then the bus, so the bus sees exactly the reads the decoder makes.
    fn decode_at<B: Bus + ?Sized>(&mut self, bus: &mut B, at: u32, fault: &mut Option<Exc>) -> Insn {
        let mut read = |a: u32, fault: &mut Option<Exc>| match bus.read(a & 0xFF_FFFF, Size::Word) {
            Ok(v) => v as u16,
            Err(BusError) => {
                fault.get_or_insert(Exc::Access { bus: true, addr: a & 0xFF_FFFF, write: false, fetch: true });
                0
            }
        };
        let slot = (at as usize >> 1) & (DECODED - 1);
        let mut got = [0u16; 5];
        let mut n = 0;
        if let Some(e) = self.decoded.0[slot].filter(|e| e.pc == at) {
            let words = (e.insn.len / 2) as usize;
            loop {
                got[n] = read(at.wrapping_add(2 * n as u32), fault);
                n += 1;
                if fault.is_some() || got[n - 1] != e.words[n - 1] {
                    break;
                }
                if n == words {
                    return e.insn;
                }
            }
        }
        let mut k = 0;
        let mut words = [0u16; 5];
        let insn = decode(at, |a| {
            let w = if k < n { got[k] } else { read(a, fault) };
            if let Some(slot) = words.get_mut(k) {
                *slot = w;
            }
            k += 1;
            w
        });
        // an instruction that is none is its first word, whatever the decoder read past it
        if fault.is_none() && k <= words.len() && k as u32 * 2 == insn.len {
            self.decoded.0[slot] = Some(Entry { pc: at, words, insn });
        }
        insn
    }

    fn privileged(&self) -> R<()> {
        if self.supervisor() {
            Ok(())
        } else {
            Err(Exc::Fault(8))
        }
    }

    fn execute<B: Bus + ?Sized>(&mut self, bus: &mut B, i: &Insn, next: u32) -> R<()> {
        let size = i.size;
        match i.op {
            Op::Move => {
                let v = self.get(bus, i.src, size)?;
                self.logic_flags(v, size);
                let dst = self.locate(i.dst, size);
                self.store(bus, dst, size, v)?;
            }
            Op::Movea => {
                let v = self.get(bus, i.src, size)?;
                if let Ea::A(r) = i.dst {
                    self.a[usize::from(r)] = size.extend(v);
                }
            }
            Op::Moveq => {
                if let (Ea::Imm(v), Ea::D(r)) = (i.src, i.dst) {
                    self.d[usize::from(r)] = v;
                    self.logic_flags(v, Size::Long);
                }
            }
            Op::Movem(true) => {
                if let Ea::PreDec(r) = i.dst {
                    // From A7 down to D0, at falling addresses; the address register itself is
                    // stored as it was before the instruction.
                    let before = self.a;
                    let mut addr = self.a[usize::from(r)];
                    for n in (0..16).rev().filter(|n| i.ext >> n & 1 != 0) {
                        addr = addr.wrapping_sub(size.bytes());
                        let v = if n < 8 { self.d[n] } else { before[n - 8] };
                        self.write(bus, addr, size, v)?;
                    }
                    self.a[usize::from(r)] = addr;
                } else {
                    let mut addr = self.address(i.dst);
                    for n in (0..16).filter(|n| i.ext >> n & 1 != 0) {
                        let v = if n < 8 { self.d[n] } else { self.a[n - 8] };
                        self.write(bus, addr, size, v)?;
                        addr = addr.wrapping_add(size.bytes());
                    }
                }
            }
            Op::Movem(false) => {
                let mut addr = self.address(i.src);
                for n in (0..16).filter(|n| i.ext >> n & 1 != 0) {
                    // A word is sign-extended into the whole register, data registers too.
                    let v = size.extend(self.read(bus, addr, size)?);
                    if n < 8 {
                        self.d[n] = v;
                    } else {
                        self.a[n - 8] = v;
                    }
                    addr = addr.wrapping_add(size.bytes());
                }
                if let Ea::PostInc(r) = i.src {
                    self.a[usize::from(r)] = addr;
                }
            }
            Op::Movep(to_mem) => {
                let (mem, r) = match (i.src, i.dst) {
                    (Ea::D(r), mem) | (mem, Ea::D(r)) => (mem, usize::from(r)),
                    _ => return Err(Exc::Fault(4)),
                };
                let addr = self.address(mem);
                let n = size.bytes();
                if to_mem {
                    for k in 0..n {
                        let byte = self.d[r] >> (8 * (n - 1 - k)) & 0xFF;
                        self.write(bus, addr.wrapping_add(2 * k), Size::Byte, byte)?;
                    }
                } else {
                    let mut v = 0;
                    for k in 0..n {
                        v = v << 8 | self.read(bus, addr.wrapping_add(2 * k), Size::Byte)?;
                    }
                    self.d[r] = (self.d[r] & !size.mask()) | v;
                }
            }
            Op::Add
            | Op::Sub
            | Op::And
            | Op::Or
            | Op::Eor
            | Op::Addx
            | Op::Subx
            | Op::Abcd
            | Op::Sbcd => {
                let s = self.get(bus, i.src, size)?;
                let dst = self.locate(i.dst, size);
                let d = self.load(bus, dst, size)?;
                let x = self.flag(X);
                let r = match i.op {
                    Op::Add => self.add(d, s, false, size, false),
                    Op::Sub => self.sub(d, s, false, size, false, false),
                    Op::Addx => self.add(d, s, x, size, true),
                    Op::Subx => self.sub(d, s, x, size, true, false),
                    Op::Abcd => self.abcd(d, s),
                    Op::Sbcd => self.sbcd(d, s),
                    op => {
                        let r = match op {
                            Op::And => d & s,
                            Op::Or => d | s,
                            _ => d ^ s,
                        };
                        self.logic_flags(r, size);
                        r
                    }
                };
                self.store(bus, dst, size, r)?;
            }
            Op::Adda | Op::Suba | Op::Cmpa => {
                let s = size.extend(self.get(bus, i.src, size)?);
                if let Ea::A(r) = i.dst {
                    let d = self.a[usize::from(r)];
                    match i.op {
                        Op::Adda => self.a[usize::from(r)] = d.wrapping_add(s),
                        Op::Suba => self.a[usize::from(r)] = d.wrapping_sub(s),
                        _ => {
                            self.sub(d, s, false, Size::Long, false, true);
                        }
                    }
                }
            }
            Op::Addq | Op::Subq => {
                let s = self.get(bus, i.src, size)?;
                if let Ea::A(r) = i.dst {
                    // The whole address register, no flags.
                    let d = self.a[usize::from(r)];
                    self.a[usize::from(r)] = if i.op == Op::Addq {
                        d.wrapping_add(s)
                    } else {
                        d.wrapping_sub(s)
                    };
                } else {
                    let dst = self.locate(i.dst, size);
                    let d = self.load(bus, dst, size)?;
                    let r = if i.op == Op::Addq {
                        self.add(d, s, false, size, false)
                    } else {
                        self.sub(d, s, false, size, false, false)
                    };
                    self.store(bus, dst, size, r)?;
                }
            }
            Op::Cmp | Op::Cmpm => {
                let s = self.get(bus, i.src, size)?;
                let d = self.get(bus, i.dst, size)?;
                self.sub(d, s, false, size, false, true);
            }
            Op::Not | Op::Neg | Op::Negx | Op::Clr | Op::Nbcd => {
                let dst = self.locate(i.dst, size);
                let d = self.load(bus, dst, size)?;
                let x = self.flag(X);
                let r = match i.op {
                    Op::Not => {
                        let r = !d & size.mask();
                        self.logic_flags(r, size);
                        r
                    }
                    Op::Neg => self.sub(0, d, false, size, false, false),
                    Op::Negx => self.sub(0, d, x, size, true, false),
                    Op::Nbcd => self.sbcd(0, d),
                    _ => {
                        self.logic_flags(0, size);
                        0
                    }
                };
                self.store(bus, dst, size, r)?;
            }
            Op::Tst => {
                let v = self.get(bus, i.dst, size)?;
                self.logic_flags(v, size);
            }
            Op::Tas => {
                let dst = self.locate(i.dst, Size::Byte);
                let v = self.load(bus, dst, Size::Byte)?;
                self.logic_flags(v, Size::Byte);
                self.store(bus, dst, Size::Byte, v | 0x80)?;
            }
            Op::Ext => {
                if let Ea::D(r) = i.dst {
                    let d = self.d[usize::from(r)];
                    let v = if size == Size::Word {
                        (d & 0xFFFF_0000) | (d as u8 as i8 as u16 as u32)
                    } else {
                        d as u16 as i16 as u32
                    };
                    self.d[usize::from(r)] = v;
                    self.logic_flags(v, size);
                }
            }
            Op::Swap => {
                if let Ea::D(r) = i.dst {
                    let v = self.d[usize::from(r)].rotate_left(16);
                    self.d[usize::from(r)] = v;
                    self.logic_flags(v, Size::Long);
                }
            }
            Op::Exg => {
                let (a, b) = (
                    self.locate(i.src, Size::Long),
                    self.locate(i.dst, Size::Long),
                );
                let (x, y) = (
                    self.load(bus, a, Size::Long)?,
                    self.load(bus, b, Size::Long)?,
                );
                self.store(bus, a, Size::Long, y)?;
                self.store(bus, b, Size::Long, x)?;
            }
            Op::Bit(bit) => {
                let n = self.get(bus, i.src, Size::Long)? & (size.bits() - 1);
                let dst = self.locate(i.dst, size);
                let d = self.load(bus, dst, size)?;
                self.put(Z, d >> n & 1 == 0);
                let r = match bit {
                    Bit::Tst => return Ok(()),
                    Bit::Chg => d ^ (1 << n),
                    Bit::Clr => d & !(1 << n),
                    Bit::Set => d | (1 << n),
                };
                self.store(bus, dst, size, r)?;
            }
            Op::Shift(kind, left) => {
                let count = match i.src {
                    Ea::None => 1,
                    Ea::Imm(n) => n,
                    other => self.get(bus, other, Size::Long)? & 63,
                };
                let dst = self.locate(i.dst, size);
                let d = self.load(bus, dst, size)?;
                let r = self.shift(kind, left, d, count, size);
                self.store(bus, dst, size, r)?;
            }
            Op::Mulu | Op::Muls => {
                let s = self.get(bus, i.src, Size::Word)?;
                if let Ea::D(r) = i.dst {
                    let d = self.d[usize::from(r)] & 0xFFFF;
                    let v = if i.op == Op::Mulu {
                        d * s
                    } else {
                        (i32::from(d as u16 as i16) * i32::from(s as u16 as i16)) as u32
                    };
                    self.d[usize::from(r)] = v;
                    self.logic_flags(v, Size::Long);
                }
            }
            Op::Divu | Op::Divs => {
                let s = self.get(bus, i.src, Size::Word)?;
                let Ea::D(r) = i.dst else {
                    return Err(Exc::Fault(4));
                };
                let d = self.d[usize::from(r)];
                if s == 0 {
                    return Err(Exc::Trap(5));
                }
                self.put(C, false);
                let fit = if i.op == Op::Divu {
                    let (q, rem) = (d / s, d % s);
                    (q <= 0xFFFF).then_some((q, rem))
                } else {
                    let (d, s) = (i64::from(d as i32), i64::from(s as u16 as i16));
                    let (q, rem) = (d / s, d % s);
                    (-0x8000..=0x7FFF)
                        .contains(&q)
                        .then_some((q as u32 & 0xFFFF, rem as u32 & 0xFFFF))
                };
                match fit {
                    Some((q, rem)) => {
                        self.d[usize::from(r)] = rem << 16 | q;
                        self.put(V, false);
                        self.put(N, q & 0x8000 != 0);
                        self.put(Z, q == 0);
                    }
                    // The quotient does not fit: the register is left, V says so.
                    None => {
                        self.put(V, true);
                        self.put(N, true);
                    }
                }
            }
            Op::Lea => {
                if let Ea::A(r) = i.dst {
                    self.a[usize::from(r)] = self.address(i.src);
                }
            }
            Op::Pea => {
                let a = self.address(i.src);
                self.push(bus, Size::Long, a)?;
            }
            Op::Link => {
                if let (Ea::Imm(d), Ea::A(r)) = (i.src, i.dst) {
                    // The register as it is before the push, the stack pointer included.
                    let v = self.a[usize::from(r)];
                    self.push(bus, Size::Long, v)?;
                    self.a[usize::from(r)] = self.a[7];
                    self.a[7] = self.a[7].wrapping_add(d);
                }
            }
            Op::Unlk => {
                if let Ea::A(r) = i.dst {
                    self.a[7] = self.a[usize::from(r)];
                    let v = self.pop(bus, Size::Long)?;
                    self.a[usize::from(r)] = v;
                }
            }
            Op::Jmp => self.pc = self.address(i.dst),
            Op::Jsr => {
                let target = self.address(i.dst);
                self.push(bus, Size::Long, next)?;
                self.pc = target;
            }
            Op::Bra => self.pc = self.address(i.dst),
            Op::Bsr => {
                self.push(bus, Size::Long, next)?;
                self.pc = self.address(i.dst);
            }
            Op::Bcc(c) => {
                if self.condition(c) {
                    self.pc = self.address(i.dst);
                }
            }
            Op::Dbcc(c) => {
                if !self.condition(c) {
                    if let Ea::D(r) = i.src {
                        let d = self.d[usize::from(r)];
                        let n = (d as u16).wrapping_sub(1);
                        self.d[usize::from(r)] = (d & 0xFFFF_0000) | u32::from(n);
                        if n != 0xFFFF {
                            self.pc = self.address(i.dst);
                        }
                    }
                }
            }
            Op::Scc(c) => {
                let v = if self.condition(c) { 0xFF } else { 0 };
                let dst = self.locate(i.dst, Size::Byte);
                self.store(bus, dst, Size::Byte, v)?;
            }
            Op::Rts => self.pc = self.pop(bus, Size::Long)?,
            Op::Rte => {
                self.privileged()?;
                let sr = self.pop(bus, Size::Word)?;
                let pc = self.pop(bus, Size::Long)?;
                self.set_sr(sr as u16);
                self.pc = pc;
            }
            Op::Rtr => {
                let ccr = self.pop(bus, Size::Word)?;
                self.set_ccr(ccr as u16);
                self.pc = self.pop(bus, Size::Long)?;
            }
            Op::Trap(n) => return Err(Exc::Trap(32 + n)),
            Op::Trapv => {
                if self.flag(V) {
                    return Err(Exc::Trap(7));
                }
            }
            Op::Chk => {
                let bound = self.get(bus, i.src, Size::Word)? as u16 as i16;
                if let Ea::D(r) = i.dst {
                    let v = self.d[usize::from(r)] as u16 as i16;
                    if v < 0 {
                        self.put(N, true);
                        return Err(Exc::Trap(6));
                    }
                    if v > bound {
                        self.put(N, false);
                        return Err(Exc::Trap(6));
                    }
                }
            }
            Op::MoveFromSr => {
                let dst = self.locate(i.dst, Size::Word);
                // The 68000 reads the operand before it writes it.
                self.load(bus, dst, Size::Word)?;
                self.store(bus, dst, Size::Word, u32::from(self.sr))?;
            }
            Op::MoveToSr => {
                self.privileged()?;
                let v = self.get(bus, i.src, Size::Word)?;
                self.set_sr(v as u16);
            }
            Op::MoveToCcr => {
                let v = self.get(bus, i.src, Size::Word)?;
                self.set_ccr(v as u16);
            }
            Op::SrLogic(logic, whole) => {
                if whole {
                    self.privileged()?;
                }
                let Ea::Imm(v) = i.src else {
                    return Err(Exc::Fault(4));
                };
                let v = v as u16;
                let r = match logic {
                    Logic::Or => self.sr | v,
                    Logic::And => self.sr & (v | if whole { 0 } else { 0xFF00 }),
                    Logic::Eor => self.sr ^ v,
                };
                if whole {
                    self.set_sr(r);
                } else {
                    self.set_ccr(r);
                }
            }
            Op::MoveUsp(to_usp) => {
                self.privileged()?;
                if to_usp {
                    if let Ea::A(r) = i.src {
                        self.other_sp = self.a[usize::from(r)];
                    }
                } else if let Ea::A(r) = i.dst {
                    self.a[usize::from(r)] = self.other_sp;
                }
            }
            Op::Nop => {}
            Op::Reset => {
                self.privileged()?;
                bus.reset_devices();
            }
            Op::Stop => {
                self.privileged()?;
                if let Ea::Imm(v) = i.src {
                    self.set_sr(v as u16);
                }
                self.stopped = true;
            }
            Op::Illegal => return Err(Exc::Fault(4)),
            Op::LineA => return Err(Exc::Fault(10)),
            Op::LineF => return Err(Exc::Fault(11)),
        }
        Ok(())
    }
}
