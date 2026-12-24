//! The snippet input: a TOML document, parsed with the workspace's own TOML reader.
//!
//! ```toml
//! pc = "handler"                 # entry: a label or a number
//! ram = "0x10000"                # optional flat RAM at real 0 (default: none)
//!
//! [labels]                       # names for addresses, usable anywhere a value is
//! handler = "0x1000"
//! buffer  = "0x8000"
//!
//! [mode]                         # defaults: 64-bit, tags inactive, translation off
//! bits = 64                      # 64 or 32 -> MSR[SF]
//! tags_active = false            # MSR[TA]
//! translation = false            # MSR[IR]|MSR[DR]; off is real (identity) mode
//!
//! [registers]                    # initial registers; r0..r31, lr, ctr, cr, xer, msr, pc
//! r2 = "0x8000000000008000"
//! lr = "return-sentinel"         # the keyword resolves to [stop].sentinel
//!
//! [stop]
//! sentinel = "0xffff0000"        # LR set here; reaching it is a clean stop (default 0xffff0000)
//! address  = "0x2000"            # optional explicit stop address
//! limit    = 1000000             # instruction limit (default 1000000)
//!
//! [[memory]]                     # bytes placed before the run; pages are mapped
//! at   = "handler"               # label or number
//! hex  = "3c601234..."           # OR text = "..." OR ebcdic = "..." OR zeros = 256
//!
//! [expect.registers]             # expected final register values
//! r3 = "0x8000000000001234"
//!
//! [[expect.memory]]              # expected final memory contents
//! at   = "buffer"
//! text = "snippet ok"
//!
//! [expect]
//! preserved = ["r1", "r2", "r13", "r30", "r31"]   # must be unchanged across the run
//! ```
//!
//! A value that names a register, an address or content is a string: a number in
//! `0x`/`0o`/`0b`/decimal form (underscores allowed), a label, or the keyword
//! `return-sentinel` (= `sentinel`).  Content is one of `hex`, `text` (ASCII), `ebcdic`
//! (code page 037) or `zeros = N` (N zero bytes, which only maps the range).

use std::collections::BTreeMap;

use solstice_formats::toml::{self, Table, Value};

/// A named architected register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegRef {
    /// General-purpose register `0..=31`.
    Gpr(u8),
    Lr,
    Ctr,
    Cr,
    Xer,
    Msr,
    Pc,
}

impl RegRef {
    /// The register a name denotes, if any (`r0`..`r31`, `lr`, `ctr`, `cr`, `xer`, `msr`, `pc`).
    pub fn parse(name: &str) -> Option<RegRef> {
        let n = name.trim().to_ascii_lowercase();
        match n.as_str() {
            "lr" => Some(RegRef::Lr),
            "ctr" => Some(RegRef::Ctr),
            "cr" => Some(RegRef::Cr),
            "xer" => Some(RegRef::Xer),
            "msr" => Some(RegRef::Msr),
            "pc" => Some(RegRef::Pc),
            _ => n
                .strip_prefix('r')
                .and_then(|d| d.parse::<u8>().ok())
                .filter(|&i| i < 32)
                .map(RegRef::Gpr),
        }
    }

    /// The name this register prints under.
    pub fn name(self) -> String {
        match self {
            RegRef::Gpr(i) => format!("r{i}"),
            RegRef::Lr => "lr".into(),
            RegRef::Ctr => "ctr".into(),
            RegRef::Cr => "cr".into(),
            RegRef::Xer => "xer".into(),
            RegRef::Msr => "msr".into(),
            RegRef::Pc => "pc".into(),
        }
    }
}

/// The three MSR choices a snippet makes.
#[derive(Debug, Clone, Copy)]
pub struct Mode {
    /// 64-bit mode (`MSR[SF]`).
    pub bits64: bool,
    /// Tags active mode (`MSR[TA]`).
    pub tags_active: bool,
    /// Translation on (`MSR[IR]` and `MSR[DR]`); off is real (identity) mode.
    pub translation: bool,
}

impl Default for Mode {
    fn default() -> Self {
        Mode { bits64: true, tags_active: false, translation: false }
    }
}

/// A block of bytes placed in memory, or expected there, at a real address.
#[derive(Debug, Clone)]
pub struct MemBlock {
    pub at: u64,
    pub bytes: Vec<u8>,
}

