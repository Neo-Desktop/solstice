//! The MC68000 instruction decoder, and the text of what it decodes.
//!
//! [`decode`] reads one instruction through a word fetch and returns an [`Insn`]: the operation,
//! its size, a source and a destination operand with their extension words taken, and the
//! length.  A word that is no 68000 instruction decodes as [`Op::Illegal`] (the later
//! processors' additions among them), `Axxx` as [`Op::LineA`] and `Fxxx` as [`Op::LineF`]: the
//! processor takes those three exceptions for them.

use std::fmt;

/// An operand size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Byte,
    Word,
    Long,
}

impl Size {
    pub fn bytes(self) -> u32 {
        match self {
            Size::Byte => 1,
            Size::Word => 2,
            Size::Long => 4,
        }
    }
    pub fn bits(self) -> u32 {
        self.bytes() * 8
    }
    pub fn mask(self) -> u32 {
        match self {
            Size::Byte => 0xFF,
            Size::Word => 0xFFFF,
            Size::Long => 0xFFFF_FFFF,
        }
    }
    pub fn sign(self) -> u32 {
        1 << (self.bits() - 1)
    }
    /// `v` of this size, sign-extended to 32 bits.
    pub fn extend(self, v: u32) -> u32 {
        match self {
            Size::Byte => v as u8 as i8 as u32,
            Size::Word => v as u16 as i16 as u32,
            Size::Long => v,
        }
    }
    fn letter(self) -> char {
        match self {
            Size::Byte => 'b',
            Size::Word => 'w',
            Size::Long => 'l',
        }
    }
}

/// The index part of an indexed operand: a register (0-7 data, 8-15 address), taken as a
/// sign-extended word or whole, and an 8-bit displacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Index {
    pub reg: u8,
    pub long: bool,
    pub disp: i8,
}

/// An operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ea {
    None,
    /// `Dn`
    D(u8),
    /// `An`
    A(u8),
    /// `(An)`
    Ind(u8),
    /// `(An)+`
    PostInc(u8),
    /// `-(An)`
    PreDec(u8),
    /// `d16(An)`
    Disp(u8, i16),
    /// `d8(An,Xn)`
    Indexed(u8, Index),
    /// `(xxx).w` (sign-extended) or `(xxx).l`; `true` for the long form.
    Abs(u32, bool),
    /// `d16(PC)`: the address it names.
    Pc(u32),
    /// `d8(PC,Xn)`: the address of the extension word, the base.
    PcIndexed(u32, Index),
    /// `#imm`
    Imm(u32),
}

/// A condition code, `0` (true) to `15` (less or equal).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cond(pub u8);

const CC: [&str; 16] = [
    "t", "f", "hi", "ls", "cc", "cs", "ne", "eq", "vc", "vs", "pl", "mi", "ge", "lt", "gt", "le",
];

/// A shift or rotate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    As,
    Ls,
    Rox,
    Ro,
}

/// A bit operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bit {
    Tst,
    Chg,
    Clr,
    Set,
}

/// A logical operation on the condition codes or the status register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Logic {
    Or,
    And,
    Eor,
}

/// An operation.  The operands are the instruction's `src` and `dst`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Move,
    Movea,
    Moveq,
    /// Registers to storage (`true`) or back; the mask is `ext`, bit n = register n (D0-D7,
    /// A0-A7), whatever the addressing mode.
    Movem(bool),
    /// To storage (`true`) or from it; `src`/`dst` are the data register and `d16(An)`.
    Movep(bool),
    Add,
    Adda,
    Addq,
    Addx,
    Sub,
    Suba,
    Subq,
    Subx,
    Cmp,
    Cmpa,
    Cmpm,
    And,
    Or,
    Eor,
    Not,
    Neg,
    Negx,
    Clr,
    Tst,
    Tas,
    Ext,
    Swap,
    Exg,
    Bit(Bit),
    /// Left (`true`) or right; `src` is the count (`Imm` or `D`), or `None` for the storage
    /// form, which shifts a word by one.
    Shift(Shift, bool),
    Mulu,
    Muls,
    Divu,
    Divs,
    Abcd,
    Sbcd,
    Nbcd,
    Lea,
    Pea,
    Link,
    Unlk,
    Jmp,
    Jsr,
    /// `dst` is `Abs(target)`.
    Bra,
    Bsr,
    Bcc(Cond),
    Dbcc(Cond),
    Scc(Cond),
    Rts,
    Rte,
    Rtr,
    Trap(u8),
    Trapv,
    Chk,
    MoveFromSr,
    MoveToSr,
    MoveToCcr,
    /// `ORI`/`ANDI`/`EORI` to the condition codes (`false`) or the status register.
    SrLogic(Logic, bool),
    /// `MOVE An,USP` (`true`) or `MOVE USP,An`.
    MoveUsp(bool),
    Nop,
    Reset,
    Stop,
    Illegal,
    LineA,
    LineF,
}

