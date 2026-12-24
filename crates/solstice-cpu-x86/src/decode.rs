//! One instruction's bytes to an [`Insn`]: what the disassembler prints and the processor runs.
//!
//! The decoder covers the 8086 and 80186 instruction sets and the 80286's `0F` system group;
//! x87 escapes decode as [`Op::Esc`].  A byte that starts no instruction is [`Op::Invalid`].

use std::fmt;

/// A 16-bit register, by its encoding: AX CX DX BX SP BP SI DI.
pub const R16: [&str; 8] = ["ax", "cx", "dx", "bx", "sp", "bp", "si", "di"];
/// An 8-bit register: AL CL DL BL AH CH DH BH.
pub const R8: [&str; 8] = ["al", "cl", "dl", "bl", "ah", "ch", "dh", "bh"];

/// A segment register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seg {
    Es = 0,
    Cs = 1,
    Ss = 2,
    Ds = 3,
}

impl Seg {
    pub fn of(n: u8) -> Seg {
        [Seg::Es, Seg::Cs, Seg::Ss, Seg::Ds][usize::from(n & 3)]
    }

    pub fn name(self) -> &'static str {
        ["es", "cs", "ss", "ds"][self as usize]
    }
}

/// The base of a memory operand (ModRM r/m with mod != 3), or none (a direct address).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base {
    BxSi,
    BxDi,
    BpSi,
    BpDi,
    Si,
    Di,
    Bp,
    Bx,
    Direct,
}

impl Base {
    fn name(self) -> &'static str {
        ["bx+si", "bx+di", "bp+si", "bp+di", "si", "di", "bp", "bx", ""][self as usize]
    }

    /// Whether the default segment is SS (a BP base).
    pub fn on_stack(self) -> bool {
        matches!(self, Base::BpSi | Base::BpDi | Base::Bp)
    }
}

/// A memory operand: base + displacement in a segment (an override, or the base's default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mem {
    pub base: Base,
    pub disp: u16,
    pub seg: Option<Seg>,
}

impl Mem {
    /// The segment the operand is in.
    pub fn segment(&self) -> Seg {
        self.seg.unwrap_or(if self.base.on_stack() { Seg::Ss } else { Seg::Ds })
    }
}

/// A register or memory operand (ModRM r/m); its width is the instruction's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loc {
    Reg(u8),
    Mem(Mem),
}

/// A source: a location or an immediate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Val {
    Loc(Loc),
    Imm(u16),
}

/// The eight ALU operations of `00`-`3F` and `80`-`83`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alu {
    Add,
    Or,
    Adc,
    Sbb,
    And,
    Sub,
    Xor,
    Cmp,
}

impl Alu {
    fn of(n: u8) -> Alu {
        [Alu::Add, Alu::Or, Alu::Adc, Alu::Sbb, Alu::And, Alu::Sub, Alu::Xor, Alu::Cmp][usize::from(n & 7)]
    }
}

/// The shifts and rotates of `C0`/`C1`/`D0`-`D3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shift {
    Rol,
    Ror,
    Rcl,
    Rcr,
    Shl,
    Shr,
    Sal,
    Sar,
}

/// A shift's count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    One,
    Cl,
    Imm(u8),
}

/// The one-operand group of `F6`/`F7`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unary {
    Not,
    Neg,
    Mul,
    Imul,
    Div,
    Idiv,
}

/// A string operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Str {
    Movs,
    Cmps,
    Stos,
    Lods,
    Scas,
    Ins,
    Outs,
}

/// A repeat prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rep {
    None,
    /// `F3`: REP, or REPE/REPZ on CMPS and SCAS.
    Rep,
    /// `F2`: REPNE/REPNZ.
    Repnz,
}

/// A port: an immediate byte or DX.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Port {
    Imm(u8),
    Dx,
}

/// The flag instructions with no operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    Clc,
    Stc,
    Cmc,
    Cli,
    Sti,
    Cld,
    Std,
}

/// The 80286 system group (`0F 00`, `0F 01`, `0F 06`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    Sldt,
    Str,
    Lldt,
    Ltr,
    Verr,
    Verw,
    Sgdt,
    Sidt,
    Lgdt,
    Lidt,
    Smsw,
    Lmsw,
    Clts,
}

