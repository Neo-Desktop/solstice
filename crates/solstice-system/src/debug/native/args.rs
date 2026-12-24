//! A request's arguments: the members beside `id`, `op` and `token`.  A number is a JSON
//! integer, or a string read by the rule of [`crate::debug::numbers`]: an address or value hex
//! with or without `0x` (as the records write it, so a record's `pc` goes back as it came), a
//! count or length decimal (hex with `0x`); a register is named as the records name it (`r3`,
//! `pc`, `spr272`).  A breakpoint's condition and a write's target are the families' syntax
//! (`families::conditions::parse_condition`, `families::symbols::parse_target`).

use solstice_formats::json::{Object, Value};
use solstice_machine_ppcas::machine::Register;

use crate::debug::{numbers, DebugError};

fn bad(why: String) -> DebugError {
    DebugError::new("bad-request", why)
}

/// An address or value given as a JSON integer or a hex string (`0x` optional).
pub fn number_of(key: &str, v: &Value) -> Result<u64, DebugError> {
    match v {
        Value::Int(n) if *n >= 0 => Ok(*n as u64),
        Value::String(s) => numbers::address(s).ok_or_else(|| bad(format!("{key}: {s:?} is not a hex number"))),
        _ => Err(bad(format!("{key}: a number (an integer, or a hex string)"))),
    }
}

/// A count or length given as a JSON integer or a string, decimal (hex with `0x`).
pub fn count_of(key: &str, v: &Value) -> Result<u64, DebugError> {
    match v {
        Value::Int(n) if *n >= 0 => Ok(*n as u64),
        Value::String(s) => numbers::count(s).ok_or_else(|| bad(format!("{key}: {s:?} is not a count (decimal, or hex with 0x)"))),
        _ => Err(bad(format!("{key}: a count (an integer, or a decimal string)"))),
    }
}

/// `key`'s address or value, when given.
pub fn opt_u64(args: &Object, key: &str) -> Result<Option<u64>, DebugError> {
    args.get(key).filter(|v| **v != Value::Null).map(|v| number_of(key, v)).transpose()
}

/// `key`'s count, when given.
pub fn opt_count(args: &Object, key: &str) -> Result<Option<u64>, DebugError> {
    args.get(key).filter(|v| **v != Value::Null).map(|v| count_of(key, v)).transpose()
}

/// `key`'s number, required.
pub fn u64_of(args: &Object, key: &str) -> Result<u64, DebugError> {
    opt_u64(args, key)?.ok_or_else(|| bad(format!("{key}: required")))
}

/// `key`'s flag (`false` when not given).
pub fn flag(args: &Object, key: &str) -> Result<bool, DebugError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(bad(format!("{key}: true or false"))),
    }
}

/// `key`'s text, when given.
pub fn opt_str<'a>(args: &'a Object, key: &str) -> Result<Option<&'a str>, DebugError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(bad(format!("{key}: a string"))),
    }
}

/// A register's name.
pub fn register(name: &str) -> Result<Register, DebugError> {
    name.trim().parse::<Register>().map_err(|_| bad(format!("no register {name:?}")))
}

/// `key`'s registers: an array of names, or one string of names separated by spaces or commas;
/// `None` when not given.
pub fn registers(args: &Object, key: &str) -> Result<Option<Vec<Register>>, DebugError> {
    let names: Vec<String> = match args.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) => s.split(|c: char| c == ',' || c.is_whitespace()).filter(|w| !w.is_empty()).map(str::to_string).collect(),
        Some(Value::Array(a)) => a.iter().map(|v| v.as_str().map(str::to_string).ok_or_else(|| bad(format!("{key}: register names")))).collect::<Result<_, _>>()?,
        Some(_) => return Err(bad(format!("{key}: register names"))),
    };
    names.iter().map(|n| register(n)).collect::<Result<Vec<_>, _>>().map(Some)
}

/// Bytes as hex, two digits each.
pub fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Hex digits (spaces allowed) as bytes.
pub fn bytes_of(key: &str, text: &str) -> Result<Vec<u8>, DebugError> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if digits.len() % 2 != 0 {
        return Err(bad(format!("{key}: an even number of hex digits")));
    }
    digits
        .chunks(2)
        .map(|p| std::str::from_utf8(p).ok().and_then(|s| u8::from_str_radix(s, 16).ok()).ok_or_else(|| bad(format!("{key}: hex digits"))))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_integers_or_hex_strings() {
        let o = Object::new().with("a", 64u64).with("b", "0x8000000000400100").with("c", "1000").with("d", -1i64).with("e", "xyz");
        assert_eq!(u64_of(&o, "a").unwrap(), 64);
        assert_eq!(u64_of(&o, "b").unwrap(), 0x8000_0000_0040_0100);
        assert_eq!(u64_of(&o, "c").unwrap(), 0x1000, "a string is hex, as the records write it");
        for k in ["d", "e", "missing"] {
            assert_eq!(u64_of(&o, k).unwrap_err().kind, "bad-request", "{k}");
        }
        assert_eq!(opt_u64(&o, "missing").unwrap(), None);
        // counts are decimal, as written
        assert_eq!(opt_count(&o, "a").unwrap(), Some(64));
        assert_eq!(opt_count(&o, "c").unwrap(), Some(1000), "a count's string is decimal");
        assert_eq!(opt_count(&o, "b").unwrap(), Some(0x8000_0000_0040_0100), "hex with 0x");
        for k in ["d", "e"] {
            assert_eq!(opt_count(&o, k).unwrap_err().kind, "bad-request", "{k}");
        }
    }

    #[test]
    fn registers_and_bytes_parse() {
        let o = Object::new().with("r", "pc lr,r3").with("bad", "r99");
        assert_eq!(registers(&o, "r").unwrap(), Some(vec![Register::Pc, Register::Lr, Register::Gpr(3)]));
        assert_eq!(registers(&o, "bad").unwrap_err().kind, "bad-request");
        assert_eq!(bytes_of("b", "de ad").unwrap(), [0xde, 0xad]);
        assert!(bytes_of("b", "abc").is_err());
    }
}
