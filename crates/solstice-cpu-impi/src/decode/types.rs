//! The operand types an instruction is decoded into.  Each is the bits the format gives it,
//! named for what the instruction does with them; a raw nibble or byte is kept only where the
//! formats give it no meaning.

use std::fmt;

/// A 4-bit register number.  Which file it names -- B(n), R(n), W(n), F(n) -- is the
/// instruction's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Reg(u8);

impl Reg {
    pub const fn new(n: u8) -> Reg {
        Reg(n & 15)
    }
    /// The register `n` after this one, round the sixteen (a load or store multiple's run).
    pub const fn offset(self, n: usize) -> Reg {
        Reg::new((self.0 as usize + n) as u8)
    }
    pub const fn number(self) -> u8 {
        self.0
    }
    /// The register's index in a register file.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Display for Reg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:X}", self.0)
    }
}

/// The register's number in hex (`{r:X}`), as `Display` prints it.
impl fmt::UpperHex for Reg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::UpperHex::fmt(&self.0, f)
    }
}

/// A byte register r0-rF: the bytes of R8-RF (SC21-9037-03 p.2-5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ByteReg(u8);

impl ByteReg {
    pub const fn new(n: u8) -> ByteReg {
        ByteReg(n & 15)
    }
    /// The register `n` after this one, round the sixteen (a load or store multiple's run).
    pub const fn offset(self, n: usize) -> ByteReg {
        ByteReg::new((self.0 as usize + n) as u8)
    }
    pub const fn number(self) -> u8 {
        self.0
    }
    pub const fn index(self) -> usize {
        self.0 as usize
    }
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Display for ByteReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{:X}", self.0)
    }
}

/// A floating-point register F0-FF: a long float (IEEE double), the short forms rounding their
/// results to single.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FloatReg(u8);

impl FloatReg {
    pub const fn new(n: u8) -> FloatReg {
        FloatReg(n & 15)
    }
    pub const fn number(self) -> u8 {
        self.0
    }
    /// The register's index in the float register file.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Display for FloatReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "F{:X}", self.0)
    }
}

/// A 12-bit displacement from a base register.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Disp(u16);

impl Disp {
    pub const fn new(bits: u16) -> Disp {
        Disp(bits & 0xFFF)
    }
    pub const fn bits(self) -> u16 {
        self.0
    }
}

impl fmt::Display for Disp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:03X}", self.0)
    }
}

/// A storage operand `D(B)`: the displacement added to base register B.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Storage {
    pub base: Reg,
    pub disp: Disp,
}

impl Storage {
    /// The operand in bytes `[hi, lo]` of the instruction: base nibble, then 12 bits.
    pub const fn from_bytes(hi: u8, lo: u8) -> Storage {
        Storage {
            base: Reg::new(hi >> 4),
            disp: Disp::new(((hi & 15) as u16) << 8 | lo as u16),
        }
    }
    /// The operand's 16 bits as the instruction holds them: base nibble, then 12 bits.
    pub const fn bits(self) -> u16 {
        (self.base.number() as u16) << 12 | self.disp.bits()
    }
}

impl fmt::Display for Storage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}(B{})", self.disp, self.base)
    }
}

/// The condition code, 0 to 3.  What each value means is the instruction's; the constructors
/// below are the mappings many instructions share.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cc(u8);

