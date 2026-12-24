//! The target as the GDB remote protocol describes it: a 64-bit big-endian PowerPC with GDB's
//! own register numbering for the architecture (r0-r31 0-31, f0-f31 32-63, pc 64, msr 65,
//! cr 66, lr 67, ctr 68, xer 69, fpscr 70), the `g` packet the registers in that order, each
//! big-endian in its declared width, and the target description (`target.xml`, features
//! `org.gnu.gdb.power.core` and `org.gnu.gdb.power.fpu`; GDB manual, "Target Descriptions",
//! "PowerPC Features") generated from the same table.

use solstice_machine_ppcas::machine::Register;

/// One register of the remote layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteRegister {
    pub regnum: usize,
    pub register: Register,
    /// Its width on the wire, in bits.
    pub bits: u32,
}

/// How many registers the layout has.
pub const COUNT: usize = 71;
pub const PC: usize = 64;
pub const R1: usize = 1;

/// Register `regnum` of the layout.
pub fn register(regnum: usize) -> Option<RemoteRegister> {
    let (register, bits) = match regnum {
        0..=31 => (Register::Gpr(regnum as u8), 64),
        32..=63 => (Register::Fpr((regnum - 32) as u8), 64),
        64 => (Register::Pc, 64),
        65 => (Register::Msr, 64),
        66 => (Register::Cr, 32),
        67 => (Register::Lr, 64),
        68 => (Register::Ctr, 64),
        69 => (Register::Xer, 32),
        70 => (Register::Fpscr, 32),
        _ => return None,
    };
    Some(RemoteRegister { regnum, register, bits })
}

/// The whole layout, in register-number order (the `g` packet's).
pub fn layout() -> Vec<RemoteRegister> {
    (0..COUNT).filter_map(register).collect()
}

/// A value as `bits` wide, big-endian, in hex.
pub fn encode(value: u64, bits: u32) -> String {
    let bytes = value.to_be_bytes();
    super::packet::to_hex(&bytes[8 - bits as usize / 8..])
}

/// A big-endian value `bits` wide from its hex; `None` for the wrong length or a non-hex digit.
pub fn decode(text: &[u8], bits: u32) -> Option<u64> {
    let bytes = super::packet::from_hex(text)?;
    if bytes.len() * 8 != bits as usize {
        return None;
    }
    Some(bytes.iter().fold(0u64, |v, b| v << 8 | u64::from(*b)))
}

/// The `g` packet's text for `values` (in layout order).
pub fn encode_all(values: &[u64]) -> String {
    layout().iter().zip(values).map(|(r, v)| encode(*v, r.bits)).collect()
}

/// A `G` packet's values, in layout order.
pub fn decode_all(text: &[u8]) -> Option<Vec<u64>> {
    let mut at = 0;
    let mut out = Vec::with_capacity(COUNT);
    for r in layout() {
        let n = r.bits as usize / 4;
        out.push(decode(text.get(at..at + n)?, r.bits)?);
        at += n;
    }
    (at == text.len()).then_some(out)
}

/// The target description.
pub fn target_xml() -> String {
    let mut x = String::from(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE target SYSTEM \"gdb-target.dtd\">\n<target version=\"1.0\">\n\
         <architecture>powerpc:common64</architecture>\n<feature name=\"org.gnu.gdb.power.core\">\n",
    );
    let reg = |x: &mut String, r: &RemoteRegister| {
        let (ty, extra) = match r.register {
            Register::Pc => ("code_ptr", " generic=\"pc\""),
            Register::Lr => ("code_ptr", " generic=\"ra\""),
            Register::Gpr(1) => ("data_ptr", " generic=\"sp\""),
            Register::Fpr(_) => ("ieee_double", " group=\"float\""),
            Register::Fpscr => ("uint32", " group=\"float\""),
            Register::Cr | Register::Xer => ("uint32", ""),
            _ => ("uint64", ""),
        };
        x.push_str(&format!("  <reg name=\"{}\" bitsize=\"{}\" type=\"{ty}\" regnum=\"{}\"{extra}/>\n", r.register, r.bits, r.regnum));
    };
    let all = layout();
    for r in all.iter().filter(|r| !matches!(r.register, Register::Fpr(_) | Register::Fpscr)) {
        reg(&mut x, r);
    }
    x.push_str("</feature>\n<feature name=\"org.gnu.gdb.power.fpu\">\n");
    for r in all.iter().filter(|r| matches!(r.register, Register::Fpr(_) | Register::Fpscr)) {
        reg(&mut x, r);
    }
    x.push_str("</feature>\n</target>\n");
    x
}