/// One decoded instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insn {
    pub op: Op,
    pub size: Size,
    pub src: Ea,
    pub dst: Ea,
    /// The register mask of `MOVEM`.
    pub ext: u16,
    /// The first word.
    pub word: u16,
    /// Bytes, 2 to 10.
    pub len: u32,
}

struct Reader<'a> {
    fetch: &'a mut dyn FnMut(u32) -> u16,
    at: u32,
}

impl Reader<'_> {
    fn word(&mut self) -> u16 {
        let w = (self.fetch)(self.at);
        self.at = self.at.wrapping_add(2);
        w
    }
    fn long(&mut self) -> u32 {
        let h = self.word();
        u32::from(h) << 16 | u32::from(self.word())
    }
    fn index(&mut self) -> Option<Index> {
        let e = self.word();
        // The 68000 has no scale and no full extension word: bits 10-8 are zero.
        (e & 0x0700 == 0).then_some(Index {
            reg: (e >> 12) as u8,
            long: e & 0x0800 != 0,
            disp: e as u8 as i8,
        })
    }
    /// The operand of a mode and register field, or `None` for a combination that is none.
    fn ea(&mut self, mode: u16, reg: u16, size: Size) -> Option<Ea> {
        let r = reg as u8;
        Some(match mode {
            0 => Ea::D(r),
            1 => Ea::A(r),
            2 => Ea::Ind(r),
            3 => Ea::PostInc(r),
            4 => Ea::PreDec(r),
            5 => Ea::Disp(r, self.word() as i16),
            6 => Ea::Indexed(r, self.index()?),
            _ => match reg {
                0 => Ea::Abs(self.word() as i16 as u32, false),
                1 => Ea::Abs(self.long(), true),
                2 => {
                    let base = self.at;
                    Ea::Pc(base.wrapping_add(self.word() as i16 as u32))
                }
                3 => {
                    let base = self.at;
                    Ea::PcIndexed(base, self.index()?)
                }
                4 => Ea::Imm(match size {
                    Size::Byte => u32::from(self.word() & 0xFF),
                    Size::Word => u32::from(self.word()),
                    Size::Long => self.long(),
                }),
                _ => return None,
            },
        })
    }
}

impl Ea {
    fn is_memory(self) -> bool {
        !matches!(self, Ea::None | Ea::D(_) | Ea::A(_) | Ea::Imm(_))
    }
    /// Storage or a data register that can be written: not an address register, not relative to
    /// the program counter, not immediate.
    fn data_alterable(self) -> bool {
        matches!(self, Ea::D(_)) || self.memory_alterable()
    }
    fn memory_alterable(self) -> bool {
        self.is_memory() && !matches!(self, Ea::Pc(_) | Ea::PcIndexed(..))
    }
    /// An operand that names an address without a side effect.
    fn control(self) -> bool {
        self.is_memory() && !matches!(self, Ea::PostInc(_) | Ea::PreDec(_))
    }
    fn data(self) -> bool {
        !matches!(self, Ea::None | Ea::A(_))
    }
}

fn size2(bits: u16) -> Option<Size> {
    match bits & 3 {
        0 => Some(Size::Byte),
        1 => Some(Size::Word),
        2 => Some(Size::Long),
        _ => None,
    }
}

