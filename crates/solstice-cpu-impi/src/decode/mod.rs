//! The IMPI instruction decoder.
//!
//! **Length** comes from the first byte alone, as on the System/38 (SC21-9037-03 p.2-14):
//! opcodes `00-3F` are 2 bytes, `40-9F` 4 bytes, `A0-FF` 6 bytes; the AS/400 additions keep
//! the rule.
//!
//! **Opcodes**: [`opdef`] gives one [`OpDef`] for every first byte, with its status:
//! the S/38 assignments of SC21-9037 App. B, the AS/400 additions as far as their use
//! establishes them, and the bytes that are not instructions.  Eighteen first
//! bytes are *extended* opcodes ([`OpDef::extended`]) whose meaning is completed by an extender nibble (`0D 0E 51 5A
//! 6D 71 78 79 80 83 91 9F A1 AE BE CE EC ED`; `9F` on the AS/400 only, the System/38's ALHBL taking none); [`Insn::name`] resolves it, and an unassigned extender
//! resolves to `None` -- the instruction is then `UNKNOWN(bytes)` and the interpreter traps.
//!
//! The decoder never guesses: an operand layout that is not established is still decoded
//! (the bytes are kept), but [`Insn::known`] is false for it.
//!
//! [`Instruction`] is the decoded form the processor executes and the named disassembly
//! prints: the bytes ([`Insn`]) and what they are ([`Op`]), one variant per instruction family
//! with the family's typed operands ([`types`]); `Op::Unassigned` for the bytes no family decodes.

pub mod binary;
pub mod branch;
pub mod busio;
pub mod character;
pub mod clock;
pub mod decimal;
pub mod float;
pub mod hold;
pub mod linkage;
pub mod pointer;
pub mod queue;
pub mod translate;
pub mod types;

use binary::Binary;
use branch::Branch;
use busio::Busio;
use character::Character;
use clock::Clock;
use decimal::Decimal;
use float::Float;
use hold::Hold;
use linkage::Linkage;
use pointer::Pointer;
use queue::Queue;
use translate::Translate;

/// What an opcode (or opcode + extender) is to this processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    /// Assigned by the System/38 manual (SC21-9037-03 App. B); executed as the manual gives it.
    Documented,
    /// An AS/400 addition the manual does not describe; executed as the licensed internal code
    /// uses it, the behaviour the manual leaves open chosen here.
    Undocumented,
    /// No meaning defined: neither the manual nor this processor gives the byte one; executing
    /// it stops the run as UNIMPLEMENTED.
    Undefined,
    /// Not an instruction: reserved on the S/38 and, where it occurs, zero fill, trap
    /// halfwords or data (`00`, `40`, `FF`).
    NotInstruction,
}

/// Operand layout: the formats of the architected listing
/// (`RR RRn RI RIb RIj RIjb RS SI SI6 SIb SS SIF SIX CALLI`); `Unassigned` is an opcode the
/// listing's table leaves out, printed generically by length.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    /// `op r1 r2` (or `op r1 e`): 2 bytes.
    Rr,
    /// `op n8`: SVLM, SVL0 (an 8-bit SVL index).
    Rrn,
    /// `op r1 e i16`.
    Ri,
    /// `op r1 m d16`: BC (mask), BU, BAL (link register), BCT (count register).
    Rib,
    /// `op x m j8` with the jump byte in byte 3: JC.
    Rij,
    /// `op r1 x mask8 j8`: JBN, JBF.
    Rijb,
    /// `op r1 e b2 d2`.
    Rs,
    /// `op i8 b1 d1`: 4 bytes.
    Si,
    /// `op x b1 d1 i16`: 6 bytes (AHI, CHI, MVHI, ALHI, CLHI).
    Si6,
    /// `op i8 b1 d1 d16`: compare/test and branch (CBIBE, CBIBN, TMBIBZ, TMBIBO).
    Sib,
    /// `op l b1 d1 b2 d2`.
    Ss,
    /// `op l b1 d1 i8 x`: MVBIP, the fill byte in byte 4 (SC21-9037-03 p.10-271, format SI).
    Sif,
    /// `op B1 b2 d2 i16`: CSA (p.10-94, format SI): B1 += (halfword at D2(B2) - 1) * I3.
    Six,
    /// `op i b1 d1 d16`: CALLI.
    Calli,
    /// Not in the architected listing's table: printed by length as `?XX`.
    Unassigned,
}

