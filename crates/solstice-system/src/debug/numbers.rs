//! Numbers as a client writes them: one rule for the native API, `solstice debug`, GDB's
//! `monitor` commands, conditions, targets and symbol manifests.
//!
//! * An address, an offset or a value (a register's, a compared one) is hex, as the stop
//!   records write it: `0x` optional, so a record's `pc` goes back as it came.
//! * A count (instructions to step, a length, a hit count, a breakpoint's number) is decimal;
//!   with `0x` it is hex.
//! * In JSON an integer is always its value; a string follows the two rules above.
//!
//! `_` may separate digits in either.

fn digits(text: &str) -> String {
    text.trim().replace('_', "")
}

/// An address, offset or value: hex, `0x` optional.
pub fn address(text: &str) -> Option<u64> {
    let t = digits(text);
    let h = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(&t);
    if h.is_empty() || h.starts_with('+') {
        return None;
    }
    u64::from_str_radix(h, 16).ok()
}

/// A count: decimal, or hex with `0x`.
pub fn count(text: &str) -> Option<u64> {
    let t = digits(text);
    match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) if !h.is_empty() && !h.starts_with('+') => u64::from_str_radix(h, 16).ok(),
        Some(_) => None,
        None if t.bytes().all(|b| b.is_ascii_digit()) => t.parse().ok(),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_hex_and_counts_decimal() {
        assert_eq!(address("0x8000000000400100"), Some(0x8000_0000_0040_0100));
        assert_eq!(address("8000000000400100"), Some(0x8000_0000_0040_0100), "a record's pc goes back as it came");
        assert_eq!(address("1000"), Some(0x1000));
        assert_eq!(address("0X1_000"), Some(0x1000));
        assert_eq!(count("1000"), Some(1000));
        assert_eq!(count("0x40"), Some(64));
        assert_eq!(count(" 30 "), Some(30));
        for bad in ["", "0x", "zz", "+1", "0x+1", "-1", "1g", "10000000000000000"] {
            assert_eq!(address(bad), None, "{bad:?}");
        }
        for bad in ["", "0x", "ff", "+1", "-1", "1.5", "0x+1"] {
            assert_eq!(count(bad), None, "{bad:?}");
        }
    }
}