/// A parsed snippet.
#[derive(Debug, Clone)]
pub struct Spec {
    /// Flat RAM at real 0, in bytes (0 = none; only declared ranges are mapped).
    pub ram: u64,
    /// The entry point.
    pub pc: u64,
    pub mode: Mode,
    /// Initial register values, in declaration order.
    pub registers: Vec<(RegRef, u64)>,
    /// Bytes to place before the run.
    pub memory: Vec<MemBlock>,
    /// The return sentinel: `blr` to here (or any branch to it) is a clean stop.
    pub sentinel: u64,
    /// An explicit stop address, if any.
    pub stop_address: Option<u64>,
    /// The instruction limit.
    pub limit: u64,
    /// Expected final register values.
    pub expect_registers: Vec<(RegRef, u64)>,
    /// Expected final memory contents.
    pub expect_memory: Vec<MemBlock>,
    /// Registers that must be unchanged from their initial value across the run.
    pub preserved: Vec<RegRef>,
}

/// Parse a snippet from TOML text.
pub fn parse(text: &str) -> Result<Spec, String> {
    let root = toml::parse(text).map_err(|e| format!("TOML: {e}"))?;

    let labels = resolve_labels(&root)?;
    let mode = parse_mode(&root)?;

    // The stop condition first: register values may use the sentinel keyword.
    let stop = root.table("stop");
    let sentinel = match stop.and_then(|t| t.get("sentinel")) {
        Some(v) => value_to_u64(v, &labels, 0, "stop.sentinel")?,
        None => 0xFFFF_0000,
    };
    let stop_address = match stop.and_then(|t| t.get("address")) {
        Some(v) => Some(value_to_u64(v, &labels, sentinel, "stop.address")?),
        None => None,
    };
    let limit = match stop.and_then(|t| t.get("limit")) {
        Some(v) => v.as_u64().ok_or_else(|| "stop.limit must be a number".to_string())?,
        None => 1_000_000,
    };

    let ram = match root.get("ram") {
        Some(v) => value_to_u64(v, &labels, sentinel, "ram")?,
        None => 0,
    };

    let pc = match root.get("pc") {
        Some(v) => value_to_u64(v, &labels, sentinel, "pc")?,
        None => return Err("a snippet needs `pc` (the entry point)".into()),
    };

    let registers = parse_registers(root.table("registers"), &labels, sentinel)?;
    let expect_registers = {
        let t = root.table("expect").and_then(|e| e.table("registers"));
        parse_registers(t, &labels, sentinel)?
    };

    let memory = parse_memory(root.get("memory"), &labels, sentinel, "memory")?;
    let expect_memory = {
        let m = root.table("expect").and_then(|e| e.get("memory"));
        parse_memory(m, &labels, sentinel, "expect.memory")?
    };

    let preserved = match root.table("expect").and_then(|e| e.get("preserved")) {
        Some(v) => {
            let arr = v.as_array().ok_or_else(|| "expect.preserved must be an array".to_string())?;
            arr.iter()
                .map(|e| {
                    let name = e.as_str().ok_or_else(|| "expect.preserved names are strings".to_string())?;
                    RegRef::parse(name).ok_or_else(|| format!("expect.preserved: unknown register {name}"))
                })
                .collect::<Result<Vec<_>, _>>()?
        }
        None => Vec::new(),
    };

    Ok(Spec {
        ram,
        pc,
        mode,
        registers,
        memory,
        sentinel,
        stop_address,
        limit,
        expect_registers,
        expect_memory,
        preserved,
    })
}

fn parse_mode(root: &Table) -> Result<Mode, String> {
    let mut mode = Mode::default();
    if let Some(t) = root.table("mode") {
        if let Some(v) = t.get("bits") {
            mode.bits64 = match v.as_u64() {
                Some(64) => true,
                Some(32) => false,
                _ => return Err("mode.bits must be 64 or 32".into()),
            };
        }
        if let Some(v) = t.get("tags_active") {
            mode.tags_active = v.as_bool().ok_or_else(|| "mode.tags_active must be a boolean".to_string())?;
        }
        if let Some(v) = t.get("translation") {
            mode.translation = v.as_bool().ok_or_else(|| "mode.translation must be a boolean".to_string())?;
        }
    }
    Ok(mode)
}

fn resolve_labels(root: &Table) -> Result<BTreeMap<String, u64>, String> {
    let mut out = BTreeMap::new();
    if let Some(t) = root.table("labels") {
        for (k, v) in t.iter() {
            // Labels are plain numbers; they do not reference other labels.
            let n = match v {
                Value::Integer(i) => *i as u64,
                Value::String(s) => parse_number(s).ok_or_else(|| format!("label {k}: not a number: {s}"))?,
                _ => return Err(format!("label {k} must be a number or a hex string")),
            };
            out.insert(k.to_string(), n);
        }
    }
    Ok(out)
}