/// Special-purpose registers by name (PowerPC Architecture Book III, the SPR numbers), for
/// the `reg` monitor command; any other is named `sprN` or by its number.
pub const SPR_NAMES: [(&str, u16); 27] = [
    ("xer", 1),
    ("lr", 8),
    ("ctr", 9),
    ("dsisr", 18),
    ("dar", 19),
    ("dec", 22),
    ("sdr1", 25),
    ("srr0", 26),
    ("srr1", 27),
    ("ctrl", 136),
    ("vrsave", 256),
    ("tbl", 268),
    ("tbu", 269),
    ("sprg0", 272),
    ("sprg1", 273),
    ("sprg2", 274),
    ("sprg3", 275),
    ("ear", 282),
    ("tbl-w", 284),
    ("tbu-w", 285),
    ("pvr", 287),
    ("asr", 280),
    ("hid0", 1008),
    ("hid1", 1009),
    ("iabr", 1010),
    ("dabr", 1013),
    ("pir", 1023),
];

/// A register as the `reg` monitor command names it: a core name (`r3`, `pc`, `msr`), an SPR
/// by name (`srr0`) or as `sprN`, or a bare SPR number (decimal, or hex with `0x`).
pub fn parse_register(name: &str) -> Option<Register> {
    let lower = name.to_ascii_lowercase();
    if let Ok(r) = lower.parse::<Register>() {
        return Some(r);
    }
    if let Some((_, n)) = SPR_NAMES.iter().find(|(s, _)| *s == lower) {
        return Some(Register::Spr(*n));
    }
    let n = match lower.strip_prefix("0x") {
        Some(h) => u16::from_str_radix(h, 16).ok()?,
        None => lower.parse::<u16>().ok()?,
    };
    (n < 1024).then_some(Register::Spr(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every register of the description is the layout's, by number, name and width, in the
    /// `g` packet's order; the packet round-trips big-endian.
    #[test]
    fn the_description_and_the_g_layout_agree() {
        let xml = target_xml();
        let regs: Vec<(String, u32, usize)> = xml
            .lines()
            .filter(|l| l.trim_start().starts_with("<reg "))
            .map(|l| {
                let attr = |k: &str| {
                    let from = l.find(&format!(" {k}=\"")).unwrap() + k.len() + 3;
                    l[from..from + l[from..].find('"').unwrap()].to_string()
                };
                (attr("name"), attr("bitsize").parse().unwrap(), attr("regnum").parse().unwrap())
            })
            .collect();
        assert_eq!(regs.len(), COUNT);
        let mut numbers: Vec<usize> = regs.iter().map(|r| r.2).collect();
        numbers.sort_unstable();
        assert_eq!(numbers, (0..COUNT).collect::<Vec<_>>(), "each number once");
        for (name, bits, n) in &regs {
            let r = register(*n).unwrap();
            assert_eq!((name.as_str(), *bits), (r.register.to_string().as_str(), r.bits), "regnum {n}");
        }
        // GDB's numbering for the architecture
        for (n, name) in [(0, "r0"), (31, "r31"), (32, "f0"), (63, "f31"), (64, "pc"), (65, "msr"), (66, "cr"), (67, "lr"), (68, "ctr"), (69, "xer"), (70, "fpscr")] {
            assert_eq!(register(n).unwrap().register.to_string(), name);
        }
        assert!(xml.contains("<architecture>powerpc:common64</architecture>"));
        assert!(xml.contains("org.gnu.gdb.power.core") && xml.contains("org.gnu.gdb.power.fpu"));
        let width: usize = layout().iter().map(|r| r.bits as usize / 4).sum();
        let values: Vec<u64> = (0..COUNT as u64).map(|i| 0x0102_0304_0506_0700 | i).collect();
        let g = encode_all(&values);
        assert_eq!(g.len(), width);
        assert_eq!(width, (32 + 32) * 16 + 16 * 4 + 8 * 3);
        assert_eq!(&g[..16], "0102030405060700", "r0 big-endian, 64 bits");
        let cr = (0..66).map(|n| register(n).unwrap().bits as usize / 4).sum::<usize>();
        assert_eq!(&g[cr..cr + 8], "05060742", "cr: the low 32 bits, big-endian");
        let back = decode_all(g.as_bytes()).unwrap();
        for (r, (a, b)) in layout().iter().zip(values.iter().zip(&back)) {
            let mask = if r.bits == 64 { u64::MAX } else { (1 << r.bits) - 1 };
            assert_eq!(a & mask, *b, "{}", r.register);
        }
        assert_eq!(decode_all(&g.as_bytes()[1..]), None);
        assert_eq!(decode(b"00000001", 64), None);
        assert_eq!(decode(b"8000000000000001", 64), Some(0x8000_0000_0000_0001));
    }

    #[test]
    fn registers_by_name_and_number() {
        assert_eq!(parse_register("r30"), Some(Register::Gpr(30)));
        assert_eq!(parse_register("NIP"), Some(Register::Pc));
        assert_eq!(parse_register("srr0"), Some(Register::Spr(26)));
        assert_eq!(parse_register("spr1013"), Some(Register::Spr(1013)));
        assert_eq!(parse_register("287"), Some(Register::Spr(287)));
        assert_eq!(parse_register("0x3f0"), Some(Register::Spr(1008)));
        assert_eq!(parse_register("1024"), None);
        assert_eq!(parse_register("bogus"), None);
    }
}