impl System {
    pub fn name(self) -> &'static str {
        match self {
            System::Sldt => "sldt",
            System::Str => "str",
            System::Lldt => "lldt",
            System::Ltr => "ltr",
            System::Verr => "verr",
            System::Verw => "verw",
            System::Sgdt => "sgdt",
            System::Sidt => "sidt",
            System::Lgdt => "lgdt",
            System::Lidt => "lidt",
            System::Smsw => "smsw",
            System::Lmsw => "lmsw",
            System::Clts => "clts",
        }
    }
}

/// An instruction.  Near targets are offsets in CS (the decoder resolved the displacement).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Alu { op: Alu, w: bool, dst: Loc, src: Val },
    Test { w: bool, a: Loc, b: Val },
    Xchg { w: bool, a: Loc, b: Loc },
    Mov { w: bool, dst: Loc, src: Val },
    /// `8E`: a segment register from a word.
    MovToSeg { seg: Seg, src: Loc },
    /// `8C`: a word from a segment register.
    MovFromSeg { dst: Loc, seg: Seg },
    /// `A0`-`A3`: the accumulator and a direct address.
    MovAcc { w: bool, mem: Mem, to_acc: bool },
    Lea { reg: u8, mem: Mem },
    /// LES / LDS.
    LoadFar { seg: Seg, reg: u8, mem: Mem },
    Inc { w: bool, dst: Loc },
    Dec { w: bool, dst: Loc },
    Push(Val),
    PushSeg(Seg),
    Pop(Loc),
    PopSeg(Seg),
    Pusha,
    Popa,
    Pushf,
    Popf,
    Sahf,
    Lahf,
    Shift { op: Shift, w: bool, dst: Loc, count: Count },
    Unary { op: Unary, w: bool, src: Loc },
    /// `69`/`6B`: reg = src * imm.
    Imul3 { reg: u8, src: Loc, imm: u16 },
    Jcc { cond: u8, to: u16 },
    Jmp(u16),
    JmpFar { seg: u16, off: u16 },
    JmpInd(Loc),
    JmpFarInd(Mem),
    Call(u16),
    CallFar { seg: u16, off: u16 },
    CallInd(Loc),
    CallFarInd(Mem),
    Ret(u16),
    RetFar(u16),
    /// LOOPNZ, LOOPZ, LOOP (0, 1, 2).
    Loop { kind: u8, to: u16 },
    Jcxz(u16),
    Int(u8),
    Into,
    Iret,
    String { op: Str, w: bool, rep: Rep, seg: Option<Seg> },
    Cbw,
    Cwd,
    Flag(Flag),
    Hlt,
    Nop,
    Wait,
    Xlat(Option<Seg>),
    Daa,
    Das,
    Aaa,
    Aas,
    Aam(u8),
    Aad(u8),
    Enter { size: u16, level: u8 },
    Leave,
    Bound { reg: u8, mem: Mem },
    In { w: bool, port: Port },
    Out { w: bool, port: Port },
    System { op: System, src: Loc },
    /// An x87 escape (`D8`-`DF`).
    Esc(u8),
    /// A byte, or `0F xx`, that is no instruction.
    Invalid(u8),
}

/// A decoded instruction: its length and what it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Insn {
    pub len: u16,
    pub op: Op,
    /// A LOCK prefix was present (it changes nothing here).
    pub lock: bool,
}

/// Decode the instruction at `ip`; `byte(i)` gives its i-th byte (prefixes included).
pub fn decode(ip: u16, byte: impl Fn(u16) -> u8) -> Insn {
    let mut d = Decoder { ip, at: 0, byte: &byte, seg: None, rep: Rep::None, lock: false };
    let op = d.op();
    Insn { len: d.at, op, lock: d.lock }
}

struct Decoder<'a> {
    ip: u16,
    at: u16,
    byte: &'a dyn Fn(u16) -> u8,
    seg: Option<Seg>,
    rep: Rep,
    lock: bool,
}