/// One first byte's definition.
#[derive(Clone, Copy, Debug)]
pub struct OpDef {
    /// The architected listing's mnemonic for the byte (`None` = it prints `?XX`).
    pub listed: Option<&'static str>,
    /// The format the architected listing prints it in.
    pub fmt: Format,
    /// The mnemonic this crate names it by: the S/38 mnemonic, this crate's name for an AS/400
    /// addition (no public manual gives IBM's AS/400 IMPI mnemonics), or `extXX` for an
    /// extended opcode (resolved by [`Insn::name`]).
    pub name: &'static str,
    pub status: Status,
    /// An extended opcode: the extender nibble in byte 1 completes its meaning, and
    /// [`Insn::name`] resolves it.
    pub extended: bool,
}

/// The instruction length the first byte implies (SC21-9037-03 p.2-14).
#[inline]
pub fn ilen(op: u8) -> usize {
    if op < 0x40 {
        2
    } else if op < 0xA0 {
        4
    } else {
        6
    }
}

/// The definition of a first byte.
pub fn opdef(op: u8) -> OpDef {
    use Format::*;
    use Status::*;
    // an architected-listing entry: mnemonic, listed format (= layout), documented
    let s38 = |mn: &'static str, fmt: Format| OpDef {
        listed: Some(mn),
        fmt,
        name: mn,
        status: Documented,
        extended: false,
    };
    // not in the architected listing's table: an AS/400 addition (or nothing)
    let add = |name: &'static str, status: Status| OpDef {
        listed: None,
        fmt: Unassigned,
        name,
        status,
        extended: false,
    };
    let unk = || OpDef {
        listed: None,
        fmt: Unassigned,
        name: "?",
        status: Undefined,
        extended: false,
    };
    // an extended opcode: its definition is the family's, resolved by the extender
    let ext = |d: OpDef| OpDef { extended: true, ..d };
    match op {
        0x00 => OpDef { status: NotInstruction, ..unk() },
        0x01 => s38("SLL", Rr),
        0x02 => s38("SRL", Rr),
        0x03 => s38("SLA", Rr),
        0x04 => s38("SRA", Rr),
        0x0D => ext(s38("ext0D", Rr)),
        0x0E => ext(add("ext0E", Undocumented)),
        0x10 => s38("ALBR", Rr),
        0x11 => s38("SLBR", Rr),
        0x12 => s38("CLBR", Rr),
        0x13 => s38("TMBR", Rr),
        0x14 => s38("LBR", Rr),
        0x15 => s38("LR", Rr),
        0x16 => add("MWR", Undocumented),
        0x17 => add("DWR", Undocumented),
        0x18 => s38("NBR", Rr),
        0x19 => s38("OBR", Rr),
        0x1A => s38("XBR", Rr),
        0x1B => s38("STACK", Rr),
        0x1D => OpDef {
            name: "OWR",
            status: Undocumented,
            ..s38("MVMC", Rr)
        },
        0x1E => s38("BI", Rr),
        0x1F => s38("SVLM", Rrn),
        0x20 => s38("AHR", Rr),
        0x21 => s38("SHR", Rr),
        0x22 => s38("CHR", Rr),
        0x23 => s38("CLAR", Rr),
        0x24 => s38("LHR", Rr),
        0x25 => s38("LPDEAR", Rr),
        0x26 => add("ADDRW", Undocumented),
        0x28 => s38("NHR", Rr),
        0x29 => s38("OHR", Rr),
        0x2A => s38("XHR", Rr),
        0x2B => s38("UNSTK", Rr),
        0x2E => s38("BR", Rr),
        0x2F => s38("BRL", Rr),
        0x30 => s38("ALHR", Rr),
        0x31 => s38("SLHR", Rr),
        0x32 => s38("CLHR", Rr),
        0x33 => add("AWR", Undocumented),
        0x34 => add("SWR", Undocumented),
        0x35 => add("CWR", Undocumented),
        0x36 => s38("SCB", Rr),
        0x3E => s38("SVX", Rr),
        0x3F => s38("SVL0", Rrn),
        0x40 => OpDef { status: NotInstruction, ..unk() },
        0x42 => s38("CLBRI", Ri),
        0x43 => s38("ALBRI", Ri),
        0x44 => s38("LBRI", Ri),
        0x46 => s38("GHRF", Rs),
        0x47 => s38("FHRF", Rs),
        0x48 => s38("NBRI", Ri),
        0x49 => s38("OBRI", Ri),
        0x4A => s38("XBRI", Ri),
        0x4B => s38("SACM", Si),
        0x4C => s38("CAL", Rs),
        0x4D => s38("CALH", Rs),
        0x4E => s38("JC", Rij),
        0x4F => s38("BAL", Rib),
        0x50 => s38("AHRI", Ri),
        0x51 => ext(add("ext51", Undocumented)),
        0x52 => s38("CHRI", Ri),
        0x53 => s38("LA", Rs),
        0x54 => s38("LHRI", Ri),
        0x56 => s38("GHR", Rs),
        0x57 => s38("FHR", Rs),
        0x58 => s38("NHRI", Ri),
        0x59 => s38("OHRI", Ri),
        0x5A => ext(OpDef {
            name: "ext5A",
            ..s38("XHRI", Ri)
        }),
        0x5B => s38("SVLM1", Si),
        0x5C => s38("CALHI", Ri),
        0x5D => s38("SVL1", Si),
        0x5E => s38("JBN", Rijb),
        0x5F => s38("JBF", Rijb),
        0x60 => s38("ALHRI", Ri),
        0x61 => s38("SLHCT", Rs),
        0x62 => s38("CLHRI", Ri),
        0x63 => s38("EDPD", Rs),
        0x64 => s38("LVT", Rs),
        0x65 => s38("STST", Rs),
        0x66 => s38("SENDC", Si),
        0x67 => s38("RECC", Si),
        0x68 => s38("SENDM", Rs),
        0x69 => s38("SENDMW", Rs),
        0x6A => s38("SETIT", Si),
        0x6B => add("SVL0C", Undocumented),
        0x6C => s38("EQM", Rs),
        0x6D => ext(s38("ext6D", Rs)),
        0x6E => s38("BC", Rib),
        0x6F => s38("BU", Rib),
        0x71 => ext(s38("ext71", Rs)),
        0x72 => s38("TRIM", Si),
        0x74 => s38("LB", Rs),
        0x75 => s38("LMB", Rs),
        0x76 => s38("STB", Rs),
        0x77 => s38("STMB", Rs),
        0x78 => ext(add("ext78", Undocumented)),
        0x79 => ext(s38("ext79", Rs)),
        0x7D => s38("CSH", Rs),
        0x7E => s38("EX", Rs),
        0x7F => s38("BCNX", Rs),
        0x80 => ext(s38("ext80", Rs)),
        0x83 => ext(s38("ext83", Rs)),
        0x84 => s38("LH", Rs),
        0x85 => s38("LMH", Rs),
        0x86 => s38("STH", Rs),
        0x87 => s38("STMH", Rs),
        0x88 => add("LW3", Undocumented),
        0x89 => add("STW3", Undocumented),
        0x8A => add("CALX", Undocumented),
        0x8B => add("CALXW", Undocumented),
        0x8C => s38("STIT", Si),
        0x8D => add("CALHIL", Undocumented),
        0x8E => s38("BCT", Rib),
        0x8F => s38("BALL", Rs),
        0x90 => s38("ALH", Rs),
        0x91 => ext(s38("ext91", Rs)),
        0x92 => s38("CLH", Rs),
        0x93 => s38("LSOP", Rs),
        0x94 => s38("L", Rs),
        0x95 => s38("LM", Rs),
        0x96 => s38("ST", Rs),
        0x97 => s38("STM", Rs),
        0x98 => s38("NBI", Si),
        0x99 => s38("OBI", Si),
        0x9A => s38("XBI", Si),
        0x9B => s38("MVBI", Si),
        0x9C => s38("CLBI", Si),
        0x9D => s38("TMBI", Si),
        0x9E => s38("BCN", Rs),
        // the System/38's ALHBL; on the AS/400 extended (BALTN, BTF)
        0x9F => ext(s38("ALHBL", Rs)),
        0xA0 => s38("AHI", Si6),
        0xA1 => ext(add("extA1", Undocumented)),
        0xA2 => s38("CHI", Si6),
        0xA4 => s38("EXTAG", Ss),
        0xA5 => s38("INTAG", Ss),
        0xA8 => s38("FNC2", Ss),
        0xA9 => add("SCANR", Undocumented),
        0xAA => add("FILLR", Undocumented),
        0xAB => s38("MVHI", Si6),
        0xAC => s38("MVBIP", Sif),
        0xAD => s38("CSA", Six),
        0xAE => ext(s38("extAE", Ss)),
        0xAF => s38("CSACH", Ss),
        0xB0 => s38("ALHI", Si6),
        0xB1 => add("CALWI", Undocumented),
        0xB2 => s38("CLHI", Si6),
        0xB4 => s38("MVAST", Ss),
        0xB5 => s38("MVCAT", Ss),
        0xB9 => unk(),
        0xBA => s38("MVNN", Ss),
        0xBB => s38("MVNZ", Ss),
        0xBC => s38("MVZN", Ss),
        0xBD => s38("MVZZ", Ss),
        0xBE => ext(s38("extBE", Ss)),
        0xBF => s38("CSAC", Ss),
        0xC0 => s38("AC", Ss),
        0xC1 => s38("SC", Ss),
        0xC2 => s38("CC", Ss),
        0xC3 => s38("ALC", Ss),
        0xC4 => s38("SLC", Ss),
        0xC5 => s38("CLC", Ss),
        0xC6 => s38("ZAC", Ss),
        0xC8 => s38("NC", Ss),
        0xC9 => s38("OC", Ss),
        0xCA => s38("XC", Ss),
        0xCB => s38("MVC", Ss),
        0xCC => s38("TR", Ss),
        0xCD => s38("TRT", Ss),
        0xCE => ext(s38("extCE", Ss)),
        0xCF => s38("SCAN", Ss),
        0xD0 => s38("CBIBE", Sib),
        0xD1 => s38("CBIBN", Sib),
        0xD2 => add("CVZPX", Undocumented),
        0xD3 => add("SRPX", Undocumented),
        0xD4 => add("ZAPX", Undocumented),
        0xD6 => s38("CVZPB", Ss),
        0xD8 => s38("HWA", Ss),
        0xD9 => s38("RECM", Ss),
        0xDA => s38("DQM", Ss),
        0xDB => s38("MVCR", Ss),
        0xDC => s38("MHS", Ss),
        0xDD => s38("DHS", Ss),
        0xDF => s38("SVL2", Ss),
        0xE0 => s38("TMBIBZ", Sib),
        0xE1 => s38("TMBIBO", Sib),
        0xE5 => s38("CVPZC", Ss),
        0xE6 => s38("CVZPC", Ss),
        0xE8 => s38("PPR", Ss),
        0xE9 => s38("CLCR", Ss),
        0xEA => s38("CLCL", Ss),
        0xEB => s38("MVCL", Ss),
        0xEC => ext(s38("extEC", Ss)),
        0xED => ext(s38("extED", Ss)),
        0xEE => add("EE", Undocumented),
        0xEF => s38("CALLI", Calli),
        0xF0 => s38("AP", Ss),
        0xF1 => s38("SP", Ss),
        0xF2 => s38("CP", Ss),
        0xF3 => s38("MP", Ss),
        0xF4 => s38("DP", Ss),
        0xF5 => s38("CVPZ", Ss),
        0xF6 => s38("CVZP", Ss),
        0xF7 => s38("CVPB", Ss),
        0xF8 => s38("CVBP", Ss),
        0xF9 => s38("MPL", Ss),
        0xFA => s38("DPL", Ss),
        0xFB => s38("MVPS", Ss),
        0xFC => s38("MVPSZ", Ss),
        0xFF => OpDef { status: NotInstruction, ..unk() },
        0x08 => add("CSFR", Undocumented),
        0x09 => add("ASFR", Undocumented),
        0x0A => add("SSFR", Undocumented),
        0x0B => add("MSFR", Undocumented),
        0x0C => add("DSFR", Undocumented),
        0x1C => add("LFR", Undocumented),
        0x38 => add("CLFR", Undocumented),
        0x39 => add("ALFR", Undocumented),
        0x3A => add("SLFR", Undocumented),
        0x3B => add("MLFR", Undocumented),
        0x3C => add("DLFR", Undocumented),
        0x05 => add("05", Undocumented),
        0x06 => add("06", Undocumented),
        0x07 => add("07", Undocumented),
        0x27 => add("27", Undocumented),
        0x2C => add("NWR", Undocumented),
        0x2D => add("XWR", Undocumented),
        0x45 => add("STSTS", Undocumented),
        0x55 => add("55", Undocumented),
        0x70 => add("CALWR", Undocumented),
        0x73 => add("LVTS", Undocumented),
        0x7A => add("NPDESI", Undocumented),
        0x7B => add("OPDESI", Undocumented),
        0x7C => add("LVTNU", Undocumented),
        0x82 => add("CAA", Undocumented),
        0xA7 => add("A7", Undocumented),
        0xB3 => add("B3", Undocumented),
        0xB6 => add("B6", Undocumented),
        _ => unk(),
    }
}