/// Decode the instruction at `pc`, reading words with `fetch`.
pub fn decode(pc: u32, mut fetch: impl FnMut(u32) -> u16) -> Insn {
    let mut r = Reader {
        fetch: &mut fetch,
        at: pc,
    };
    let w = r.word();
    let (op, size, src, dst, ext) = body(w, &mut r).unwrap_or((
        match w >> 12 {
            0xA => Op::LineA,
            0xF => Op::LineF,
            _ => Op::Illegal,
        },
        Size::Word,
        Ea::None,
        Ea::None,
        0,
    ));
    // An instruction that is none is its first word alone, whatever was read looking at it.
    let len = if matches!(op, Op::Illegal | Op::LineA | Op::LineF) {
        2
    } else {
        r.at.wrapping_sub(pc)
    };
    Insn {
        op,
        size,
        src,
        dst,
        ext,
        word: w,
        len,
    }
}

type Body = (Op, Size, Ea, Ea, u16);

fn body(w: u16, r: &mut Reader) -> Option<Body> {
    let mode = (w >> 3) & 7;
    let reg = w & 7;
    let reg9 = ((w >> 9) & 7) as u8;
    let opmode = (w >> 6) & 7;
    let ok = |cond: bool| cond.then_some(());
    Some(match w >> 12 {
        0x0 => {
            if w & 0x0100 != 0 {
                if mode == 1 {
                    let size = if w & 0x40 != 0 {
                        Size::Long
                    } else {
                        Size::Word
                    };
                    let mem = Ea::Disp(reg as u8, r.word() as i16);
                    let to_mem = w & 0x80 != 0;
                    let (s, d) = if to_mem {
                        (Ea::D(reg9), mem)
                    } else {
                        (mem, Ea::D(reg9))
                    };
                    return Some((Op::Movep(to_mem), size, s, d, 0));
                }
                let bit = [Bit::Tst, Bit::Chg, Bit::Clr, Bit::Set][usize::from((w >> 6) & 3)];
                let size = if mode == 0 { Size::Long } else { Size::Byte };
                let dst = r.ea(mode, reg, Size::Byte)?;
                ok(if bit == Bit::Tst {
                    dst.data()
                } else {
                    dst.data_alterable()
                })?;
                return Some((Op::Bit(bit), size, Ea::D(reg9), dst, 0));
            }
            let kind = (w >> 9) & 7;
            if kind == 4 {
                let bit = [Bit::Tst, Bit::Chg, Bit::Clr, Bit::Set][usize::from((w >> 6) & 3)];
                let n = Ea::Imm(u32::from(r.word() & 0xFF));
                let size = if mode == 0 { Size::Long } else { Size::Byte };
                let dst = r.ea(mode, reg, Size::Byte)?;
                ok(if bit == Bit::Tst {
                    dst.data() && !matches!(dst, Ea::Imm(_))
                } else {
                    dst.data_alterable()
                })?;
                return Some((Op::Bit(bit), size, n, dst, 0));
            }
            let size = size2(w >> 6)?;
            let op = match kind {
                0 => Op::Or,
                1 => Op::And,
                2 => Op::Sub,
                3 => Op::Add,
                5 => Op::Eor,
                6 => Op::Cmp,
                _ => return None,
            };
            if w & 0x3F == 0x3C {
                let logic = match op {
                    Op::Or => Logic::Or,
                    Op::And => Logic::And,
                    Op::Eor => Logic::Eor,
                    _ => return None,
                };
                ok(size != Size::Long)?;
                let imm = Ea::Imm(u32::from(r.word()) & size.mask());
                return Some((
                    Op::SrLogic(logic, size == Size::Word),
                    size,
                    imm,
                    Ea::None,
                    0,
                ));
            }
            let imm = r.ea(7, 4, size)?;
            let dst = r.ea(mode, reg, size)?;
            ok(dst.data_alterable())?;
            (op, size, imm, dst, 0)
        }
        0x1..=0x3 => {
            let size = match w >> 12 {
                1 => Size::Byte,
                3 => Size::Word,
                _ => Size::Long,
            };
            let src = r.ea(mode, reg, size)?;
            let dst = r.ea(opmode, u16::from(reg9), size)?;
            ok(size != Size::Byte || !matches!(src, Ea::A(_)))?;
            if let Ea::A(_) = dst {
                ok(size != Size::Byte)?;
                (Op::Movea, size, src, dst, 0)
            } else {
                ok(dst.data_alterable())?;
                (Op::Move, size, src, dst, 0)
            }
        }
        0x4 => return misc(w, r),
        0x5 => {
            if opmode & 3 == 3 {
                let cond = Cond(((w >> 8) & 15) as u8);
                if mode == 1 {
                    let base = r.at;
                    let target = base.wrapping_add(r.word() as i16 as u32);
                    return Some((
                        Op::Dbcc(cond),
                        Size::Word,
                        Ea::D(reg as u8),
                        Ea::Abs(target, true),
                        0,
                    ));
                }
                let dst = r.ea(mode, reg, Size::Byte)?;
                ok(dst.data_alterable())?;
                return Some((Op::Scc(cond), Size::Byte, Ea::None, dst, 0));
            }
            let size = size2(w >> 6)?;
            let n = Ea::Imm(if reg9 == 0 { 8 } else { u32::from(reg9) });
            let dst = r.ea(mode, reg, size)?;
            ok(dst.data_alterable() || (matches!(dst, Ea::A(_)) && size != Size::Byte))?;
            (
                if w & 0x0100 != 0 { Op::Subq } else { Op::Addq },
                size,
                n,
                dst,
                0,
            )
        }
        0x6 => {
            let base = r.at;
            let d8 = w as u8 as i8;
            let target = base.wrapping_add(if d8 == 0 {
                r.word() as i16 as u32
            } else {
                d8 as u32
            });
            let op = match (w >> 8) & 15 {
                0 => Op::Bra,
                1 => Op::Bsr,
                c => Op::Bcc(Cond(c as u8)),
            };
            (
                op,
                if d8 == 0 { Size::Word } else { Size::Byte },
                Ea::None,
                Ea::Abs(target, true),
                0,
            )
        }
        0x7 => {
            ok(w & 0x0100 == 0)?;
            (
                Op::Moveq,
                Size::Long,
                Ea::Imm(w as u8 as i8 as u32),
                Ea::D(reg9),
                0,
            )
        }
        0x8 | 0xC => {
            let and = w >> 12 == 0xC;
            match opmode {
                3 | 7 => {
                    let src = r.ea(mode, reg, Size::Word)?;
                    ok(src.data())?;
                    let op = match (and, opmode == 7) {
                        (false, false) => Op::Divu,
                        (false, true) => Op::Divs,
                        (true, false) => Op::Mulu,
                        (true, true) => Op::Muls,
                    };
                    (op, Size::Word, src, Ea::D(reg9), 0)
                }
                4 if mode < 2 => {
                    let (s, d) = if mode == 0 {
                        (Ea::D(reg as u8), Ea::D(reg9))
                    } else {
                        (Ea::PreDec(reg as u8), Ea::PreDec(reg9))
                    };
                    (if and { Op::Abcd } else { Op::Sbcd }, Size::Byte, s, d, 0)
                }
                5 | 6 if mode < 2 => {
                    ok(and)?;
                    let (s, d) = match (opmode, mode) {
                        (5, 0) => (Ea::D(reg9), Ea::D(reg as u8)),
                        (5, 1) => (Ea::A(reg9), Ea::A(reg as u8)),
                        (6, 1) => (Ea::D(reg9), Ea::A(reg as u8)),
                        _ => return None,
                    };
                    (Op::Exg, Size::Long, s, d, 0)
                }
                _ => {
                    let size = size2(opmode)?;
                    let ea = r.ea(mode, reg, size)?;
                    let op = if and { Op::And } else { Op::Or };
                    if opmode & 4 != 0 {
                        ok(ea.memory_alterable())?;
                        (op, size, Ea::D(reg9), ea, 0)
                    } else {
                        ok(ea.data())?;
                        (op, size, ea, Ea::D(reg9), 0)
                    }
                }
            }
        }
        0x9 | 0xD => {
            let add = w >> 12 == 0xD;
            match opmode {
                3 | 7 => {
                    let size = if opmode == 7 { Size::Long } else { Size::Word };
                    let src = r.ea(mode, reg, size)?;
                    (
                        if add { Op::Adda } else { Op::Suba },
                        size,
                        src,
                        Ea::A(reg9),
                        0,
                    )
                }
                4..=6 if mode < 2 => {
                    let size = size2(opmode)?;
                    let (s, d) = if mode == 0 {
                        (Ea::D(reg as u8), Ea::D(reg9))
                    } else {
                        (Ea::PreDec(reg as u8), Ea::PreDec(reg9))
                    };
                    (if add { Op::Addx } else { Op::Subx }, size, s, d, 0)
                }
                _ => {
                    let size = size2(opmode)?;
                    let ea = r.ea(mode, reg, size)?;
                    let op = if add { Op::Add } else { Op::Sub };
                    if opmode & 4 != 0 {
                        ok(ea.memory_alterable())?;
                        (op, size, Ea::D(reg9), ea, 0)
                    } else {
                        ok(size != Size::Byte || !matches!(ea, Ea::A(_)))?;
                        (op, size, ea, Ea::D(reg9), 0)
                    }
                }
            }
        }
        0xB => match opmode {
            3 | 7 => {
                let size = if opmode == 7 { Size::Long } else { Size::Word };
                (Op::Cmpa, size, r.ea(mode, reg, size)?, Ea::A(reg9), 0)
            }
            4..=6 => {
                let size = size2(opmode)?;
                if mode == 1 {
                    (Op::Cmpm, size, Ea::PostInc(reg as u8), Ea::PostInc(reg9), 0)
                } else {
                    let dst = r.ea(mode, reg, size)?;
                    ok(dst.data_alterable())?;
                    (Op::Eor, size, Ea::D(reg9), dst, 0)
                }
            }
            _ => {
                let size = size2(opmode)?;
                let src = r.ea(mode, reg, size)?;
                ok(size != Size::Byte || !matches!(src, Ea::A(_)))?;
                (Op::Cmp, size, src, Ea::D(reg9), 0)
            }
        },
        0xE => {
            let left = w & 0x0100 != 0;
            let kinds = [Shift::As, Shift::Ls, Shift::Rox, Shift::Ro];
            if opmode & 3 == 3 {
                ok(w & 0x0800 == 0)?;
                let dst = r.ea(mode, reg, Size::Word)?;
                ok(dst.memory_alterable())?;
                (
                    Op::Shift(kinds[usize::from((w >> 9) & 3)], left),
                    Size::Word,
                    Ea::None,
                    dst,
                    0,
                )
            } else {
                let size = size2(opmode)?;
                let count = if w & 0x20 != 0 {
                    Ea::D(reg9)
                } else {
                    Ea::Imm(if reg9 == 0 { 8 } else { u32::from(reg9) })
                };
                (
                    Op::Shift(kinds[usize::from((w >> 3) & 3)], left),
                    size,
                    count,
                    Ea::D(reg as u8),
                    0,
                )
            }
        }
        _ => return None,
    })
}

