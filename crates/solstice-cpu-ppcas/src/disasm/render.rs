//! Text: the architected form and the simplified one.
//!
//! The simplified style uses the architecture's simplified (extended) mnemonics, and only where
//! the simplified text names exactly this word: `blr` is `bclr 20,0,0` and no other `bclr`, `li`
//! is `addi` with `RA = 0`.  Every other word falls back to the architected text.  The set is:
//!
//! * the branches: `blr`, `bctr`, the conditions (`beq`, `bnelr`, `bgectrl`, ...) with their
//!   `+` / `-` hints, and the CTR forms (`bdnz`, `bdzf`, ...);
//! * `crset`, `crclr`, `crmove`, `crnot`;
//! * the compares `cmpdi`, `cmpwi`, `cmpldi`, `cmplwi`, `cmpd`, `cmpw`, `cmpld`, `cmplw`;
//! * the traps (`tdeqi`, `twlgt`, `tdui`, `trap`, ...), the `txer` conditions (`txereq`,
//!   `txerntag`, ...) and the select conditions (`seleqii`, `seltagrr`, ...);
//! * `rotlwi`, `slwi`, `srwi`, `clrlwi`, `clrrwi`, `rotlw`, `rotldi`, `srdi`, `clrldi`, `sldi`,
//!   `clrrdi`, `rotld`;
//! * the SPR moves the architecture names (`mflr`, `mtctr`, `mtsrr0`, `mfsprg`, `mftbu`, ...);
//! * `nop`, `li`, `lis`, `mr`, `not`, `mtcr`, `sync` / `lwsync`, `sc`.
//!
//! Numbers: a value from -9 to 9 is decimal, any other hexadecimal with its sign
//! (`-0x48(r1)`); a branch target is always hexadecimal; an XER bit number is decimal.  A
//! condition-register bit is symbolic in the simplified style (`eq`, `4*cr1+gt`) and a number
//! in the architected one.  `(RA|0)` with field 0 is written `0`.

use super::{Class, Decoded, Form, Operand};
use crate::word::Word;
use Operand::*;

/// Which mnemonics the text uses (`solstice_processor::Style`).
pub use solstice_processor::Style;

fn num_signed(v: i64) -> String {
    if (-9..=9).contains(&v) {
        format!("{v}")
    } else if v < 0 {
        format!("-{:#x}", v.unsigned_abs())
    } else {
        format!("{v:#x}")
    }
}

fn num_unsigned(v: u64) -> String {
    if v <= 9 {
        format!("{v}")
    } else {
        format!("{v:#x}")
    }
}

const CR_BIT: [&str; 4] = ["lt", "gt", "eq", "so"];

/// One operand as text.
pub fn format_operand(op: Operand, style: Style) -> String {
    match op {
        Gpr(r) => format!("r{r}"),
        GprOrZero(r) => {
            if r == 0 {
                "0".into()
            } else {
                format!("r{r}")
            }
        }
        Fpr(r) => format!("f{r}"),
        CrField(f) => format!("cr{f}"),
        CrBit(b) => match style {
            Style::Architected => format!("{b}"),
            Style::Simplified => {
                let (f, c) = (b / 4, CR_BIT[(b % 4) as usize]);
                if f == 0 {
                    c.into()
                } else {
                    format!("4*cr{f}+{c}")
                }
            }
        },
        Signed(v) => num_signed(v),
        Unsigned(v) => num_unsigned(v),
        Code(v) => format!("{v}"),
        Displacement { d, ra, or_zero } => {
            if or_zero && ra == 0 {
                format!("{}(0)", num_signed(d))
            } else {
                format!("{}(r{ra})", num_signed(d))
            }
        }
        Target(t) => format!("{t:#x}"),
        Spr(n) => num_unsigned(n as u64),
        XerBit(b) => format!("{b}"),
    }
}

/// The mnemonic and operands of `style`.
pub(super) fn styled(d: &Decoded, style: Style) -> (String, Vec<Operand>) {
    if style == Style::Simplified && !d.base.is_empty() {
        if let Some(s) = simplified(d) {
            return s;
        }
    }
    (d.mnemonic(), d.operands().to_vec())
}

