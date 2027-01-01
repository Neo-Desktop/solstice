//! SHA-256 (FIPS 180-4), for naming a derived file by the bytes it was derived from.

use solstice_host::simd::sha256_blocks;

/// The length of a message block, in bytes.
const BLOCK: usize = 64;

/// A SHA-256 digest in progress: `update` with the bytes in order, then `finish`.
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; BLOCK],
    filled: usize,
    length: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Sha256 {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            block: [0; BLOCK],
            filled: 0,
            length: 0,
        }
    }

    /// Adds bytes to the message.
    ///
    /// # Parameters
    /// * `data`: the next bytes of the message, in any number.
    pub fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        if self.filled > 0 {
            let take = (BLOCK - self.filled).min(data.len());
            self.block[self.filled..self.filled + take].copy_from_slice(&data[..take]);
            self.filled += take;
            data = &data[take..];
            if self.filled < BLOCK {
                return;
            }
            sha256_blocks(&mut self.state, &self.block);
            self.filled = 0;
        }
        // all the whole blocks in one call: the choice of instructions is made once
        let (blocks, rest) = data.split_at(data.len() - data.len() % BLOCK);
        sha256_blocks(&mut self.state, blocks);
        self.block[..rest.len()].copy_from_slice(rest);
        self.filled = rest.len();
    }

    /// The digest of everything `update` was given.
    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.length.wrapping_mul(8);
        let mut tail = [0u8; 72];
        tail[0] = 0x80;
        let pad = if self.filled < 56 { 56 - self.filled } else { 120 - self.filled };
        tail[pad..pad + 8].copy_from_slice(&bits.to_be_bytes());
        let length = self.length;
        self.update(&tail[..pad + 8]);
        self.length = length;
        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

/// The digest of `data`.
pub fn digest(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finish()
}

/// `bytes` as lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 * bytes.len());
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// The digest of `data`, as lowercase hex.
pub fn hex_digest(data: &[u8]) -> String {
    hex(&digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_standards_test_vectors() {
        assert_eq!(hex_digest(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex_digest(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            hex_digest(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn a_million_bytes_fed_in_uneven_pieces() {
        let data = vec![b'a'; 1_000_000];
        let mut h = Sha256::new();
        let mut at = 0;
        let mut step = 1;
        while at < data.len() {
            let take = step.min(data.len() - at);
            h.update(&data[at..at + take]);
            at += take;
            step = step * 3 % 257 + 1;
        }
        assert_eq!(hex(&h.finish()), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }

    #[test]
    fn every_length_around_a_block_boundary_agrees_with_one_update() {
        let data: Vec<u8> = (0..200u32).map(|i| (i * 7 + 3) as u8).collect();
        for n in 50..130 {
            let mut h = Sha256::new();
            h.update(&data[..n / 2]);
            h.update(&data[n / 2..n]);
            assert_eq!(h.finish(), digest(&data[..n]), "{n}");
        }
    }
}