/// The resolved name and status of an instruction (opcode + extender where there is one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Name {
    pub mnemonic: &'static str,
    pub status: Status,
}

/// A decoded instruction: its address, its bytes (2, 4 or 6 used), and accessors for each
/// field.  `addr` is where it was fetched: a segment offset when decoding a *PGM image, the
/// 48-bit virtual address when the interpreter decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insn {
    pub addr: u64,
    pub raw: [u8; 6],
    pub len: u8,
}

/// Decode the instruction at `bytes[0..]`, fetched at `addr`.  `None` when fewer bytes
/// remain than the first byte's length.
pub fn decode(bytes: &[u8], addr: u64) -> Option<Insn> {
    let op = *bytes.first()?;
    let n = ilen(op);
    if bytes.len() < n {
        return None;
    }
    let mut raw = [0u8; 6];
    raw[..n].copy_from_slice(&bytes[..n]);
    Some(Insn {
        addr,
        raw,
        len: n as u8,
    })
}

impl Insn {
    #[inline]
    pub fn op(&self) -> u8 {
        self.raw[0]
    }
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        &self.raw[..self.len as usize]
    }
    #[inline]
    pub fn def(&self) -> OpDef {
        opdef(self.raw[0])
    }
    /// High nibble of byte 1.
    #[inline]
    pub fn hi1(&self) -> u8 {
        self.raw[1] >> 4
    }
    /// Low nibble of byte 1 (the extender of RR/RI/RS extended opcodes and of AE/BE/CE).
    #[inline]
    pub fn lo1(&self) -> u8 {
        self.raw[1] & 15
    }
    /// Bytes 2-3 as a 16-bit immediate.
    #[inline]
    pub fn i16_23(&self) -> u16 {
        u16::from_be_bytes([self.raw[2], self.raw[3]])
    }
    /// Bytes 4-5 as a 16-bit immediate.
    #[inline]
    pub fn i16_45(&self) -> u16 {
        u16::from_be_bytes([self.raw[4], self.raw[5]])
    }
    /// The base/displacement pair in bytes 2-3.
    #[inline]
    pub fn bd_23(&self) -> (u8, u16) {
        (
            self.raw[2] >> 4,
            (((self.raw[2] & 15) as u16) << 8) | self.raw[3] as u16,
        )
    }
    /// The base/displacement pair in bytes 4-5.
    #[inline]
    pub fn bd_45(&self) -> (u8, u16) {
        (
            self.raw[4] >> 4,
            (((self.raw[4] & 15) as u16) << 8) | self.raw[5] as u16,
        )
    }

    /// The branch, jump or call target, as the architected listing computes it: B0-relative
    /// displacements are taken from the 64 KB page the instruction is in, jumps add an unsigned
    /// byte to the updated IAR.
    pub fn target(&self) -> Option<u64> {
        let page = self.addr & !0xFFFF;
        match self.def().fmt {
            Format::Rib => Some(page | self.i16_23() as u64),
            Format::Rij | Format::Rijb => Some(self.addr + 4 + self.raw[3] as u64),
            Format::Sib | Format::Calli => Some(page | self.i16_45() as u64),
            _ => None,
        }
    }

    /// The name of the instruction with its extender resolved ([`Instruction::name`]), or
    /// `None` when nothing names the bytes: the instruction is then `UNKNOWN(bytes)`.
    pub fn name(&self) -> Option<Name> {
        Instruction::of(*self).name()
    }

    /// True when the opcode (and extender) has an assigned meaning.
    pub fn known(&self) -> bool {
        self.name().is_some()
    }
}

