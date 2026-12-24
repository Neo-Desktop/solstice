//! Packed and zoned decimal, as the S/38 decimal instructions treat them (SC21-9037-03
//! AP/CP/CVPZ/CVPZC...): digits 0-9; sign nibbles A C E F plus, B D minus; results carry the
//! preferred signs F (plus) and D (minus); a zero result is plus.  Values fit an `i128`
//! (31 digits < 2^103).

/// A data exception: an invalid digit or sign nibble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataError;

fn sign_neg(s: u8) -> Result<bool, DataError> {
    match s {
        0xA | 0xC | 0xE | 0xF => Ok(false),
        0xB | 0xD => Ok(true),
        _ => Err(DataError),
    }
}

/// What a packed field's leftmost nibble is: a digit, or unused (a field of an even digit
/// count, as CVPZC and EDPD describe it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leading {
    Digit,
    Unused,
}

impl Leading {
    /// The leftmost nibble of a field of `digits` digits (even: unused).
    pub const fn of_digits(digits: usize) -> Leading {
        if digits % 2 == 0 { Leading::Unused } else { Leading::Digit }
    }
}

/// How a packed field's invalid nibbles are taken: a digit above 9 or a sign other than A-F is
/// the data exception (strict: the conversions, MP, DP), or the digit counts modulo 10 and the
/// sign is plus unless B or D (lenient: AP, SP, CP and CVPB take the nibbles as they are).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Strict,
    Lenient,
}

impl Check {
    fn digit(self, d: u8) -> Result<i128, DataError> {
        match self {
            Check::Strict if d > 9 => Err(DataError),
            Check::Strict => Ok(d as i128),
            Check::Lenient => Ok((d % 10) as i128),
        }
    }
    fn negative(self, s: u8) -> Result<bool, DataError> {
        match (self, sign_neg(s)) {
            (_, Ok(n)) => Ok(n),
            (Check::Strict, Err(e)) => Err(e),
            (Check::Lenient, Err(_)) => Ok(false),
        }
    }
}

/// The value of a packed field; `leading` says whether its leftmost nibble is a digit, `check`
/// what an invalid nibble does.
pub fn unpack(b: &[u8], leading: Leading, check: Check) -> Result<i128, DataError> {
    if b.is_empty() {
        return Ok(0);
    }
    let mut v: i128 = 0;
    let n = b.len();
    for (k, &x) in b.iter().enumerate() {
        let hi = x >> 4;
        let lo = x & 15;
        if !(k == 0 && leading == Leading::Unused) {
            v = v * 10 + check.digit(hi)?;
        }
        if k + 1 < n {
            v = v * 10 + check.digit(lo)?;
        } else if check.negative(lo)? {
            v = -v;
        }
    }
    Ok(v)
}

/// The value of a zoned field: digits from the numeric nibbles, the sign from the zone of
/// the rightmost byte; a non-decimal digit nibble or an invalid sign is the data exception.
pub fn unzone(b: &[u8]) -> Result<i128, DataError> {
    let mut v: i128 = 0;
    for &x in b {
        let d = x & 15;
        if d > 9 {
            return Err(DataError);
        }
        v = v * 10 + d as i128;
    }
    let neg = match b.last() {
        Some(&x) => sign_neg(x >> 4)?,
        None => false,
    };
    Ok(if neg { -v } else { v })
}

/// `v` as `len` packed bytes with preferred signs; `true` when significant digits were lost
/// (decimal overflow: the rightmost digits are kept).
pub fn pack(v: i128, len: usize) -> (Vec<u8>, bool) {
    let neg = v < 0;
    let mut m = v.unsigned_abs();
    let mut out = vec![0u8; len];
    if len == 0 {
        return (out, m != 0);
    }
    // rightmost byte: one digit + sign
    let sign = if neg && m != 0 { 0xD } else { 0xF };
    out[len - 1] = (((m % 10) as u8) << 4) | sign;
    m /= 10;
    for k in (0..len - 1).rev() {
        let lo = (m % 10) as u8;
        m /= 10;
        let hi = (m % 10) as u8;
        m /= 10;
        out[k] = (hi << 4) | lo;
    }
    (out, m != 0)
}

/// `v` as `len` zoned bytes: zones F, the rightmost zone the sign (F or D).
pub fn zone(v: i128, len: usize) -> (Vec<u8>, bool) {
    let neg = v < 0;
    let mut m = v.unsigned_abs();
    let mut out = vec![0xF0u8; len];
    for k in (0..len).rev() {
        out[k] = 0xF0 | (m % 10) as u8;
        m /= 10;
    }
    if neg && v != 0 && len > 0 {
        out[len - 1] = (out[len - 1] & 0x0F) | 0xD0;
    }
    (out, m != 0)
}