fn parse_registers(
    t: Option<&Table>,
    labels: &BTreeMap<String, u64>,
    sentinel: u64,
) -> Result<Vec<(RegRef, u64)>, String> {
    let mut out = Vec::new();
    if let Some(t) = t {
        for (k, v) in t.iter() {
            let reg = RegRef::parse(k).ok_or_else(|| format!("unknown register {k}"))?;
            let val = value_to_u64(v, labels, sentinel, k)?;
            out.push((reg, val));
        }
    }
    Ok(out)
}

fn parse_memory(
    v: Option<&Value>,
    labels: &BTreeMap<String, u64>,
    sentinel: u64,
    what: &str,
) -> Result<Vec<MemBlock>, String> {
    let mut out = Vec::new();
    let Some(v) = v else { return Ok(out) };
    let arr = v.as_array().ok_or_else(|| format!("{what} must be an array of tables"))?;
    for (i, e) in arr.iter().enumerate() {
        let t = e.as_table().ok_or_else(|| format!("{what}[{i}] must be a table"))?;
        let at = t
            .get("at")
            .ok_or_else(|| format!("{what}[{i}] needs `at`"))
            .and_then(|a| value_to_u64(a, labels, sentinel, &format!("{what}[{i}].at")))?;
        let bytes = block_bytes(t, &format!("{what}[{i}]"))?;
        out.push(MemBlock { at, bytes });
    }
    Ok(out)
}

/// The bytes a memory table declares: exactly one of `hex`, `text`, `ebcdic` or `zeros`.
fn block_bytes(t: &Table, what: &str) -> Result<Vec<u8>, String> {
    let mut found: Option<Vec<u8>> = None;
    let mut set = |b: Vec<u8>| -> Result<(), String> {
        if found.is_some() {
            return Err(format!("{what}: give only one of hex/text/ebcdic/zeros"));
        }
        found = Some(b);
        Ok(())
    };
    if let Some(v) = t.get("hex") {
        let s = v.as_str().ok_or_else(|| format!("{what}.hex must be a string"))?;
        set(parse_hex(s).ok_or_else(|| format!("{what}.hex is not hex"))?)?;
    }
    if let Some(v) = t.get("text") {
        let s = v.as_str().ok_or_else(|| format!("{what}.text must be a string"))?;
        set(s.as_bytes().to_vec())?;
    }
    if let Some(v) = t.get("ebcdic") {
        let s = v.as_str().ok_or_else(|| format!("{what}.ebcdic must be a string"))?;
        let b = solstice_formats::ebcdic::cp037_encode(s)
            .map_err(|c| format!("{what}.ebcdic: no code-page-037 byte for {c:?}"))?;
        set(b)?;
    }
    if let Some(v) = t.get("zeros") {
        let n = v.as_u64().ok_or_else(|| format!("{what}.zeros must be a count"))?;
        set(vec![0u8; n as usize])?;
    }
    found.ok_or_else(|| format!("{what}: needs hex/text/ebcdic/zeros"))
}

/// A value as an address or register content: a number, a label, or the sentinel keyword.
fn value_to_u64(v: &Value, labels: &BTreeMap<String, u64>, sentinel: u64, what: &str) -> Result<u64, String> {
    match v {
        Value::Integer(i) => Ok(*i as u64),
        Value::String(s) => {
            let t = s.trim();
            if t.eq_ignore_ascii_case("return-sentinel") || t.eq_ignore_ascii_case("sentinel") {
                return Ok(sentinel);
            }
            if let Some(n) = parse_number(t) {
                return Ok(n);
            }
            labels
                .get(t)
                .copied()
                .ok_or_else(|| format!("{what}: not a number, a label or a keyword: {s}"))
        }
        _ => Err(format!("{what} must be a number or a string")),
    }
}

/// A number in `0x`/`0o`/`0b`/decimal form, underscores allowed, held in 64 bits.
pub fn parse_number(v: &str) -> Option<u64> {
    let s = v.trim().to_ascii_lowercase();
    let (radix, digits) = if let Some(d) = s.strip_prefix("0x") {
        (16, d)
    } else if let Some(d) = s.strip_prefix("0o") {
        (8, d)
    } else if let Some(d) = s.strip_prefix("0b") {
        (2, d)
    } else {
        (10, s.as_str())
    };
    let digits = digits.replace('_', "");
    if digits.is_empty() {
        return None;
    }
    u64::from_str_radix(&digits, radix).ok()
}

/// A hex byte string (whitespace allowed); an even number of hex digits.
pub fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let digits: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.len() % 2 != 0 {
        return None;
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok())
        .collect()
}