/// What an instruction is, decoded: one variant per family, each with the family's typed
/// operands; `Unassigned` for bytes no family decodes (the processor stops on them as not
/// implemented).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Branch(Branch),
    Pointer(Pointer),
    Busio(Busio),
    Clock(Clock),
    Hold(Hold),
    Queue(Queue),
    Linkage(Linkage),
    Binary(Binary),
    Character(Character),
    Decimal(Decimal),
    Float(Float),
    Translate(Translate),
    Unassigned,
}

/// `with_family!(op, x => body, unassigned)`: `body` with `x` bound to the family's form,
/// whichever family `op` is; `unassigned` for `Op::Unassigned`.
macro_rules! with_family {
    ($op:expr, $x:ident => $body:expr, $unassigned:expr) => {
        match $op {
            Op::Branch($x) => $body,
            Op::Pointer($x) => $body,
            Op::Busio($x) => $body,
            Op::Clock($x) => $body,
            Op::Hold($x) => $body,
            Op::Queue($x) => $body,
            Op::Linkage($x) => $body,
            Op::Binary($x) => $body,
            Op::Character($x) => $body,
            Op::Decimal($x) => $body,
            Op::Float($x) => $body,
            Op::Translate($x) => $body,
            Op::Unassigned => $unassigned,
        }
    };
}

