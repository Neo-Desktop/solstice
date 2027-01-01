//! Measures each kernel of `solstice_host::simd` against the plain loop it replaces, on
//! synthetic loads of the sizes the machine uses:
//!
//!     cargo run --release -p solstice-host --example simd_bench
//!
//! Each line gives the best of several runs, in GB/s.

use std::hint::black_box;
use std::time::{Duration, Instant};

use solstice_host::simd;

/// The plain loops, as the workspace had them.
mod plain {
    pub fn is_zero(b: &[u8]) -> bool {
        b.iter().all(|b| *b == 0)
    }

    pub fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
        (0..a.len().max(b.len())).find(|&k| *a.get(k).unwrap_or(&0) != *b.get(k).unwrap_or(&0))
    }

    pub fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
        data.windows(needle.len()).position(|w| w == needle)
    }

    pub fn sum_be16(data: &[u8]) -> u64 {
        let mut sum = 0u32;
        for c in data.chunks(2) {
            sum += u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]) as u32;
        }
        sum.into()
    }

    pub fn xor_mask(bytes: &mut [u8], mask: [u8; 4]) {
        for (i, x) in bytes.iter_mut().enumerate() {
            *x ^= mask[i % 4];
        }
    }
}

/// Measures one function.
///
/// # Parameters
/// * `bytes`: how many bytes one call examines.
/// * `f`: the call.
///
/// Returns the best rate of five runs, in GB/s.
fn rate(bytes: usize, mut f: impl FnMut()) -> f64 {
    const RUN: Duration = Duration::from_millis(60);
    let mut best = 0f64;
    for _ in 0..5 {
        let (start, mut calls) = (Instant::now(), 0u64);
        while start.elapsed() < RUN {
            // the clock is read once in many calls
            for _ in 0..1 + 100_000 / bytes {
                f();
                calls += 1;
            }
        }
        best = best.max(calls as f64 * bytes as f64 / start.elapsed().as_secs_f64() / 1e9);
    }
    best
}

/// Prints one comparison.
///
/// # Parameters
/// * `name`: the kernel and its load.
/// * `bytes`: how many bytes one call examines.
/// * `plain`, `kernel`: the two calls.
fn compare(name: &str, bytes: usize, plain: impl FnMut(), kernel: impl FnMut()) {
    let (p, k) = (rate(bytes, plain), rate(bytes, kernel));
    println!("{name:<44} {p:>8.2} {k:>8.2} {:>7.1}x", k / p);
}

fn main() {
    println!("SHA-256: {}", simd::sha256_backend());
    println!("{:<44} {:>8} {:>8} {:>8}", "kernel and load", "plain", "simd", "gain");

    for (name, n) in [("a 512-byte sector", 512), ("a 4 KB page", 4096), ("1 MB", 1 << 20), ("64 MB", 64 << 20)] {
        let b = vec![0u8; n];
        compare(&format!("is_zero, {name}"), n, || _ = black_box(plain::is_zero(black_box(&b))), || _ = black_box(simd::is_zero(black_box(&b))));
    }
    for (name, n) in [("256 bytes", 256), ("64 KB", 65536)] {
        let b = vec![0x40u8; n];
        compare(
            &format!("first_other, {name}"),
            n,
            || _ = black_box(black_box(&b).iter().position(|b| *b != 0x40)),
            || _ = black_box(simd::first_other(black_box(&b), black_box(0x40))),
        );
    }
    for (name, n) in [("16 bytes", 16), ("256 bytes", 256), ("4 KB", 4096), ("64 KB", 65536)] {
        let (a, b) = (vec![0x40u8; n], vec![0x40u8; n]);
        compare(
            &format!("first_difference, {name}"),
            n,
            || _ = black_box(plain::first_difference(black_box(&a), black_box(&b))),
            || _ = black_box(simd::first_difference(black_box(&a), black_box(&b))),
        );
    }
    // the needle is not there: one search reads the whole of the data.  Its first byte is rare
    // in the one load and common in the other.
    for (name, period) in [("mixed bytes", 251), ("many partial matches", 5)] {
        let data: Vec<u8> = (0..16usize << 20).map(|i| (i % period) as u8).collect();
        let needle = [1, 2, 3, 0xFF];
        compare(
            &format!("find, 16 MB of {name}"),
            data.len(),
            || _ = black_box(plain::find(black_box(&data), &needle)),
            || _ = black_box(simd::find(black_box(&data), &needle)),
        );
    }
    for (name, n) in [("20-byte header", 20), ("1,480-byte payload", 1480), ("60 KB", 60 << 10)] {
        let b: Vec<u8> = (0..n).map(|i| (i * 7) as u8).collect();
        compare(&format!("sum_be16, {name}"), n, || _ = black_box(plain::sum_be16(black_box(&b))), || _ = black_box(simd::sum_be16(black_box(&b))));
    }
    for (name, n) in [("32 bytes", 32), ("1,500 bytes", 1500)] {
        let (mut a, mut b) = (vec![1u8; n], vec![1u8; n]);
        let mask = black_box([1, 2, 3, 4]);
        compare(&format!("xor_mask, {name}"), n, || plain::xor_mask(black_box(&mut a), mask), || simd::xor_mask(black_box(&mut b), mask));
    }
    for (name, n) in [("64 bytes", 64), ("1 MB", 1 << 20)] {
        let b = vec![0xA5u8; n];
        let (mut s, mut t) = ([0u32; 8], [0u32; 8]);
        compare(
            &format!("sha256_blocks, {name}"),
            n,
            || simd::sha256_blocks_portable(&mut s, black_box(&b)),
            || simd::sha256_blocks(&mut t, black_box(&b)),
        );
        black_box((s, t));
    }
}