/// The `4xxx` instructions.
fn misc(w: u16, r: &mut Reader) -> Option<Body> {
    let mode = (w >> 3) & 7;
    let reg = w & 7;
    let reg9 = ((w >> 9) & 7) as u8;
    let ok = |cond: bool| cond.then_some(());
    let plain = |op| Some((op, Size::Word, Ea::None, Ea::None, 0));
    match w {
        0x4AFC => return None,
        0x4E70 => return plain(Op::Reset),
        0x4E71 => return plain(Op::Nop),
        0x4E72 => {
            return Some((
                Op::Stop,
                Size::Word,
                Ea::Imm(u32::from(r.word())),
                Ea::None,
                0,
            ))
        }
        0x4E73 => return plain(Op::Rte),
        0x4E75 => return plain(Op::Rts),
        0x4E76 => return plain(Op::Trapv),
        0x4E77 => return plain(Op::Rtr),
        _ => {}
    }
    if w & 0x0100 != 0 {
        return match (w >> 6) & 3 {
            3 => {
                let src = r.ea(mode, reg, Size::Long)?;
                ok(src.control())?;
                Some((Op::Lea, Size::Long, src, Ea::A(reg9), 0))
            }
            2 => {
                let src = r.ea(mode, reg, Size::Word)?;
                ok(src.data())?;
                Some((Op::Chk, Size::Word, src, Ea::D(reg9), 0))
            }
            _ => None,
        };
    }
    let size = size2(w >> 6);
    let one = |r: &mut Reader, op, size: Size| {
        let dst = r.ea(mode, reg, size)?;
        dst.data_alterable().then_some((op, size, Ea::None, dst, 0))
    };
    match (w >> 9) & 7 {
        0 => match size {
            Some(s) => one(r, Op::Negx, s),
            None => one(r, Op::MoveFromSr, Size::Word),
        },
        1 => one(r, Op::Clr, size?),
        2 => match size {
            Some(s) => one(r, Op::Neg, s),
            None => {
                let src = r.ea(mode, reg, Size::Word)?;
                ok(src.data())?;
                Some((Op::MoveToCcr, Size::Word, src, Ea::None, 0))
            }
        },
        3 => match size {
            Some(s) => one(r, Op::Not, s),
            None => {
                let src = r.ea(mode, reg, Size::Word)?;
                ok(src.data())?;
                Some((Op::MoveToSr, Size::Word, src, Ea::None, 0))
            }
        },
        4 => match (w >> 6) & 3 {
            0 => one(r, Op::Nbcd, Size::Byte),
            1 if mode == 0 => Some((Op::Swap, Size::Long, Ea::None, Ea::D(reg as u8), 0)),
            1 => {
                let src = r.ea(mode, reg, Size::Long)?;
                ok(src.control())?;
                Some((Op::Pea, Size::Long, src, Ea::None, 0))
            }
            s if mode == 0 => Some((
                Op::Ext,
                if s == 3 { Size::Long } else { Size::Word },
                Ea::None,
                Ea::D(reg as u8),
                0,
            )),
            s => {
                let size = if s == 3 { Size::Long } else { Size::Word };
                let mask = r.word();
                let dst = r.ea(mode, reg, size)?;
                ok(matches!(dst, Ea::PreDec(_)) || (dst.control() && dst.memory_alterable()))?;
                // The predecrement form's mask runs the other way: A7 first.
                let mask = if matches!(dst, Ea::PreDec(_)) {
                    mask.reverse_bits()
                } else {
                    mask
                };
                Some((Op::Movem(true), size, Ea::None, dst, mask))
            }
        },
        5 => match size {
            Some(s) => one(r, Op::Tst, s),
            None => one(r, Op::Tas, Size::Byte),
        },
        6 => {
            ok(w & 0x0080 != 0)?;
            let size = if w & 0x40 != 0 {
                Size::Long
            } else {
                Size::Word
            };
            let mask = r.word();
            let src = r.ea(mode, reg, size)?;
            ok(matches!(src, Ea::PostInc(_)) || src.control())?;
            Some((Op::Movem(false), size, src, Ea::None, mask))
        }
        _ => match (w >> 6) & 3 {
            1 => match (w >> 3) & 7 {
                0 | 1 => Some((Op::Trap((w & 15) as u8), Size::Word, Ea::None, Ea::None, 0)),
                2 => Some((
                    Op::Link,
                    Size::Word,
                    Ea::Imm(r.word() as i16 as u32),
                    Ea::A(reg as u8),
                    0,
                )),
                3 => Some((Op::Unlk, Size::Long, Ea::None, Ea::A(reg as u8), 0)),
                4 => Some((Op::MoveUsp(true), Size::Long, Ea::A(reg as u8), Ea::None, 0)),
                5 => Some((
                    Op::MoveUsp(false),
                    Size::Long,
                    Ea::None,
                    Ea::A(reg as u8),
                    0,
                )),
                _ => None,
            },
            2 | 3 => {
                let dst = r.ea(mode, reg, Size::Long)?;
                ok(dst.control())?;
                Some((
                    if w & 0x40 != 0 { Op::Jmp } else { Op::Jsr },
                    Size::Long,
                    Ea::None,
                    dst,
                    0,
                ))
            }
            _ => None,
        },
    }
}