impl Decoder<'_> {
    fn u8(&mut self) -> u8 {
        let b = (self.byte)(self.at);
        self.at += 1;
        b
    }

    fn s8(&mut self) -> u16 {
        self.u8() as i8 as i16 as u16
    }

    fn u16(&mut self) -> u16 {
        let lo = self.u8();
        u16::from_le_bytes([lo, self.u8()])
    }

    /// The offset after this instruction plus `d`.
    fn rel(&self, d: u16) -> u16 {
        self.ip.wrapping_add(self.at).wrapping_add(d)
    }

    /// A ModRM byte: (mod, reg, r/m location).
    fn modrm(&mut self) -> (u8, u8, Loc) {
        let m = self.u8();
        let (md, reg, rm) = (m >> 6, (m >> 3) & 7, m & 7);
        if md == 3 {
            return (md, reg, Loc::Reg(rm));
        }
        let base = [Base::BxSi, Base::BxDi, Base::BpSi, Base::BpDi, Base::Si, Base::Di, Base::Bp, Base::Bx][usize::from(rm)];
        let (base, disp) = match md {
            0 if rm == 6 => (Base::Direct, self.u16()),
            0 => (base, 0),
            1 => (base, self.s8()),
            _ => (base, self.u16()),
        };
        (md, reg, Loc::Mem(Mem { base, disp, seg: self.seg }))
    }

    fn mem(&mut self) -> Result<(u8, Mem), u8> {
        match self.modrm() {
            (_, reg, Loc::Mem(m)) => Ok((reg, m)),
            (_, reg, Loc::Reg(_)) => Err(reg),
        }
    }

    fn op(&mut self) -> Op {
        let mut op = self.u8();
        loop {
            match op {
                0x26 | 0x2E | 0x36 | 0x3E => self.seg = Some(Seg::of(op >> 3)),
                0xF2 => self.rep = Rep::Repnz,
                0xF3 => self.rep = Rep::Rep,
                0xF0 => self.lock = true,
                _ => break,
            }
            op = self.u8();
        }
        let w = op & 1 == 1;
        match op {
            0x00..=0x3F if op & 7 < 6 => {
                let alu = Alu::of(op >> 3);
                match op & 7 {
                    0..=3 => {
                        let (_, reg, rm) = self.modrm();
                        let r = Loc::Reg(reg);
                        if op & 2 == 0 {
                            Op::Alu { op: alu, w, dst: rm, src: Val::Loc(r) }
                        } else {
                            Op::Alu { op: alu, w, dst: r, src: Val::Loc(rm) }
                        }
                    }
                    4 => Op::Alu { op: alu, w: false, dst: Loc::Reg(0), src: Val::Imm(u16::from(self.u8())) },
                    _ => Op::Alu { op: alu, w: true, dst: Loc::Reg(0), src: Val::Imm(self.u16()) },
                }
            }
            0x06 | 0x0E | 0x16 | 0x1E => Op::PushSeg(Seg::of(op >> 3)),
            0x07 | 0x17 | 0x1F => Op::PopSeg(Seg::of(op >> 3)),
            0x0F => self.system(),
            0x27 => Op::Daa,
            0x2F => Op::Das,
            0x37 => Op::Aaa,
            0x3F => Op::Aas,
            0x40..=0x47 => Op::Inc { w: true, dst: Loc::Reg(op & 7) },
            0x48..=0x4F => Op::Dec { w: true, dst: Loc::Reg(op & 7) },
            0x50..=0x57 => Op::Push(Val::Loc(Loc::Reg(op & 7))),
            0x58..=0x5F => Op::Pop(Loc::Reg(op & 7)),
            0x60 => Op::Pusha,
            0x61 => Op::Popa,
            0x62 => match self.mem() {
                Ok((reg, mem)) => Op::Bound { reg, mem },
                Err(_) => Op::Invalid(op),
            },
            0x68 => Op::Push(Val::Imm(self.u16())),
            0x6A => Op::Push(Val::Imm(self.s8())),
            0x69 | 0x6B => {
                let (_, reg, src) = self.modrm();
                let imm = if op == 0x69 { self.u16() } else { self.s8() };
                Op::Imul3 { reg, src, imm }
            }
            0x6C | 0x6D => Op::String { op: Str::Ins, w, rep: self.rep, seg: self.seg },
            0x6E | 0x6F => Op::String { op: Str::Outs, w, rep: self.rep, seg: self.seg },
            0x70..=0x7F => {
                let d = self.s8();
                Op::Jcc { cond: op & 0x0F, to: self.rel(d) }
            }
            0x80..=0x83 => {
                let (_, r, dst) = self.modrm();
                let imm = match op {
                    0x81 => self.u16(),
                    0x83 => self.s8(),
                    _ => u16::from(self.u8()),
                };
                Op::Alu { op: Alu::of(r), w, dst, src: Val::Imm(imm) }
            }
            0x84 | 0x85 => {
                let (_, reg, rm) = self.modrm();
                Op::Test { w, a: rm, b: Val::Loc(Loc::Reg(reg)) }
            }
            0x86 | 0x87 => {
                let (_, reg, rm) = self.modrm();
                Op::Xchg { w, a: rm, b: Loc::Reg(reg) }
            }
            0x88..=0x8B => {
                let (_, reg, rm) = self.modrm();
                if op & 2 == 0 {
                    Op::Mov { w, dst: rm, src: Val::Loc(Loc::Reg(reg)) }
                } else {
                    Op::Mov { w, dst: Loc::Reg(reg), src: Val::Loc(rm) }
                }
            }
            0x8C => {
                let (_, reg, rm) = self.modrm();
                Op::MovFromSeg { dst: rm, seg: Seg::of(reg) }
            }
            0x8E => {
                let (_, reg, rm) = self.modrm();
                Op::MovToSeg { seg: Seg::of(reg), src: rm }
            }
            0x8D => match self.mem() {
                Ok((reg, mem)) => Op::Lea { reg, mem },
                Err(_) => Op::Invalid(op),
            },
            0x8F => {
                let (_, _, rm) = self.modrm();
                Op::Pop(rm)
            }
            0x90 => Op::Nop,
            0x91..=0x97 => Op::Xchg { w: true, a: Loc::Reg(0), b: Loc::Reg(op & 7) },
            0x98 => Op::Cbw,
            0x99 => Op::Cwd,
            0x9A => {
                let off = self.u16();
                Op::CallFar { seg: self.u16(), off }
            }
            0x9B => Op::Wait,
            0x9C => Op::Pushf,
            0x9D => Op::Popf,
            0x9E => Op::Sahf,
            0x9F => Op::Lahf,
            0xA0..=0xA3 => {
                let disp = self.u16();
                Op::MovAcc { w, mem: Mem { base: Base::Direct, disp, seg: self.seg }, to_acc: op < 0xA2 }
            }
            0xA4 | 0xA5 => Op::String { op: Str::Movs, w, rep: self.rep, seg: self.seg },
            0xA6 | 0xA7 => Op::String { op: Str::Cmps, w, rep: self.rep, seg: self.seg },
            0xA8 => Op::Test { w: false, a: Loc::Reg(0), b: Val::Imm(u16::from(self.u8())) },
            0xA9 => Op::Test { w: true, a: Loc::Reg(0), b: Val::Imm(self.u16()) },
            0xAA | 0xAB => Op::String { op: Str::Stos, w, rep: self.rep, seg: self.seg },
            0xAC | 0xAD => Op::String { op: Str::Lods, w, rep: self.rep, seg: self.seg },
            0xAE | 0xAF => Op::String { op: Str::Scas, w, rep: self.rep, seg: self.seg },
            0xB0..=0xB7 => Op::Mov { w: false, dst: Loc::Reg(op & 7), src: Val::Imm(u16::from(self.u8())) },
            0xB8..=0xBF => Op::Mov { w: true, dst: Loc::Reg(op & 7), src: Val::Imm(self.u16()) },
            0xC0 | 0xC1 | 0xD0..=0xD3 => {
                let (_, r, dst) = self.modrm();
                let count = match op {
                    0xC0 | 0xC1 => Count::Imm(self.u8()),
                    0xD0 | 0xD1 => Count::One,
                    _ => Count::Cl,
                };
                let sh = [Shift::Rol, Shift::Ror, Shift::Rcl, Shift::Rcr, Shift::Shl, Shift::Shr, Shift::Sal, Shift::Sar][usize::from(r)];
                Op::Shift { op: sh, w, dst, count }
            }
            0xC2 => Op::Ret(self.u16()),
            0xC3 => Op::Ret(0),
            0xC4 | 0xC5 => match self.mem() {
                Ok((reg, mem)) => Op::LoadFar { seg: if op == 0xC4 { Seg::Es } else { Seg::Ds }, reg, mem },
                Err(_) => Op::Invalid(op),
            },
            0xC6 | 0xC7 => {
                let (_, _, dst) = self.modrm();
                let imm = if w { self.u16() } else { u16::from(self.u8()) };
                Op::Mov { w, dst, src: Val::Imm(imm) }
            }
            0xC8 => {
                let size = self.u16();
                Op::Enter { size, level: self.u8() }
            }
            0xC9 => Op::Leave,
            0xCA => Op::RetFar(self.u16()),
            0xCB => Op::RetFar(0),
            0xCC => Op::Int(3),
            0xCD => Op::Int(self.u8()),
            0xCE => Op::Into,
            0xCF => Op::Iret,
            0xD4 => Op::Aam(self.u8()),
            0xD5 => Op::Aad(self.u8()),
            0xD7 => Op::Xlat(self.seg),
            0xD8..=0xDF => {
                self.modrm();
                Op::Esc(op)
            }
            0xE0..=0xE2 => {
                let d = self.s8();
                Op::Loop { kind: op - 0xE0, to: self.rel(d) }
            }
            0xE3 => {
                let d = self.s8();
                Op::Jcxz(self.rel(d))
            }
            0xE4 | 0xE5 => Op::In { w, port: Port::Imm(self.u8()) },
            0xE6 | 0xE7 => Op::Out { w, port: Port::Imm(self.u8()) },
            0xE8 => {
                let d = self.u16();
                Op::Call(self.rel(d))
            }
            0xE9 => {
                let d = self.u16();
                Op::Jmp(self.rel(d))
            }
            0xEA => {
                let off = self.u16();
                Op::JmpFar { seg: self.u16(), off }
            }
            0xEB => {
                let d = self.s8();
                Op::Jmp(self.rel(d))
            }
            0xEC | 0xED => Op::In { w, port: Port::Dx },
            0xEE | 0xEF => Op::Out { w, port: Port::Dx },
            0xF4 => Op::Hlt,
            0xF5 => Op::Flag(Flag::Cmc),
            0xF6 | 0xF7 => {
                let (_, r, src) = self.modrm();
                match r {
                    0 | 1 => {
                        let imm = if w { self.u16() } else { u16::from(self.u8()) };
                        Op::Test { w, a: src, b: Val::Imm(imm) }
                    }
                    _ => Op::Unary {
                        op: [Unary::Not, Unary::Neg, Unary::Mul, Unary::Imul, Unary::Div, Unary::Idiv][usize::from(r - 2)],
                        w,
                        src,
                    },
                }
            }
            0xF8 => Op::Flag(Flag::Clc),
            0xF9 => Op::Flag(Flag::Stc),
            0xFA => Op::Flag(Flag::Cli),
            0xFB => Op::Flag(Flag::Sti),
            0xFC => Op::Flag(Flag::Cld),
            0xFD => Op::Flag(Flag::Std),
            0xFE | 0xFF => {
                let (_, r, rm) = self.modrm();
                match (r, w, rm) {
                    (0, _, _) => Op::Inc { w, dst: rm },
                    (1, _, _) => Op::Dec { w, dst: rm },
                    (2, true, _) => Op::CallInd(rm),
                    (3, true, Loc::Mem(m)) => Op::CallFarInd(m),
                    (4, true, _) => Op::JmpInd(rm),
                    (5, true, Loc::Mem(m)) => Op::JmpFarInd(m),
                    (6, true, _) => Op::Push(Val::Loc(rm)),
                    _ => Op::Invalid(op),
                }
            }
            _ => Op::Invalid(op),
        }
    }

    /// `0F`: the 80286 system group.
    fn system(&mut self) -> Op {
        let sub = self.u8();
        let table: &[Option<System>; 8] = match sub {
            0x00 => &[Some(System::Sldt), Some(System::Str), Some(System::Lldt), Some(System::Ltr), Some(System::Verr), Some(System::Verw), None, None],
            0x01 => &[Some(System::Sgdt), Some(System::Sidt), Some(System::Lgdt), Some(System::Lidt), Some(System::Smsw), None, Some(System::Lmsw), None],
            0x06 => return Op::System { op: System::Clts, src: Loc::Reg(0) },
            _ => return Op::Invalid(0x0F),
        };
        let (_, r, src) = self.modrm();
        match table[usize::from(r)] {
            Some(op) => Op::System { op, src },
            None => Op::Invalid(0x0F),
        }
    }
}

