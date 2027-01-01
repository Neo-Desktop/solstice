//! SHA-256's compression function (FIPS 180-4, section 6.2.2), on the CPU's own SHA-256
//! instructions where it has them: the SHA extensions of x86-64, and FEAT_SHA256 of AArch64.

/// The length of a message block, in bytes.
pub const BLOCK: usize = 64;

/// The round constants (FIPS 180-4, section 4.2.2).
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// A compression function: the state, and a whole number of blocks.
type Compress = fn(&mut [u32; 8], &[u8]);

/// Adds message blocks to a SHA-256 state.
///
/// # Parameters
/// * `state`: the eight words of the hash value, changed in place.
/// * `blocks`: the message.
///
/// # Panics
/// Panics when the length of `blocks` is not a multiple of 64.
pub fn compress(state: &mut [u32; 8], blocks: &[u8]) {
    assert_eq!(blocks.len() % BLOCK, 0, "whole blocks");
    native().map_or(portable as Compress, |(_, f)| f)(state, blocks);
}

/// Gives the name of the instructions that [`compress`] uses on this CPU, for a report.
pub fn backend() -> &'static str {
    native().map_or("portable", |(name, _)| name)
}

/// Gives the name and the function of this CPU's own instructions, or `None` when it has none.
///
/// The standard library keeps the answer of the CPU, so a call costs a load and a test.
#[cfg(target_arch = "x86_64")]
fn native() -> Option<(&'static str, Compress)> {
    let has = is_x86_feature_detected!("sha") && is_x86_feature_detected!("ssse3") && is_x86_feature_detected!("sse4.1");
    // SAFETY: the CPU has every feature `x86::compress` is compiled for.
    has.then_some(("x86 SHA extensions", |state, blocks| unsafe { x86::compress(state, blocks) }))
}