impl Op {
    /// The form's name: its family's mnemonic and the status of that meaning; `None` for
    /// unassigned bytes, and for 9F's extenders 2-F, which the AS/400 assigns nothing (the
    /// System/38's ALHBL, executed only under `Arch::S38`; the architected listing names it).
    pub fn name(self) -> Option<Name> {
        match self {
            Op::Branch(Branch::Alhbl { .. }) => None,
            _ => with_family!(self, x => Some(x.name()), None),
        }
    }

    /// The operands as text, in the named style (empty for unassigned bytes).
    pub fn operands(self) -> String {
        with_family!(self, x => x.operands(), String::new())
    }
}

/// The family a first byte belongs to.  Six extended opcodes (`0D 0E 6D 79 83 BE`) are shared
/// between families, their extender nibble deciding; `None` is a byte no family decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Branch,
    Pointer,
    Busio,
    Clock,
    Hold,
    Queue,
    Linkage,
    Binary,
    Character,
    Decimal,
    Float,
    Translate,
    None,
}

/// The family of opcode `op` with extender `e` (byte 1's low nibble; ignored where the
/// opcode is not shared).
fn family(op: u8, e: u8) -> Family {
    use Family::*;
    match op {
        0x0D => match e {
            0x0..=0x2 | 0x4 | 0x9 | 0xA => Queue,
            0x3 | 0xB | 0xC => Translate,
            0x5 | 0x6 => Hold,
            0x7 | 0x8 => Busio,
            0xD => Pointer,
            _ => None,
        },
        0x0E => match e {
            0x0..=0x6 | 0x8 => Float,
            0xC..=0xF => Binary,
            _ => None,
        },
        0x6D => match e {
            0x0 | 0x1 | 0x6 | 0x8 | 0xE => Queue,
            0x2..=0x5 | 0xA => Clock,
            0x9 | 0xB | 0xD | 0xF => Linkage,
            _ => None,
        },
        0x79 => match e {
            0x0..=0x2 | 0x6 | 0x7 => Binary,
            0x8 | 0xB..=0xD => Pointer,
            0xE => Queue,
            _ => None,
        },
        0x83 => match e {
            0x0..=0x6 | 0xA => Translate,
            0x7..=0x9 | 0xB | 0xC => Pointer,
            _ => None,
        },
        0xBE => match e {
            0x0..=0x2 => Pointer,
            0x3..=0x7 | 0xE => Character,
            0x8..=0xC => Binary,
            0xF => Queue,
            _ => None,
        },
        0x1E | 0x2E | 0x2F | 0x4E | 0x4F | 0x5E | 0x5F | 0x6E | 0x6F | 0x7E | 0x7F | 0x8E | 0x8F | 0x9E | 0x9F | 0xD0 | 0xD1 | 0xE0 | 0xE1 | 0xEF => Branch,
        0x45 | 0x4C | 0x4D | 0x53 | 0x5C | 0x64 | 0x65 | 0x70 | 0x73 | 0x7C | 0x82 | 0x8A | 0x8B | 0x8D | 0x93 | 0xA4 | 0xA5 | 0xAD | 0xAF | 0xB1 | 0xB4 | 0xB5 | 0xBF => Pointer,
        0x6A | 0x8C => Clock,
        0x36 | 0x46 | 0x47 | 0x56 | 0x57 => Hold,
        0x55 | 0x66..=0x69 | 0x6C | 0xB3 | 0xB6 | 0xD9 | 0xDA => Queue,
        0x1B | 0x1F | 0x2B | 0x3E | 0x3F | 0x5B | 0x5D | 0x6B | 0xA8 | 0xDF | 0xE8 | 0xEE | 0xF9 | 0xFA => Linkage,
        0x01..=0x07 | 0x10..=0x1A | 0x1D | 0x20..=0x24 | 0x26..=0x2A | 0x2C | 0x2D | 0x30..=0x35 => Binary,
        0x42..=0x44 | 0x48..=0x4A | 0x50..=0x52 | 0x54 | 0x58..=0x5A | 0x60..=0x62 | 0x71 | 0x72 | 0x74..=0x77 | 0x7D => Binary,
        0x80 | 0x84..=0x89 | 0x90..=0x92 | 0x94..=0x9D | 0xA0..=0xA2 | 0xAB | 0xAC | 0xB0 | 0xB2 | 0xDC | 0xDD | 0xEC | 0xED => Binary,
        0xA7 | 0xA9 | 0xAA | 0xBA..=0xBD | 0xC0..=0xC6 | 0xC8..=0xCD | 0xCF | 0xDB | 0xE9..=0xEB => Character,
        0x63 | 0xD2..=0xD4 | 0xD6 | 0xE5 | 0xE6 | 0xF0..=0xF8 | 0xFB | 0xFC => Decimal,
        0x08..=0x0C | 0x1C | 0x38..=0x3C | 0x78 | 0xAE | 0xCE => Float,
        0x25 | 0x4B | 0x7A | 0x7B | 0xD8 => Translate,
        _ => None,
    }
}