// ---- the disassembler ------------------------------------------------------------------------

fn mem_text(m: &Mem) -> String {
    let pre = m.seg.map_or(String::new(), |s| format!("{}:", s.name()));
    match (m.base, m.disp) {
        (Base::Direct, d) => format!("{pre}[{d:04x}h]"),
        (b, 0) => format!("{pre}[{}]", b.name()),
        (b, d) if (d as i16) < 0 && (d as i16) > -0x80 => format!("{pre}[{}-{:02x}h]", b.name(), (d as i16).unsigned_abs()),
        (b, d) => format!("{pre}[{}+{d:04x}h]", b.name()),
    }
}

fn loc_text(l: &Loc, w: bool) -> String {
    match l {
        Loc::Reg(r) => (if w { R16 } else { R8 })[usize::from(*r)].to_string(),
        Loc::Mem(m) => format!("{} {}", if w { "word" } else { "byte" }, mem_text(m)),
    }
}

fn val_text(v: &Val, w: bool) -> String {
    match v {
        Val::Loc(l) => loc_text(l, w),
        Val::Imm(i) if w => format!("{i:04x}h"),
        Val::Imm(i) => format!("{:02x}h", i & 0xFF),
    }
}

/// The disassembly of `op`, its near targets as offsets in CS (or, with `cs_base`, linear).
pub struct Text<'a> {
    pub op: &'a Op,
    /// Added to near targets: the linear base of CS, so targets print as linear addresses.
    pub cs_base: u32,
}