impl Cc {
    /// Condition code `n` (its low 2 bits).
    pub const fn new(n: u8) -> Cc {
        Cc(n & 3)
    }
    pub const fn bits(self) -> u8 {
        self.0
    }
    /// A compare: 0 equal, 1 the first low, 2 the first high.  With `b` zero, the sign of `a`:
    /// 0 zero, 1 negative, 2 positive.
    pub fn compare<T: Ord>(a: T, b: T) -> Cc {
        match a.cmp(&b) {
            std::cmp::Ordering::Equal => Cc(0),
            std::cmp::Ordering::Less => Cc(1),
            std::cmp::Ordering::Greater => Cc(2),
        }
    }
    /// A compare that may be unordered (a float compare): as [`Cc::compare`], 3 unordered.
    pub fn partial(o: Option<std::cmp::Ordering>) -> Cc {
        o.map_or(Cc(3), |o| Cc::compare(o, std::cmp::Ordering::Equal))
    }
    /// A float result (SC21-9037-03 ALF p.10-8): 0 zero, 1 negative, 2 positive, 3 not a number.
    pub fn float(v: f64) -> Cc {
        Cc::partial(v.partial_cmp(&0.0))
    }
    /// A logical add or subtract: 2 when it carried out, plus 1 when the result is not zero.
    pub const fn logical(carry: bool, nonzero: bool) -> Cc {
        Cc((carry as u8) << 1 | nonzero as u8)
    }
    /// The condition code as a TDE's or CRE's status word holds it: one bit of four, CC 0 = 8,
    /// CC 3 = 1 (SC21 p.5-5).
    pub const fn to_status(self) -> u8 {
        8 >> self.0
    }
    /// The condition code a status word's low nibble holds ([`Cc::to_status`]).
    pub const fn from_status(st: u8) -> Cc {
        Cc(match st & 15 {
            8 => 0,
            4 => 1,
            2 => 2,
            _ => 3,
        })
    }
}

impl fmt::Display for Cc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A 4-bit condition-code mask (BC's `m`): bit 3 - CC selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mask(u8);

impl Mask {
    pub const fn new(bits: u8) -> Mask {
        Mask(bits & 15)
    }
    pub const fn bits(self) -> u8 {
        self.0
    }
    /// Whether condition code `cc` is selected by the mask.
    pub const fn admits(self, cc: Cc) -> bool {
        (self.0 >> (3 - cc.0)) & 1 == 1
    }
}

impl fmt::Display for Mask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "m{:X}", self.0)
    }
}

/// A B0-relative code offset: the branch target's 16 bits, in the 64 KB page B0 names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Target(u16);

impl Target {
    pub const fn new(offset: u16) -> Target {
        Target(offset)
    }
    pub const fn offset(self) -> u16 {
        self.0
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@{:04X}", self.0)
    }
}

/// A jump byte: the unsigned distance from the instruction after this one (JC, JBN, JBF).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Jump(u8);

impl Jump {
    pub const fn new(bytes: u8) -> Jump {
        Jump(bytes)
    }
    pub const fn bytes(self) -> u8 {
        self.0
    }
}

impl fmt::Display for Jump {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "+{:02X}", self.0)
    }
}

/// An 8-bit immediate (a byte to compare, a bit mask to test, a fill byte).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Imm8(u8);

impl Imm8 {
    pub const fn new(v: u8) -> Imm8 {
        Imm8(v)
    }
    pub const fn value(self) -> u8 {
        self.0
    }
}

impl fmt::Display for Imm8 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02X}", self.0)
    }
}

/// A 16-bit immediate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Imm16(u16);

impl Imm16 {
    pub const fn new(v: u16) -> Imm16 {
        Imm16(v)
    }
    pub const fn value(self) -> u16 {
        self.0
    }
    pub const fn signed(self) -> i16 {
        self.0 as i16
    }
}

impl fmt::Display for Imm16 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04X}", self.0)
    }
}

/// A 4-bit immediate: an option, selector or modifier nibble whose meaning is the
/// instruction's (SENDM's options, SCAN's modifiers, STSTS's x).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Imm4(u8);

impl Imm4 {
    pub const fn new(v: u8) -> Imm4 {
        Imm4(v & 15)
    }
    pub const fn value(self) -> u8 {
        self.0
    }
}

impl fmt::Display for Imm4 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:X}", self.0)
    }
}

/// A shift's count nibble (SLL, SRL, SLA, SRA): the register shifts by `value` + 1 bits
/// (SC21-9037-03 p.10-358).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShiftCount(u8);

impl ShiftCount {
    pub const fn new(v: u8) -> ShiftCount {
        ShiftCount(v & 15)
    }
    /// The nibble as the instruction holds it; the shift is one more.
    pub const fn value(self) -> u8 {
        self.0
    }
}