#[cfg(target_arch = "aarch64")]
fn native() -> Option<(&'static str, Compress)> {
    let has = std::arch::is_aarch64_feature_detected!("sha2");
    // SAFETY: the CPU has every feature `arm::compress` is compiled for.
    has.then_some(("AArch64 SHA-256", |state, blocks| unsafe { arm::compress(state, blocks) }))
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn native() -> Option<(&'static str, Compress)> {
    None
}

/// The compression function in plain Rust, for a CPU with no instructions of its own.
///
/// # Parameters
/// As for [`compress`].
pub fn portable(state: &mut [u32; 8], blocks: &[u8]) {
    for block in blocks.chunks_exact(BLOCK) {
        let mut w = [0u32; 64];
        for (word, b) in w.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::{BLOCK, K};
    use std::arch::x86_64::*;

    /// The compression function on the SHA extensions.
    ///
    /// # Parameters
    /// As for [`super::compress`].
    ///
    /// # Safety
    /// The CPU must have SHA, SSSE3 and SSE4.1.
    #[target_feature(enable = "sha,sse2,ssse3,sse4.1")]
    pub unsafe fn compress(state: &mut [u32; 8], blocks: &[u8]) {
        // the message's words are big-endian
        let swap = _mm_set_epi64x(0x0C0D_0E0F_0809_0A0B, 0x0405_0607_0001_0203);
        // the instructions hold the state as ABEF and CDGH, not as ABCD and EFGH
        let badc = _mm_shuffle_epi32(_mm_loadu_si128(state.as_ptr().cast()), 0xB1);
        let hgfe = _mm_shuffle_epi32(_mm_loadu_si128(state.as_ptr().add(4).cast()), 0x1B);
        let mut abef = _mm_alignr_epi8(badc, hgfe, 8);
        let mut cdgh = _mm_blend_epi16(hgfe, badc, 0xF0);

        for block in blocks.chunks_exact(BLOCK) {
            let before = (abef, cdgh);
            // the last sixteen words of the message schedule, the oldest four first
            let mut w = [_mm_setzero_si128(); 4];
            for (i, four) in w.iter_mut().enumerate() {
                *four = _mm_shuffle_epi8(_mm_loadu_si128(block.as_ptr().add(16 * i).cast()), swap);
            }
            for (i, k) in K.chunks_exact(4).enumerate() {
                if i >= 4 {
                    let w7 = _mm_alignr_epi8(w[3], w[2], 4);
                    let next = _mm_sha256msg2_epu32(_mm_add_epi32(_mm_sha256msg1_epu32(w[0], w[1]), w7), w[3]);
                    w = [w[1], w[2], w[3], next];
                }
                let wk = _mm_add_epi32(w[i.min(3)], _mm_loadu_si128(k.as_ptr().cast()));
                cdgh = _mm_sha256rnds2_epu32(cdgh, abef, wk);
                abef = _mm_sha256rnds2_epu32(abef, cdgh, _mm_shuffle_epi32(wk, 0x0E));
            }
            abef = _mm_add_epi32(abef, before.0);
            cdgh = _mm_add_epi32(cdgh, before.1);
        }

        let feba = _mm_shuffle_epi32(abef, 0x1B);
        let dchg = _mm_shuffle_epi32(cdgh, 0xB1);
        _mm_storeu_si128(state.as_mut_ptr().cast(), _mm_blend_epi16(feba, dchg, 0xF0));
        _mm_storeu_si128(state.as_mut_ptr().add(4).cast(), _mm_alignr_epi8(dchg, feba, 8));
    }
}

#[cfg(target_arch = "aarch64")]
mod arm {
    use super::{BLOCK, K};
    use std::arch::aarch64::*;

    /// The compression function on the AArch64 SHA-256 instructions.
    ///
    /// # Parameters
    /// As for [`super::compress`].
    ///
    /// # Safety
    /// The CPU must have FEAT_SHA256.
    #[target_feature(enable = "neon,sha2")]
    pub unsafe fn compress(state: &mut [u32; 8], blocks: &[u8]) {
        let mut abcd = vld1q_u32(state.as_ptr());
        let mut efgh = vld1q_u32(state.as_ptr().add(4));

        for block in blocks.chunks_exact(BLOCK) {
            let before = (abcd, efgh);
            // the last sixteen words of the message schedule, the oldest four first
            let mut w = [vdupq_n_u32(0); 4];
            for (i, four) in w.iter_mut().enumerate() {
                // the message's words are big-endian
                *four = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block.as_ptr().add(16 * i))));
            }
            for (i, k) in K.chunks_exact(4).enumerate() {
                if i >= 4 {
                    let next = vsha256su1q_u32(vsha256su0q_u32(w[0], w[1]), w[2], w[3]);
                    w = [w[1], w[2], w[3], next];
                }
                let wk = vaddq_u32(w[i.min(3)], vld1q_u32(k.as_ptr()));
                let abcd_was = abcd;
                abcd = vsha256hq_u32(abcd, efgh, wk);
                efgh = vsha256h2q_u32(efgh, abcd_was, wk);
            }
            abcd = vaddq_u32(abcd, before.0);
            efgh = vaddq_u32(efgh, before.1);
        }

        vst1q_u32(state.as_mut_ptr(), abcd);
        vst1q_u32(state.as_mut_ptr().add(4), efgh);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

    /// FIPS 180-4's example: the message "abc", padded to one block.
    #[test]
    fn the_standards_one_block_message() {
        let mut block = [0u8; BLOCK];
        block[..4].copy_from_slice(b"abc\x80");
        block[63] = 24;
        let want = [0xba7816bf, 0x8f01cfea, 0x414140de, 0x5dae2223, 0xb00361a3, 0x96177a9c, 0xb410ff61, 0xf20015ad];
        for f in [portable as Compress, compress] {
            let mut state = START;
            f(&mut state, &block);
            assert_eq!(state, want);
        }
    }

    /// The CPU's instructions (where this host has them) and the plain code give one result.
    #[test]
    fn the_cpus_instructions_agree_with_the_portable_code() {
        let data: Vec<u8> = (0..9 * BLOCK as u32).map(|i| (i.wrapping_mul(0x9E37_79B1) >> 24) as u8).collect();
        for n in 0..=9 {
            let (mut a, mut b) = (START, START);
            portable(&mut a, &data[..n * BLOCK]);
            compress(&mut b, &data[..n * BLOCK]);
            assert_eq!(a, b, "{n} blocks, {}", backend());
        }
    }

    #[test]
    #[should_panic(expected = "whole blocks")]
    fn a_part_of_a_block_is_refused() {
        compress(&mut START.clone(), &[0; 65]);
    }
}