/// An instruction as text, in Motorola's syntax.
pub struct Text<'a>(pub &'a Insn);

fn reg_name(r: u8) -> String {
    if r < 8 {
        format!("d{r}")
    } else {
        format!("a{}", r - 8)
    }
}

impl fmt::Display for Index {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "{}.{}",
            reg_name(self.reg),
            if self.long { 'l' } else { 'w' }
        )
    }
}

fn signed(v: i32) -> String {
    if v < 0 {
        format!("-${:x}", -i64::from(v))
    } else {
        format!("${v:x}")
    }
}

impl fmt::Display for Ea {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            Ea::None => Ok(()),
            Ea::D(r) => write!(f, "d{r}"),
            Ea::A(r) => write!(f, "a{r}"),
            Ea::Ind(r) => write!(f, "(a{r})"),
            Ea::PostInc(r) => write!(f, "(a{r})+"),
            Ea::PreDec(r) => write!(f, "-(a{r})"),
            Ea::Disp(r, d) => write!(f, "{}(a{r})", signed(i32::from(d))),
            Ea::Indexed(r, x) => write!(f, "{}(a{r},{x})", signed(i32::from(x.disp))),
            Ea::Abs(a, false) => write!(f, "(${:x}).w", a & 0xFF_FFFF),
            Ea::Abs(a, true) => write!(f, "(${a:x}).l"),
            Ea::Pc(a) => write!(f, "${a:x}(pc)"),
            Ea::PcIndexed(base, x) => write!(f, "${:x}(pc,{x})", base.wrapping_add(x.disp as u32)),
            Ea::Imm(v) => write!(f, "#${v:x}"),
        }
    }
}