impl fmt::Display for ShiftCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:X}", self.0)
    }
}

/// A load or store multiple's count nibble (LM, STM, LMH, STMH, LMB, STMB): the run covers
/// the named register and the `value` after it, round the sixteen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RegCount(u8);

impl RegCount {
    pub const fn new(v: u8) -> RegCount {
        RegCount(v & 15)
    }
    /// The nibble as the instruction holds it: the registers after the first.
    pub const fn value(self) -> u8 {
        self.0
    }
}

impl fmt::Display for RegCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:X}", self.0)
    }
}

/// A 32-bit immediate (CALWI's bytes 2-5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Imm32(u32);

impl Imm32 {
    pub const fn new(v: u32) -> Imm32 {
        Imm32(v)
    }
    pub const fn value(self) -> u32 {
        self.0
    }
}

impl fmt::Display for Imm32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:08X}", self.0)
    }
}

/// An SS instruction's L byte: the operand is L+1 bytes long.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Length(u8);

impl Length {
    pub const fn new(l: u8) -> Length {
        Length(l)
    }
    /// The byte as the instruction holds it (L).
    pub const fn byte(self) -> u8 {
        self.0
    }
    /// The bytes the operand covers, L+1.
    pub const fn count(self) -> u64 {
        self.0 as u64 + 1
    }
}

impl fmt::Display for Length {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "L{:02X}", self.0)
    }
}

/// An SS instruction's L byte as two lengths (AP, CP, CVZP, AC...): L1 in the high nibble
/// for the first operand, L2 in the low for the second, each operand L+1 units (bytes, or
/// digits for the checked conversions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Lengths(u8);

impl Lengths {
    pub const fn new(l: u8) -> Lengths {
        Lengths(l)
    }
    /// The byte as the instruction holds it (L1 L2).
    pub const fn byte(self) -> u8 {
        self.0
    }
    /// L1, the first operand's nibble.
    pub const fn l1(self) -> usize {
        (self.0 >> 4) as usize
    }
    /// L2, the second operand's nibble.
    pub const fn l2(self) -> usize {
        (self.0 & 15) as usize
    }
    /// The units the first operand covers, L1 + 1.
    pub const fn first(self) -> usize {
        self.l1() + 1
    }
    /// The units the second operand covers, L2 + 1.
    pub const fn second(self) -> usize {
        self.l2() + 1
    }
}

impl fmt::Display for Lengths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "L{:02X}", self.0)
    }
}

/// LVT's pointer-type mask (the e nibble): system 8, instruction 4, space 2, data 1
/// (SC21-9037-03 p.10-253).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TypeMask(u8);

impl TypeMask {
    pub const fn new(bits: u8) -> TypeMask {
        TypeMask(bits & 15)
    }
    pub const fn bits(self) -> u8 {
        self.0
    }
    /// Whether a pointer of type `t` is allowed by the mask.
    pub const fn admits(self, t: PointerType) -> bool {
        (8 >> t.bits()) & self.0 != 0
    }
}

impl fmt::Display for TypeMask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "t{:X}", self.0)
    }
}

/// A pointer type as CALLI's and STST's r1 nibble gives it (its high 2 bits): 0 system,
/// 1 instruction, 2 space, 3 data (SC21-9037-03 p.10-368).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointerType {
    System,
    Instruction,
    Space,
    Data,
}

impl PointerType {
    pub const fn from_bits(t: u8) -> PointerType {
        match t & 3 {
            0 => PointerType::System,
            1 => PointerType::Instruction,
            2 => PointerType::Space,
            _ => PointerType::Data,
        }
    }
    /// The type's 2 bits, as a pointer's first byte carries them (bits 0-1).
    pub const fn bits(self) -> u8 {
        match self {
            PointerType::System => 0,
            PointerType::Instruction => 1,
            PointerType::Space => 2,
            PointerType::Data => 3,
        }
    }
}