/// A decoded instruction: its bytes and where they were fetched ([`Insn`]), and what it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub insn: Insn,
    pub op: Op,
}

impl Instruction {
    /// Decode the instruction at `bytes[0..]`, fetched at `addr`; `None` when fewer bytes remain
    /// than the first byte's length.
    pub fn decode(bytes: &[u8], addr: u64) -> Option<Instruction> {
        Some(Instruction::of(decode(bytes, addr)?))
    }

    /// The instruction `insn` holds: the first byte (and the extender of a shared extended
    /// opcode) names the family ([`family`]), whose decoder gives the form.
    pub fn of(insn: Insn) -> Instruction {
        let i = &insn;
        let op = match family(insn.raw[0], insn.lo1()) {
            Family::Branch => Branch::decode(i).map(Op::Branch),
            Family::Pointer => Pointer::decode(i).map(Op::Pointer),
            Family::Busio => Busio::decode(i).map(Op::Busio),
            Family::Clock => Clock::decode(i).map(Op::Clock),
            Family::Hold => Hold::decode(i).map(Op::Hold),
            Family::Queue => Queue::decode(i).map(Op::Queue),
            Family::Linkage => Linkage::decode(i).map(Op::Linkage),
            Family::Binary => Binary::decode(i).map(Op::Binary),
            Family::Character => Character::decode(i).map(Op::Character),
            Family::Decimal => Decimal::decode(i).map(Op::Decimal),
            Family::Float => Float::decode(i).map(Op::Float),
            Family::Translate => Translate::decode(i).map(Op::Translate),
            Family::None => None,
        };
        Instruction { insn, op: op.unwrap_or(Op::Unassigned) }
    }

