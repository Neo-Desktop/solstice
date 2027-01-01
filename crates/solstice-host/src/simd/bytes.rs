//! The portable kernels: byte strings examined a block at a time.
//!
//! A loop that can stop at any byte is not vectorised.  Each kernel here first asks one question
//! of a whole block, without a branch for each byte, and looks at single bytes only in the block
//! that answers it.

/// The bytes a kernel examines between two branches.
const BLOCK: usize = 64;

/// Tells whether all the bytes are zero.
///
/// # Parameters
/// * `bytes`: the bytes to examine.  An empty slice is all zero.
pub fn is_zero(bytes: &[u8]) -> bool {
    first_other(bytes, 0).is_none()
}

/// Finds the first position of a byte that is not `value`.
///
/// Returns `None` when all the bytes are `value`.
///
/// # Parameters
/// * `bytes`: the bytes to examine.
/// * `value`: the byte to skip.
#[inline]
pub fn first_other(bytes: &[u8], value: u8) -> Option<usize> {
    let all_value = [value; BLOCK];
    let same = BLOCK * bytes.chunks_exact(BLOCK).take_while(|block| **block == all_value).count();
    bytes[same..].iter().position(|b| *b != value).map(|i| same + i)
}

/// Finds the first position where two byte strings are different.
///
/// Only the length that the two have in common is compared.  Returns `None` when that part is
/// equal.
///
/// # Parameters
/// * `a`, `b`: the byte strings to compare.
pub fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    // the whole blocks that are equal, then the bytes from there on
    let equal = BLOCK * a.chunks_exact(BLOCK).zip(b.chunks_exact(BLOCK)).take_while(|(x, y)| x == y).count();
    a[equal..].iter().zip(&b[equal..]).position(|(x, y)| x != y).map(|i| equal + i)
}

/// Finds the first position of `needle` in `data`.
///
/// Returns `None` when `needle` is not there, or is empty.
///
/// # Parameters
/// * `data`: the bytes to search.
/// * `needle`: the byte string to find.
pub fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
    let (first, last) = (*needle.first()?, *needle.last()?);
    // `heads[i]` and `tails[i]` are the first and the last byte of the candidate at `i`
    let tails = data.get(needle.len() - 1..)?;
    let heads = &data[..tails.len()];
    for (k, (h, t)) in heads.chunks(BLOCK).zip(tails.chunks(BLOCK)).enumerate() {
        // both ends are tested: one byte alone (a zero, a blank) is often too common
        let candidate = h.iter().zip(t).fold(false, |any, (h, t)| any | ((*h == first) & (*t == last)));
        if !candidate {
            continue;
        }
        let base = k * BLOCK;
        if let Some(i) = (base..base + h.len()).find(|&i| data[i..i + needle.len()] == *needle) {
            return Some(i);
        }
    }
    None
}

/// Adds the big-endian halfwords of a byte string, as the Internet checksum does (RFC 1071).
///
/// An odd last byte is the high byte of a halfword whose low byte is zero.  The carries are not
/// folded.
///
/// # Parameters
/// * `bytes`: the bytes to add.
pub fn sum_be16(bytes: &[u8]) -> u64 {
    // a u32 holds the sum of 65,537 halfwords at least: each run is shorter than that
    const RUN: usize = 1 << 16;
    bytes
        .chunks(RUN)
        .map(|run| {
            let pairs = run.chunks_exact(2);
            let odd = pairs.remainder().first().map_or(0, |b| u32::from(*b) << 8);
            u64::from(pairs.map(|p| u32::from(u16::from_be_bytes([p[0], p[1]]))).sum::<u32>() + odd)
        })
        .sum()
}

