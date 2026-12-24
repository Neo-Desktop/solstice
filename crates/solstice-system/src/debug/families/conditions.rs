//! A breakpoint's native condition: evaluated at the hit, on the emulation thread, before the
//! machine pauses (no debugger crossing for a hit that does not hold), and its text.
//!
//! The text: `r5 == 0x123`, `hits >= 1000`, `mem[0x2000] == 0011aabb` (the bytes at an
//! effective address; `real[..]` at a real one), `object == OBJ`, joined with `&&`, `||`, `!`
//! and parentheses (`&&` binds tighter).  A comparison is one of `== != < <= > >=`; a memory
//! guard and an object take `==` or `!=`.  A register's value and an address are hex (`0x`
//! optional), a hit count decimal: the rule of [`crate::debug::numbers`].

use solstice_environment::Environment;
use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_machine_ppcas::PowerPcMachine;

use super::symbols::object_at;
use crate::debug::{numbers, parse_compare, Compare, Condition, SiteAddr};

/// Where the hit is: the instruction's effective address, the real it was fetched from, and the
/// placed image (none in a test without one).
#[derive(Clone, Copy)]
pub struct At<'a> {
    pub ea: u64,
    pub real: u64,
    pub env: Option<&'a Environment>,
}

/// Whether `c` holds now, at a breakpoint arrived at `hits` times (this one counted), at `at`
/// (an object condition fails without it).
pub fn holds(c: &Condition, m: &Machine, hits: u64, at: Option<&At<'_>>) -> bool {
    match c {
        Condition::Register { register, compare, value } => compare.holds(m.read(*register), *value),
        Condition::HitCount { compare, value } => compare.holds(hits, *value),
        Condition::Memory { at: SiteAddr::Effective(ea), expect } => m.read_ea(*ea, expect.len() as u64).is_some_and(|b| b == *expect),
        Condition::Memory { at: SiteAddr::Real(r), expect } => m.read_real(*r, expect.len()).is_ok_and(|b| b == *expect),
        Condition::Object(name) => {
            at.and_then(|a| a.env.and_then(|env| object_at(env, a.ea, Some(a.real)))).is_some_and(|(o, _)| o.eq_ignore_ascii_case(name))
        }
        Condition::All(cs) => cs.iter().all(|c| holds(c, m, hits, at)),
        Condition::Any(cs) => cs.iter().any(|c| holds(c, m, hits, at)),
        Condition::Not(c) => !holds(c, m, hits, at),
    }
}

fn op_text(c: Compare) -> &'static str {
    match c {
        Compare::Eq => "==",
        Compare::Ne => "!=",
        Compare::Lt => "<",
        Compare::Le => "<=",
        Compare::Gt => ">",
        Compare::Ge => ">=",
    }
}

fn bytes_text(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The condition as a client writes it (it reads back as itself).
impl std::fmt::Display for Condition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let joined = |f: &mut std::fmt::Formatter<'_>, cs: &[Condition], sep: &str| -> std::fmt::Result {
            for (i, c) in cs.iter().enumerate() {
                if i > 0 {
                    f.write_str(sep)?;
                }
                match c {
                    Condition::All(_) | Condition::Any(_) => write!(f, "({c})")?,
                    _ => write!(f, "{c}")?,
                }
            }
            Ok(())
        };
        match self {
            Condition::Register { register, compare, value } => write!(f, "{register} {} {value:#x}", op_text(*compare)),
            Condition::HitCount { compare, value } => write!(f, "hits {} {value}", op_text(*compare)),
            Condition::Memory { at: SiteAddr::Effective(ea), expect } => write!(f, "mem[{ea:#x}] == {}", bytes_text(expect)),
            Condition::Memory { at: SiteAddr::Real(r), expect } => write!(f, "real[{r:#x}] == {}", bytes_text(expect)),
            Condition::Object(name) => write!(f, "object == {name}"),
            Condition::All(cs) => joined(f, cs, " && "),
            Condition::Any(cs) => joined(f, cs, " || "),
            Condition::Not(c) => write!(f, "!({c})"),
        }
    }
}

/// The deepest nesting of `!` and parentheses a condition may have (deeper is refused: the
/// parser, the evaluation and the text all recurse).
pub const NESTING_MAX: usize = 64;