/// A `MOVEM` mask as register ranges: `d0-d3/a0/a5-a6`.
fn register_list(mask: u16) -> String {
    let mut out: Vec<String> = Vec::new();
    for (base, letter) in [(0, 'd'), (8, 'a')] {
        let mut n = 0;
        while n < 8 {
            if mask >> (base + n) & 1 == 0 {
                n += 1;
                continue;
            }
            let first = n;
            while n < 8 && mask >> (base + n) & 1 != 0 {
                n += 1;
            }
            out.push(if n - 1 == first {
                format!("{letter}{first}")
            } else {
                format!("{letter}{first}-{letter}{}", n - 1)
            });
        }
    }
    out.join("/")
}

impl fmt::Display for Text<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let i = self.0;
        let z = i.size.letter();
        let two = |f: &mut fmt::Formatter, name: &str| write!(f, "{name}.{z} {},{}", i.src, i.dst);
        let one = |f: &mut fmt::Formatter, name: &str| write!(f, "{name}.{z} {}", i.dst);
        let target = |f: &mut fmt::Formatter, name: String| match i.dst {
            Ea::Abs(a, _) => write!(f, "{name} ${a:x}"),
            other => write!(f, "{name} {other}"),
        };
        match i.op {
            Op::Move => two(f, "move"),
            Op::Movea => two(f, "movea"),
            Op::Moveq => write!(
                f,
                "moveq #{},{}",
                signed(match i.src {
                    Ea::Imm(v) => v as i32,
                    _ => 0,
                }),
                i.dst
            ),
            Op::Movem(true) => write!(f, "movem.{z} {},{}", register_list(i.ext), i.dst),
            Op::Movem(false) => write!(f, "movem.{z} {},{}", i.src, register_list(i.ext)),
            Op::Movep(_) => two(f, "movep"),
            Op::Add => two(
                f,
                if matches!(i.src, Ea::Imm(_)) {
                    "addi"
                } else {
                    "add"
                },
            ),
            Op::Adda => two(f, "adda"),
            Op::Addq => two(f, "addq"),
            Op::Addx => two(f, "addx"),
            Op::Sub => two(
                f,
                if matches!(i.src, Ea::Imm(_)) {
                    "subi"
                } else {
                    "sub"
                },
            ),
            Op::Suba => two(f, "suba"),
            Op::Subq => two(f, "subq"),
            Op::Subx => two(f, "subx"),
            Op::Cmp => two(
                f,
                if matches!(i.src, Ea::Imm(_)) {
                    "cmpi"
                } else {
                    "cmp"
                },
            ),
            Op::Cmpa => two(f, "cmpa"),
            Op::Cmpm => two(f, "cmpm"),
            Op::And => two(
                f,
                if matches!(i.src, Ea::Imm(_)) {
                    "andi"
                } else {
                    "and"
                },
            ),
            Op::Or => two(
                f,
                if matches!(i.src, Ea::Imm(_)) {
                    "ori"
                } else {
                    "or"
                },
            ),
            Op::Eor => two(
                f,
                if matches!(i.src, Ea::Imm(_)) {
                    "eori"
                } else {
                    "eor"
                },
            ),
            Op::Not => one(f, "not"),
            Op::Neg => one(f, "neg"),
            Op::Negx => one(f, "negx"),
            Op::Clr => one(f, "clr"),
            Op::Tst => one(f, "tst"),
            Op::Tas => write!(f, "tas {}", i.dst),
            Op::Ext => one(f, "ext"),
            Op::Swap => write!(f, "swap {}", i.dst),
            Op::Exg => write!(f, "exg {},{}", i.src, i.dst),
            Op::Bit(b) => write!(
                f,
                "{} {},{}",
                ["btst", "bchg", "bclr", "bset"][b as usize],
                i.src,
                i.dst
            ),
            Op::Shift(kind, left) => {
                let name = format!(
                    "{}{}",
                    ["as", "ls", "rox", "ro"][kind as usize],
                    if left { 'l' } else { 'r' }
                );
                match i.src {
                    Ea::None => write!(f, "{name}.w {}", i.dst),
                    Ea::Imm(n) => write!(f, "{name}.{z} #{n},{}", i.dst),
                    count => write!(f, "{name}.{z} {count},{}", i.dst),
                }
            }
            Op::Mulu => write!(f, "mulu.w {},{}", i.src, i.dst),
            Op::Muls => write!(f, "muls.w {},{}", i.src, i.dst),
            Op::Divu => write!(f, "divu.w {},{}", i.src, i.dst),
            Op::Divs => write!(f, "divs.w {},{}", i.src, i.dst),
            Op::Abcd => write!(f, "abcd {},{}", i.src, i.dst),
            Op::Sbcd => write!(f, "sbcd {},{}", i.src, i.dst),
            Op::Nbcd => write!(f, "nbcd {}", i.dst),
            Op::Lea => write!(f, "lea {},{}", i.src, i.dst),
            Op::Pea => write!(f, "pea {}", i.src),
            Op::Link => write!(
                f,
                "link {},#{}",
                i.dst,
                signed(match i.src {
                    Ea::Imm(v) => v as i32,
                    _ => 0,
                })
            ),
            Op::Unlk => write!(f, "unlk {}", i.dst),
            Op::Jmp => write!(f, "jmp {}", i.dst),
            Op::Jsr => write!(f, "jsr {}", i.dst),
            Op::Bra => target(f, "bra".into()),
            Op::Bsr => target(f, "bsr".into()),
            Op::Bcc(c) => target(f, format!("b{}", CC[usize::from(c.0)])),
            Op::Dbcc(c) => match i.dst {
                Ea::Abs(a, _) => write!(f, "db{} {},${a:x}", CC[usize::from(c.0)], i.src),
                _ => Ok(()),
            },
            Op::Scc(c) => write!(f, "s{} {}", CC[usize::from(c.0)], i.dst),
            Op::Rts => f.write_str("rts"),
            Op::Rte => f.write_str("rte"),
            Op::Rtr => f.write_str("rtr"),
            Op::Trap(n) => write!(f, "trap #{n}"),
            Op::Trapv => f.write_str("trapv"),
            Op::Chk => write!(f, "chk.w {},{}", i.src, i.dst),
            Op::MoveFromSr => write!(f, "move.w sr,{}", i.dst),
            Op::MoveToSr => write!(f, "move.w {},sr", i.src),
            Op::MoveToCcr => write!(f, "move.w {},ccr", i.src),
            Op::SrLogic(l, sr) => write!(
                f,
                "{}i.{z} {},{}",
                ["or", "and", "eor"][l as usize],
                i.src,
                if sr { "sr" } else { "ccr" }
            ),
            Op::MoveUsp(true) => write!(f, "move.l {},usp", i.src),
            Op::MoveUsp(false) => write!(f, "move.l usp,{}", i.dst),
            Op::Nop => f.write_str("nop"),
            Op::Reset => f.write_str("reset"),
            Op::Stop => write!(f, "stop {}", i.src),
            Op::Illegal | Op::LineA | Op::LineF => write!(f, "dc.w ${:04x}", i.word),
        }
    }
}