/// The whole line: mnemonic, operands, and what the word's class and note add.
pub(super) fn text(d: &Decoded, style: Style) -> String {
    if d.class == Class::Escape {
        let payload = match d.operands().first() {
            Some(Unsigned(v)) => *v,
            _ => 0,
        };
        return format!("!! escape {payload:#x}");
    }
    let (m, ops) = styled(d, style);
    let ops: Vec<String> = ops.iter().map(|o| format_operand(*o, style)).collect();
    if d.base.is_empty() {
        let (primary, xo) = d.key();
        let key = match xo {
            Some(x) => format!("{primary}/{x}"),
            None => format!("{primary}"),
        };
        let form = if d.form == Form::None { String::new() } else { format!("{}-form ", d.form.name()) };
        return format!("!! {} {} ({}{}): {}", d.class.name(), key, form, ops.join(", "), d.note.unwrap_or(""));
    }
    let body = if ops.is_empty() { m } else { format!("{:<9} {}", m, ops.join(", ")) };
    match (d.class, d.note) {
        (Class::Executed, None) => body,
        (Class::Executed, Some(n)) => format!("{body}  ; {n}"),
        (c, n) => format!("{body}  !! {}: {}", c.name(), n.unwrap_or("")),
    }
}

// ---------------------------------------------------------------- the simplified mnemonics

fn gpr_of(op: Operand) -> u8 {
    match op {
        Gpr(r) | GprOrZero(r) => r,
        _ => 255,
    }
}

fn val(op: Operand) -> u64 {
    match op {
        Unsigned(v) => v,
        Code(v) => v as u64,
        Signed(v) => v as u64,
        CrBit(b) | CrField(b) | XerBit(b) => b as u64,
        Spr(n) => n as u64,
        _ => u64::MAX,
    }
}

fn dot(d: &Decoded, m: &str) -> String {
    if d.rc {
        format!("{m}.")
    } else {
        m.to_string()
    }
}