/// Exclusive-ORs a byte string with a four-byte mask, repeated from its start.
///
/// # Parameters
/// * `bytes`: the bytes to change.
/// * `mask`: the mask.  Byte `i` of the string is changed by byte `i % 4` of the mask.
pub fn xor_mask(bytes: &mut [u8], mask: [u8; 4]) {
    let word = u32::from_ne_bytes(mask);
    let mut words = bytes.chunks_exact_mut(4);
    for w in words.by_ref() {
        let masked = u32::from_ne_bytes([w[0], w[1], w[2], w[3]]) ^ word;
        w.copy_from_slice(&masked.to_ne_bytes());
    }
    for (b, m) in words.into_remainder().iter_mut().zip(mask) {
        *b ^= m;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lengths on each side of each block boundary that a kernel has.
    const LENGTHS: [usize; 14] = [0, 1, 2, 3, 7, 8, 9, 63, 64, 65, 127, 128, 129, 300];

    /// Bytes that are the same on each run and have no simple period.
    fn noise(n: usize) -> Vec<u8> {
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    #[test]
    fn one_byte_that_is_not_zero_is_seen_at_every_place() {
        for n in LENGTHS {
            let mut b = vec![0u8; n];
            assert!(is_zero(&b), "{n}");
            for i in 0..n {
                b[i] = 0x80;
                assert!(!is_zero(&b), "byte {i} of {n}");
                assert_eq!(first_other(&b, 0), Some(i), "{n}");
                assert_eq!(first_other(&b, 0x80), if i > 0 { Some(0) } else { (n > 1).then_some(1) }, "{n}");
                b[i] = 0;
            }
        }
    }

    #[test]
    fn the_first_difference_is_found_at_every_place() {
        for n in LENGTHS {
            let a = noise(n);
            assert_eq!(first_difference(&a, &a), None, "{n}");
            for i in 0..n {
                let mut b = a.clone();
                b[i] ^= 1;
                b[n - 1] ^= 2; // a later difference does not hide the first
                assert_eq!(first_difference(&a, &b), Some(i), "byte {i} of {n}");
            }
        }
        assert_eq!(first_difference(b"abc", b"abcd"), None, "the common length only");
    }

    #[test]
    fn a_search_agrees_with_the_plain_one() {
        // two letters only, so that a part of the needle is found often
        let data: Vec<u8> = noise(700).iter().map(|b| b & 1).collect();
        for n in [1, 2, 3, 8, 12, 64, 65, 130] {
            for at in [0, 1, 62, 63, 64, 65, 300, data.len() - n] {
                let needle = &data[at..at + n];
                for from in [0, 1, 40, at] {
                    let plain = data[from..].windows(n).position(|w| w == needle);
                    assert_eq!(find(&data[from..], needle), plain, "{n} bytes of {at}, from {from}");
                }
            }
            assert_eq!(find(&data, &vec![7; n]), None);
        }
        assert_eq!(find(b"ab", b"abc"), None);
        assert_eq!(find(b"ab", b""), None);
        assert_eq!(find(b"", b"a"), None);
    }

    #[test]
    fn the_sum_agrees_with_the_plain_one_past_a_runs_end() {
        for n in LENGTHS.into_iter().chain([65_535, 65_536, 65_537, 200_001]) {
            for b in [noise(n), vec![0xFF; n]] {
                let plain: u64 = b.chunks(2).map(|c| u64::from(c[0]) << 8 | u64::from(*c.get(1).unwrap_or(&0))).sum();
                assert_eq!(sum_be16(&b), plain, "{n}");
            }
        }
    }

    #[test]
    fn the_mask_agrees_with_the_plain_one_and_undoes_itself() {
        let mask = [1, 0x20, 0x83, 0xF4];
        for n in LENGTHS {
            let a = noise(n);
            let mut b = a.clone();
            xor_mask(&mut b, mask);
            let plain: Vec<u8> = a.iter().enumerate().map(|(i, x)| x ^ mask[i % 4]).collect();
            assert_eq!(b, plain, "{n}");
            xor_mask(&mut b, mask);
            assert_eq!(b, a, "{n}");
        }
    }
}