/// Read a condition's text.
pub fn parse_condition(text: &str) -> Result<Condition, String> {
    let toks = tokens(text)?;
    let mut p = Parser { toks, at: 0, text, depth: 0 };
    let c = p.any()?;
    if p.at < p.toks.len() {
        return Err(format!("condition {text:?}: unexpected {:?}", p.toks[p.at]));
    }
    Ok(c)
}

fn tokens(text: &str) -> Result<Vec<String>, String> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let two = text.get(i..i + 2).unwrap_or("");
        if matches!(two, "&&" | "||" | "==" | "!=" | "<=" | ">=") {
            out.push(two.to_string());
            i += 2;
        } else if "!<>()[]".contains(c) {
            out.push(c.to_string());
            i += 1;
        } else if c.is_ascii_alphanumeric() || "_.$#@".contains(c) {
            let start = i;
            while i < b.len() && ((b[i] as char).is_ascii_alphanumeric() || "_.$#@".contains(b[i] as char)) {
                i += 1;
            }
            out.push(text[start..i].to_string());
        } else {
            return Err(format!("condition {text:?}: unexpected {c:?}"));
        }
    }
    Ok(out)
}

struct Parser<'t> {
    toks: Vec<String>,
    at: usize,
    text: &'t str,
    /// The `!` and parentheses open at `at`.
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&str> {
        self.toks.get(self.at).map(String::as_str)
    }

    fn next(&mut self) -> Result<String, String> {
        let t = self.toks.get(self.at).cloned().ok_or_else(|| format!("condition {:?}: ends too soon", self.text))?;
        self.at += 1;
        Ok(t)
    }

    fn expect(&mut self, want: &str) -> Result<(), String> {
        let t = self.next()?;
        if t != want {
            return Err(format!("condition {:?}: {want:?} expected, not {t:?}", self.text));
        }
        Ok(())
    }

    fn any(&mut self) -> Result<Condition, String> {
        let mut cs = vec![self.all()?];
        while self.peek() == Some("||") {
            self.at += 1;
            cs.push(self.all()?);
        }
        Ok(if cs.len() == 1 { cs.remove(0) } else { Condition::Any(cs) })
    }

    fn all(&mut self) -> Result<Condition, String> {
        let mut cs = vec![self.unary()?];
        while self.peek() == Some("&&") {
            self.at += 1;
            cs.push(self.unary()?);
        }
        Ok(if cs.len() == 1 { cs.remove(0) } else { Condition::All(cs) })
    }

    fn unary(&mut self) -> Result<Condition, String> {
        if !matches!(self.peek(), Some("!") | Some("(")) {
            return self.atom();
        }
        if self.depth >= NESTING_MAX {
            return Err(format!("condition {:?}: nested more than {NESTING_MAX} deep", self.text));
        }
        self.depth += 1;
        let c = if self.next()? == "!" {
            self.unary().map(|c| Condition::Not(Box::new(c)))
        } else {
            self.any().and_then(|c| self.expect(")").map(|_| c))
        };
        self.depth -= 1;
        c
    }

    fn compare(&mut self) -> Result<Compare, String> {
        let t = self.next()?;
        parse_compare(&t).ok_or_else(|| format!("condition {:?}: a comparison (== != < <= > >=) expected, not {t:?}", self.text))
    }

    /// An address or a register's value: hex, `0x` optional.
    fn number(&mut self) -> Result<u64, String> {
        let t = self.next()?;
        numbers::address(&t).ok_or_else(|| format!("condition {:?}: {t:?} is not a hex number", self.text))
    }

    /// A hit count: decimal, hex with `0x`.
    fn count(&mut self) -> Result<u64, String> {
        let t = self.next()?;
        numbers::count(&t).ok_or_else(|| format!("condition {:?}: {t:?} is not a count", self.text))
    }

    /// `==` or `!=`: whether it is `!=`.
    fn equality(&mut self) -> Result<bool, String> {
        match self.compare()? {
            Compare::Eq => Ok(false),
            Compare::Ne => Ok(true),
            c => Err(format!("condition {:?}: {} compares a number; this takes == or !=", self.text, op_text(c))),
        }
    }

    fn atom(&mut self) -> Result<Condition, String> {
        let word = self.next()?;
        let negated = |ne: bool, c: Condition| if ne { Condition::Not(Box::new(c)) } else { c };
        match word.as_str() {
            "hits" => {
                let compare = self.compare()?;
                Ok(Condition::HitCount { compare, value: self.count()? })
            }
            "mem" | "real" => {
                self.expect("[")?;
                let addr = self.number()?;
                self.expect("]")?;
                let ne = self.equality()?;
                let t = self.next()?;
                let digits = t.strip_prefix("0x").unwrap_or(&t);
                let expect = hex_bytes(digits).ok_or_else(|| format!("condition {:?}: {t:?} is not bytes in hex (an even count of digits)", self.text))?;
                let at = if word == "mem" { SiteAddr::Effective(addr) } else { SiteAddr::Real(addr) };
                Ok(negated(ne, Condition::Memory { at, expect }))
            }
            "object" => {
                let ne = self.equality()?;
                Ok(negated(ne, Condition::Object(self.next()?)))
            }
            other => {
                let register: Register = other.parse().map_err(|_| format!("condition {:?}: {other:?} is not a register, hits, mem, real or object", self.text))?;
                let compare = self.compare()?;
                Ok(Condition::Register { register, compare, value: self.number()? })
            }
        }
    }
}