impl fmt::Display for Text<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let near = |t: u16| format!("{:05x}", self.cs_base + u32::from(t));
        let r16 = |r: u8| R16[usize::from(r)];
        match self.op {
            Op::Alu { op, w, dst, src } => write!(f, "{} {},{}", format!("{op:?}").to_lowercase(), loc_text(dst, *w), val_text(src, *w)),
            Op::Test { w, a, b } => write!(f, "test {},{}", loc_text(a, *w), val_text(b, *w)),
            Op::Xchg { w, a, b } => write!(f, "xchg {},{}", loc_text(a, *w), loc_text(b, *w)),
            Op::Mov { w, dst, src } => write!(f, "mov {},{}", loc_text(dst, *w), val_text(src, *w)),
            Op::MovToSeg { seg, src } => write!(f, "mov {},{}", seg.name(), loc_text(src, true)),
            Op::MovFromSeg { dst, seg } => write!(f, "mov {},{}", loc_text(dst, true), seg.name()),
            Op::MovAcc { w, mem, to_acc } => {
                let a = if *w { "ax" } else { "al" };
                if *to_acc {
                    write!(f, "mov {a},{}", mem_text(mem))
                } else {
                    write!(f, "mov {},{a}", mem_text(mem))
                }
            }
            Op::Lea { reg, mem } => write!(f, "lea {},{}", r16(*reg), mem_text(mem)),
            Op::LoadFar { seg, reg, mem } => write!(f, "l{} {},{}", seg.name(), r16(*reg), mem_text(mem)),
            Op::Inc { w, dst } => write!(f, "inc {}", loc_text(dst, *w)),
            Op::Dec { w, dst } => write!(f, "dec {}", loc_text(dst, *w)),
            Op::Push(v) => write!(f, "push {}", val_text(v, true)),
            Op::PushSeg(s) => write!(f, "push {}", s.name()),
            Op::Pop(l) => write!(f, "pop {}", loc_text(l, true)),
            Op::PopSeg(s) => write!(f, "pop {}", s.name()),
            Op::Pusha => f.write_str("pusha"),
            Op::Popa => f.write_str("popa"),
            Op::Pushf => f.write_str("pushf"),
            Op::Popf => f.write_str("popf"),
            Op::Sahf => f.write_str("sahf"),
            Op::Lahf => f.write_str("lahf"),
            Op::Shift { op, w, dst, count } => {
                let c = match count {
                    Count::One => "1".to_string(),
                    Count::Cl => "cl".to_string(),
                    Count::Imm(n) => n.to_string(),
                };
                write!(f, "{} {},{c}", format!("{op:?}").to_lowercase(), loc_text(dst, *w))
            }
            Op::Unary { op, w, src } => write!(f, "{} {}", format!("{op:?}").to_lowercase(), loc_text(src, *w)),
            Op::Imul3 { reg, src, imm } => write!(f, "imul {},{},{imm:04x}h", r16(*reg), loc_text(src, true)),
            Op::Jcc { cond, to } => {
                const J: [&str; 16] = ["jo", "jno", "jb", "jae", "jz", "jnz", "jbe", "ja", "js", "jns", "jp", "jnp", "jl", "jge", "jle", "jg"];
                write!(f, "{} {}", J[usize::from(*cond)], near(*to))
            }
            Op::Jmp(t) => write!(f, "jmp {}", near(*t)),
            Op::JmpFar { seg, off } => write!(f, "jmp far {seg:04x}:{off:04x}"),
            Op::JmpInd(l) => write!(f, "jmp {}", loc_text(l, true)),
            Op::JmpFarInd(m) => write!(f, "jmp far {}", mem_text(m)),
            Op::Call(t) => write!(f, "call {}", near(*t)),
            Op::CallFar { seg, off } => write!(f, "call far {seg:04x}:{off:04x}"),
            Op::CallInd(l) => write!(f, "call {}", loc_text(l, true)),
            Op::CallFarInd(m) => write!(f, "call far {}", mem_text(m)),
            Op::Ret(0) => f.write_str("ret"),
            Op::Ret(n) => write!(f, "ret {n}"),
            Op::RetFar(0) => f.write_str("retf"),
            Op::RetFar(n) => write!(f, "retf {n}"),
            Op::Loop { kind, to } => write!(f, "{} {}", ["loopnz", "loopz", "loop"][usize::from(*kind)], near(*to)),
            Op::Jcxz(t) => write!(f, "jcxz {}", near(*t)),
            Op::Int(n) => write!(f, "int {n:02x}h"),
            Op::Into => f.write_str("into"),
            Op::Iret => f.write_str("iret"),
            Op::String { op, w, rep, seg } => {
                let r = match (rep, op) {
                    (Rep::None, _) => "",
                    (Rep::Rep, Str::Cmps | Str::Scas) => "repz ",
                    (Rep::Rep, _) => "rep ",
                    (Rep::Repnz, _) => "repnz ",
                };
                let s = seg.map_or(String::new(), |s| format!("{}: ", s.name()));
                write!(f, "{s}{r}{}{}", format!("{op:?}").to_lowercase(), if *w { "w" } else { "b" })
            }
            Op::Cbw => f.write_str("cbw"),
            Op::Cwd => f.write_str("cwd"),
            Op::Flag(fl) => f.write_str(&format!("{fl:?}").to_lowercase()),
            Op::Hlt => f.write_str("hlt"),
            Op::Nop => f.write_str("nop"),
            Op::Wait => f.write_str("wait"),
            Op::Xlat(_) => f.write_str("xlat"),
            Op::Daa => f.write_str("daa"),
            Op::Das => f.write_str("das"),
            Op::Aaa => f.write_str("aaa"),
            Op::Aas => f.write_str("aas"),
            Op::Aam(n) => write!(f, "aam {n:02x}h"),
            Op::Aad(n) => write!(f, "aad {n:02x}h"),
            Op::Enter { size, level } => write!(f, "enter {size:04x}h,{level}"),
            Op::Leave => f.write_str("leave"),
            Op::Bound { reg, mem } => write!(f, "bound {},{}", r16(*reg), mem_text(mem)),
            Op::In { w, port } => write!(f, "in {},{}", if *w { "ax" } else { "al" }, port_text(port)),
            Op::Out { w, port } => write!(f, "out {},{}", port_text(port), if *w { "ax" } else { "al" }),
            Op::System { op: System::Clts, .. } => f.write_str("clts"),
            Op::System { op, src } => write!(f, "{} {}", op.name(), loc_text(src, true)),
            Op::Esc(b) => write!(f, "esc {:x}   ; (x87)", b & 7),
            Op::Invalid(b) => write!(f, "db {b:02x}h"),
        }
    }
}

fn port_text(p: &Port) -> String {
    match p {
        Port::Imm(n) => format!("{n:02x}h"),
        Port::Dx => "dx".to_string(),
    }
}