/// The simplified mnemonic and operands that name exactly `d`, if there are any.
fn simplified(d: &Decoded) -> Option<(String, Vec<Operand>)> {
    let o = d.operands();
    let w = Word(d.word);
    let s = |m: &str, ops: &[Operand]| Some((m.to_string(), ops.to_vec()));
    match d.base {
        "bc" | "bclr" | "bcctr" => branch(d),
        "addi" if gpr_of(o[1]) == 0 => s("li", &[o[0], o[2]]),
        "addis" if gpr_of(o[1]) == 0 => s("lis", &[o[0], o[2]]),
        "ori" if d.word == 0x6000_0000 => s("nop", &[]),
        "or" if gpr_of(o[1]) == gpr_of(o[2]) => Some((dot(d, "mr"), vec![o[0], o[1]])),
        "nor" if gpr_of(o[1]) == gpr_of(o[2]) => Some((dot(d, "not"), vec![o[0], o[1]])),
        "mtcrf" if val(o[0]) == 0xFF && !w.single_field() && d.word & 0x0000_0801 == 0 => s("mtcr", &[o[1]]),
        "cmpi" | "cmpli" | "cmp" | "cmpl" if d.word & (1 << 22) == 0 => {
            let m = match (d.base, val(o[1]) == 1) {
                ("cmpi", true) => "cmpdi",
                ("cmpi", false) => "cmpwi",
                ("cmpli", true) => "cmpldi",
                ("cmpli", false) => "cmplwi",
                ("cmp", true) => "cmpd",
                ("cmp", false) => "cmpw",
                ("cmpl", true) => "cmpld",
                _ => "cmplw",
            };
            if val(o[0]) == 0 {
                s(m, &[o[2], o[3]])
            } else {
                s(m, &[o[0], o[2], o[3]])
            }
        }
        "tw" | "td" | "twi" | "tdi" => trap(d),
        "txer" => txer(d),
        "selii" | "selir" | "selri" | "selrr" if d.word & 0x60 == 0 && val(o[3]) < 44 => {
            let code = SELECT_CODE[(val(o[3]) - 32) as usize];
            Some((dot(d, &format!("sel{}{}", code, &d.base[3..])), vec![o[0], o[1], o[2]]))
        }
        "rlwinm" => {
            let (sh, mb, me) = (val(o[2]), val(o[3]), val(o[4]));
            let (m, n) = if mb == 0 && me == 31 {
                ("rotlwi", sh)
            } else if mb == 0 && sh > 0 && me == 31 - sh {
                ("slwi", sh)
            } else if me == 31 && mb > 0 && sh == 32 - mb {
                ("srwi", mb)
            } else if sh == 0 && me == 31 {
                ("clrlwi", mb)
            } else if sh == 0 && mb == 0 {
                ("clrrwi", 31 - me)
            } else {
                return None;
            };
            Some((dot(d, m), vec![o[0], o[1], Unsigned(n)]))
        }
        "rlwnm" if val(o[3]) == 0 && val(o[4]) == 31 => Some((dot(d, "rotlw"), vec![o[0], o[1], o[2]])),
        "rldicl" => {
            let (sh, mb) = (val(o[2]), val(o[3]));
            let (m, n) = if mb == 0 {
                ("rotldi", sh)
            } else if sh == 0 {
                ("clrldi", mb)
            } else if sh == 64 - mb {
                ("srdi", mb)
            } else {
                return None;
            };
            Some((dot(d, m), vec![o[0], o[1], Unsigned(n)]))
        }
        "rldicr" => {
            let (sh, me) = (val(o[2]), val(o[3]));
            let (m, n) = if me == 63 - sh {
                ("sldi", sh)
            } else if sh == 0 {
                ("clrrdi", 63 - me)
            } else {
                return None;
            };
            Some((dot(d, m), vec![o[0], o[1], Unsigned(n)]))
        }
        "rldcl" if val(o[3]) == 0 => Some((dot(d, "rotld"), vec![o[0], o[1], o[2]])),
        "mfspr" => match val(o[1]) {
            n @ 272..=275 => s("mfsprg", &[o[0], Code((n - 272) as u32)]),
            n => spr_name(n as u32, false).map(|name| (format!("mf{name}"), vec![o[0]])),
        },
        "mtspr" => match val(o[0]) {
            n @ 272..=275 => s("mtsprg", &[Code((n - 272) as u32), o[1]]),
            n => spr_name(n as u32, true).map(|name| (format!("mt{name}"), vec![o[1]])),
        },
        "mftb" => match val(o[1]) {
            268 => s("mftb", &[o[0]]),
            269 => s("mftbu", &[o[0]]),
            _ => None,
        },
        "sync" if d.word & 0x03DF_F801 == 0 => s(if val(o[0]) == 1 { "lwsync" } else { "sync" }, &[]),
        "tlbie" | "tlbiel" if val(o[1]) == 0 => s(d.base, &[o[0]]),
        "sc" if val(o[0]) == 0 => s("sc", &[]),
        "creqv" | "crxor" | "cror" | "crnor" => {
            let (bt, ba, bb) = (o[0], o[1], o[2]);
            match d.base {
                "creqv" if bt == ba && ba == bb => s("crset", &[bt]),
                "crxor" if bt == ba && ba == bb => s("crclr", &[bt]),
                "cror" if ba == bb => s("crmove", &[bt, ba]),
                "crnor" if ba == bb => s("crnot", &[bt, ba]),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The condition codes of the select mnemonics, by XER bit number less 32.
const SELECT_CODE: [&str; 12] = ["so", "ov", "ca", "oc", "lt", "gt", "eq", "ic", "ds", "t02", "t07", "tag"];

/// The SPR names of the architecture's simplified `mf` / `mt` mnemonics.
fn spr_name(n: u32, to: bool) -> Option<&'static str> {
    Some(match (n, to) {
        (1, _) => "xer",
        (8, _) => "lr",
        (9, _) => "ctr",
        (18, _) => "dsisr",
        (19, _) => "dar",
        (22, _) => "dec",
        (25, _) => "sdr1",
        (26, _) => "srr0",
        (27, _) => "srr1",
        (29, _) => "accr",
        (136, false) | (152, true) => "ctrl",
        (284, true) => "tbl",
        (285, true) => "tbu",
        (287, false) => "pvr",
        (770, false) | (786, true) => "mmcra",
        (771..=778, false) => ["pmc1", "pmc2", "pmc3", "pmc4", "pmc5", "pmc6", "pmc7", "pmc8"][(n - 771) as usize],
        (787..=794, true) => ["pmc1", "pmc2", "pmc3", "pmc4", "pmc5", "pmc6", "pmc7", "pmc8"][(n - 787) as usize],
        (779, false) | (795, true) => "mmcr0",
        (782, false) | (798, true) => "mmcr1",
        (1023, false) => "pir",
        _ => return None,
    })
}

/// The trap mnemonics: the `TO` codes, `u` for 31, and `trap` for `tw 31,0,0`.
fn trap(d: &Decoded) -> Option<(String, Vec<Operand>)> {
    let o = d.operands();
    let to = val(o[0]);
    let immediate = d.base.ends_with('i');
    let stem = &d.base[..2];
    if !immediate && d.word & 1 != 0 {
        return None;
    }
    if d.base == "tw" && to == 31 && gpr_of(o[1]) == 0 && gpr_of(o[2]) == 0 && d.word & 1 == 0 {
        return Some(("trap".into(), vec![]));
    }
    let code = match to {
        16 => "lt",
        20 => "le",
        4 => "eq",
        12 => "ge",
        8 => "gt",
        24 => "ne",
        2 => "llt",
        6 => "lle",
        5 => "lge",
        1 => "lgt",
        31 => "u",
        _ => return None,
    };
    let m = format!("{stem}{code}{}", if immediate { "i" } else { "" });
    Some((m, vec![o[1], o[2]]))
}

/// The `txer` mnemonics: a condition code for each `TO` / XER bit pair the architecture names.
fn txer(d: &Decoded) -> Option<(String, Vec<Operand>)> {
    let o = d.operands();
    let code = match (val(o[0]), val(o[2])) {
        (1, 32) => "so",
        (1, 33) => "ov",
        (1, 34) => "ca",
        (1, 35) => "oc",
        (1, 36) => "lt",
        (1, 37) => "gt",
        (1, 38) => "eq",
        (1, 39) => "ic",
        (1, 40) => "ds",
        (0, 35) => "no",
        (0, 36) => "nl",
        (0, 37) => "ng",
        (0, 38) => "ne",
        (0, 41) => "nt02",
        (0, 42) => "nt07",
        (0, 43) => "ntag",
        _ => return None,
    };
    if d.word & 1 != 0 {
        return None;
    }
    Some((format!("txer{code}"), vec![o[1]]))
}

/// The branch mnemonics, from the `BO` encodings: `z` bits must be 0 and the hint bits `at`
/// 00 (none), 10 (`-`) or 11 (`+`); `01` is reserved and keeps the basic form.
fn branch(d: &Decoded) -> Option<(String, Vec<Operand>)> {
    let o = d.operands();
    let (bo, bi) = (val(o[0]) as u32, val(o[1]) as u32);
    let tail = match d.base {
        "bc" => format!("{}{}", if d.lk { "l" } else { "" }, if d.aa { "a" } else { "" }),
        "bclr" => format!("lr{}", if d.lk { "l" } else { "" }),
        _ => format!("ctr{}", if d.lk { "l" } else { "" }),
    };
    let register_form = d.base != "bc";
    if register_form && val(o[2]) != 0 {
        return None; // a BH hint: the basic form carries it
    }
    let target: Vec<Operand> = if register_form { vec![] } else { vec![o[2]] };
    let hint = |at: u32| match at {
        0 => Some(""),
        2 => Some("-"),
        3 => Some("+"),
        _ => None,
    };
    let with = |first: Option<Operand>| -> Vec<Operand> {
        let mut v: Vec<Operand> = first.into_iter().collect();
        v.extend(target.iter().copied());
        v
    };
    let decrements = bo & 4 == 0;
    if d.base == "bcctr" && decrements {
        return None;
    }
    let (cond, h, ops): (String, &str, Vec<Operand>) = match bo {
        0 => ("dnzf".into(), "", with(Some(CrBit(bi as u8)))),
        2 => ("dzf".into(), "", with(Some(CrBit(bi as u8)))),
        8 => ("dnzt".into(), "", with(Some(CrBit(bi as u8)))),
        10 => ("dzt".into(), "", with(Some(CrBit(bi as u8)))),
        4..=7 | 12..=15 => {
            let truth = bo & 8 != 0;
            let c = match (truth, bi % 4) {
                (true, 0) => "lt",
                (true, 1) => "gt",
                (true, 2) => "eq",
                (true, _) => "so",
                (false, 0) => "ge",
                (false, 1) => "le",
                (false, 2) => "ne",
                (false, _) => "ns",
            };
            let field = bi / 4;
            let first = if field != 0 { Some(CrField(field as u8)) } else { None };
            (c.into(), hint(bo & 3)?, with(first))
        }
        16..=31 if bo & 0b10100 == 0b10000 => {
            if bi != 0 {
                return None;
            }
            let at = ((bo >> 2) & 2) | (bo & 1);
            let c = if bo & 2 == 0 { "dnz" } else { "dz" };
            (c.into(), hint(at)?, with(None))
        }
        20 if bi == 0 && register_form => (String::new(), "", vec![]),
        _ => return None,
    };
    Some((format!("b{cond}{tail}{h}"), ops))
}