/// Bytes written as hex digits, two per byte.
pub fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    if s.is_empty() || s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_condition_reads_back_as_it_is_written() {
        for text in [
            "r5 == 0x123",
            "hits >= 1000",
            "mem[0x2000] == 0011aabb",
            "real[0x40] == ff",
            "object == OBJ",
            "r3 != 0x0 && hits > 2",
            "(r3 == 0x1 || r4 == 0x2) && !(object == X)",
            "pc == 0x1000 || lr < 0x20 && ctr >= 0x3",
        ] {
            let c = parse_condition(text).unwrap();
            assert_eq!(parse_condition(&c.to_string()).unwrap(), c, "{text} -> {c}");
        }
        let c = parse_condition("pc == 0x1000 || lr < 0x20 && ctr >= 3").unwrap();
        assert!(matches!(&c, Condition::Any(v) if matches!(v[1], Condition::All(_))), "&& binds tighter: {c:?}");
        assert_eq!(parse_condition("object != X").unwrap(), Condition::Not(Box::new(Condition::Object("X".into()))));
        // a value or an address is hex, 0x optional; a hit count decimal (numbers.rs)
        assert_eq!(parse_condition("r3 == 10").unwrap(), parse_condition("r3 == 0x10").unwrap());
        assert_eq!(parse_condition("mem[2000] == 00").unwrap(), parse_condition("mem[0x2000] == 00").unwrap());
        assert_eq!(parse_condition("hits >= 10").unwrap(), Condition::HitCount { compare: Compare::Ge, value: 10 });
        assert_eq!(parse_condition("hits >= 0x10").unwrap(), Condition::HitCount { compare: Compare::Ge, value: 16 });
    }

    #[test]
    fn a_malformed_condition_is_refused_with_why() {
        for (text, why) in [
            ("", "ends too soon"),
            ("r5 = 1", "unexpected '='"),
            ("r40 == 1", "not a register"),
            ("hits >= x", "not a count"),
            ("hits >= ff", "not a count"),
            ("r3 == zz", "not a hex number"),
            ("mem[0x10] == 123", "even count"),
            ("mem[0x10] < 12", "takes == or !="),
            ("(r3 == 1", "ends too soon"),
            ("(r3 == 1 r4", "\")\" expected"),
            ("r3 == 1 r4", "unexpected \"r4\""),
            (format!("{}r3 == 1", "!".repeat(NESTING_MAX + 1)).as_str(), "nested more than 64 deep"),
            (format!("{}r3 == 1{}", "(".repeat(NESTING_MAX + 1), ")".repeat(NESTING_MAX + 1)).as_str(), "nested more than 64 deep"),
            ("(".repeat(1_000_000).as_str(), "nested more than 64 deep"),
        ] {
            let e = parse_condition(text).unwrap_err();
            assert!(e.contains(why), "{}: {e}", &text[..text.len().min(80)]);
        }
        let deepest = format!("{}!(r3 == 1{}", "(".repeat(NESTING_MAX - 2), ")".repeat(NESTING_MAX - 1));
        assert!(parse_condition(&deepest).is_ok(), "{NESTING_MAX} deep is taken");
    }
}