    /// The name: the family's mnemonic and status ([`Op::name`]); for bytes no family decodes,
    /// the name the manual gives a form the processor does not implement (`unexecuted`).
    pub fn name(&self) -> Option<Name> {
        match self.op {
            Op::Unassigned => unexecuted(&self.insn),
            op => op.name(),
        }
    }

    #[inline]
    pub fn opcode(&self) -> u8 {
        self.insn.raw[0]
    }
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        self.insn.bytes()
    }
}

/// The name of a form no family decodes: an extender the manual names (SC21-9037 App. B), an
/// extender of the AS/400's 0E float register group, an AS/400 extender whose effect is not
/// established (the processor-assist forms `0D eE` EIAS, `0D eF` DIAS, `6D eC` INJMCK, and
/// `BE eD` SETEH, which the processor handles as an extender it does not define: its implicit
/// SVL), or a plain opcode the table assigns (its name and status).  `6D e7` is the manual's
/// DIAG (SC21-9037-03 p.10-167), which the AS/400's disassembler calls EMSMC.
/// The processor implements none of them: running one stops it as not implemented.  `None`
/// for every other byte pattern (an extended opcode's unnamed extender, an unassigned byte).
fn unexecuted(i: &Insn) -> Option<Name> {
    use Status::*;
    let n = |mnemonic: &'static str, status: Status| Some(Name { mnemonic, status });
    let d = i.def();
    match (i.op(), i.lo1()) {
        (0x0D, 0x3) => n("RACM", Documented),
        (0x0D, 0xE) => n("EIAS", Undocumented),
        (0x0D, 0xF) => n("DIAS", Undocumented),
        (0x6D, 0x7) => n("DIAG", Documented),
        (0x0E, 0x7) => n("SPSFR", Undocumented),
        (0x0E, 0xB) => n("SETTM", Undocumented),
        (0x6D, 0xC) => n("INJMCK", Undocumented),
        (0xBE, 0xD) => n("SETEH", Undocumented),
        // the waiting form of B6's dequeue by a described key (its operands B6's); not implemented
        (0xB7, _) => n("RECVKM", Undocumented),
        _ if d.extended => None,
        _ => match d.status {
            Undefined | NotInstruction => None,
            s => n(d.name, s),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The extended opcodes are the eighteen the module doc lists, and no other first byte
    /// resolves its name through an extender.
    #[test]
    fn the_extended_opcodes_are_the_eighteen_listed() {
        let extended: Vec<u8> = (0..=255u8).filter(|&op| opdef(op).extended).collect();
        assert_eq!(extended, [0x0D, 0x0E, 0x51, 0x5A, 0x6D, 0x71, 0x78, 0x79, 0x80, 0x83, 0x91, 0x9F, 0xA1, 0xAE, 0xBE, 0xCE, 0xEC, 0xED]);
        // an extended opcode with an extender nothing names is UNKNOWN, not its family's name
        assert_eq!(Instruction::decode(&[0x71, 0x13, 0x00, 0x10], 0).unwrap().name(), None);
        assert!(Instruction::decode(&[0x0D, 0x38], 0).unwrap().name().is_some());
    }

    /// The family table agrees with the family decoders: for every first byte and extender, the
    /// family the table names is the one whose decoder takes the bytes, and no other family's
    /// does.  `9F` is Branch's whatever byte 1 holds (its forms differ by the low nibble).
    #[test]
    fn the_family_table_names_the_one_family_that_decodes() {
        for op in 0..=255u8 {
            for second in [0x00u8, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x0F, 0xF0] {
                let mut b = vec![op, second, 0x20, 0x34, 0x10, 0x56];
                b.truncate(ilen(op));
                let i = decode(&b, 0x1000).unwrap();
                let takers: Vec<Family> = [
                    Branch::decode(&i).map(|_| Family::Branch),
                    Pointer::decode(&i).map(|_| Family::Pointer),
                    Busio::decode(&i).map(|_| Family::Busio),
                    Clock::decode(&i).map(|_| Family::Clock),
                    Hold::decode(&i).map(|_| Family::Hold),
                    Queue::decode(&i).map(|_| Family::Queue),
                    Linkage::decode(&i).map(|_| Family::Linkage),
                    Binary::decode(&i).map(|_| Family::Binary),
                    Character::decode(&i).map(|_| Family::Character),
                    Decimal::decode(&i).map(|_| Family::Decimal),
                    Float::decode(&i).map(|_| Family::Float),
                    Translate::decode(&i).map(|_| Family::Translate),
                ]
                .into_iter()
                .flatten()
                .collect();
                assert!(takers.len() <= 1, "{op:02X} {second:02X}: {takers:?} all decode it");
                let f = family(op, i.lo1());
                match takers.first() {
                    Some(&t) => assert_eq!(f, t, "{op:02X} {second:02X}"),
                    // an extender the table assigns to a family that leaves it unnamed is fine
                    None => assert!(f == Family::None || opdef(op).extended, "{op:02X} {second:02X}: {f:?} decodes nothing"),
                }
            }
        }
    }

    /// `cargo test --release -p solstice-cpu-impi decode_speed -- --ignored --nocapture`: the
    /// nanoseconds one `Instruction::of` takes, over every first byte x every second byte x three
    /// operand tails.
    #[test]
    #[ignore]
    fn decode_speed() {
        let mut insns = Vec::new();
        for op in 0..=255u8 {
            for second in 0..=255u8 {
                for t in [[0x20u8, 0x34, 0x10, 0x56], [0x00, 0x10, 0x00, 0x20], [0x00, 0x10, 0x00, 0x02]] {
                    let mut b = vec![op, second, t[0], t[1], t[2], t[3]];
                    b.truncate(ilen(op));
                    insns.push(decode(&b, 0x1000).unwrap());
                }
            }
        }
        let rounds = 200;
        let start = std::time::Instant::now();
        let mut unassigned = 0usize;
        for _ in 0..rounds {
            for i in &insns {
                unassigned += matches!(std::hint::black_box(Instruction::of(*i)).op, Op::Unassigned) as usize;
            }
        }
        let ns = start.elapsed().as_nanos() as f64 / (rounds * insns.len()) as f64;
        println!("decode_speed: {ns:.2} ns per Instruction::of ({} patterns, {} unassigned)", insns.len(), unassigned / rounds);
    }

    /// Every first byte a family decodes is assigned in the opcode table: the census of the
    /// forms the processor implements (`system/fragments.rs`) iterates the table's statuses.
    #[test]
    fn every_opcode_a_family_decodes_is_assigned_in_the_table() {
        let mut unassigned = Vec::new();
        for op in 0..=255u8 {
            let d = opdef(op);
            if matches!(d.status, Status::Undefined | Status::NotInstruction) {
                let mut b = vec![op, 0x11, 0x00, 0x10, 0x00, 0x20];
                b.truncate(ilen(op));
                let i = Instruction::decode(&b, 0).unwrap();
                if !matches!(i.op, Op::Unassigned) {
                    unassigned.push(format!("{op:02X} {}", i.name().map_or("?", |n| n.mnemonic)));
                }
            }
        }
        assert_eq!(unassigned, Vec::<String>::new(), "decoded by a family, Undefined in the table");
    }
}