/// 10^n.
pub fn pow10(n: u32) -> i128 {
    10i128.pow(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_round_trip_and_signs() {
        assert_eq!(unpack(&[0x12, 0x3D], Leading::Digit, Check::Strict), Ok(-123));
        assert_eq!(unpack(&[0x00, 0x01, 0x2F], Leading::Digit, Check::Strict), Ok(12));
        assert_eq!(unpack(&[0x1A, 0x2F], Leading::Digit, Check::Strict), Err(DataError));
        assert_eq!(unpack(&[0x12, 0x30], Leading::Digit, Check::Strict), Err(DataError));
        // an even digit count: the leftmost nibble is not a digit (CVPZC, EDPD)
        assert_eq!(unpack(&[0xA1, 0x2F], Leading::Unused, Check::Strict), Ok(12));
        assert_eq!((Leading::of_digits(4), Leading::of_digits(5)), (Leading::Unused, Leading::Digit));
        assert_eq!(pack(-5, 2), (vec![0x00, 0x5D], false));
        assert_eq!(pack(0, 1), (vec![0x0F], false));
        assert_eq!(pack(1234, 2), (vec![0x23, 0x4F], true));
        // the manual's CVPZC example: 0210261F -> F0F0F2F1F0F2F6F1
        let v = unpack(&[0x02, 0x10, 0x26, 0x1F], Leading::Digit, Check::Strict).unwrap();
        assert_eq!(
            zone(v, 8).0,
            vec![0xF0, 0xF0, 0xF2, 0xF1, 0xF0, 0xF2, 0xF6, 0xF1]
        );
        assert_eq!(unzone(&[0xF1, 0xF2, 0xD3]), Ok(-123));
        assert_eq!(unzone(&[0x40]), Err(DataError));
    }

    /// The lenient reading AP, SP, CP and CVPB take: a digit nibble above 9 counts modulo 10, a
    /// sign nibble other than B/D (0..9 included) is plus; valid fields read as the strict one.
    #[test]
    fn the_lenient_reading_takes_the_nibbles_as_they_are() {
        for b in [vec![0x12, 0x3D], vec![0x00, 0x01, 0x2F], vec![0x0F], vec![0x0D], vec![0x1C], vec![0x1A], vec![0x1E], vec![0x1B]] {
            assert_eq!(unpack(&b, Leading::Digit, Check::Lenient), unpack(&b, Leading::Digit, Check::Strict), "{b:02X?}");
        }
        assert_eq!(unpack(&[0xAB, 0xCD], Leading::Digit, Check::Lenient), Ok(-12));
        assert_eq!(unpack(&[0x12, 0x30], Leading::Digit, Check::Lenient), Ok(123));
        assert_eq!(unpack(&[0xFF, 0xF0], Leading::Digit, Check::Lenient), Ok(555));
        assert_eq!(unpack(&[], Leading::Digit, Check::Lenient), Ok(0));
    }

    /// The packing AP, SP, MP, DP and CVBP share: the low 2n-1 digits, preferred signs, the
    /// overflow flag when a digit is lost (these values and widths were the arithmetic's own
    /// packer's results before it merged into this one).
    #[test]
    fn packing_keeps_the_low_digits_and_flags_the_lost_ones() {
        assert_eq!(pack(0, 4), (vec![0, 0, 0, 0x0F], false));
        assert_eq!(pack(-1, 1), (vec![0x1D], false));
        assert_eq!(pack(123, 2), (vec![0x12, 0x3F], false));
        assert_eq!(pack(-12345, 3), (vec![0x12, 0x34, 0x5D], false));
        assert_eq!(pack(-12345, 2), (vec![0x34, 0x5D], true));
        assert_eq!(pack(100000, 3), (vec![0x00, 0x00, 0x0F], true));
        assert_eq!(pack(2147483647, 6), (vec![0x02, 0x14, 0x74, 0x83, 0x64, 0x7F], false));
        assert_eq!(pack(-2147483648, 8), (vec![0, 0, 0x02, 0x14, 0x74, 0x83, 0x64, 0x8D], false));
        assert_eq!(pack(10i128.pow(31) - 1, 16), (vec![0x99, 0x99, 0x99, 0x99, 0x99, 0x99, 0x99, 0x99, 0x99, 0x99, 0x99, 0x99, 0x99, 0x99, 0x99, 0x9F], false));
        // 32 digits into 31: the leading 1 is lost
        assert_eq!(pack(10i128.pow(31), 16), (vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0F], true));
        assert_eq!(pack(10i128.pow(31), 15), (vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0F], true));
    }
}
