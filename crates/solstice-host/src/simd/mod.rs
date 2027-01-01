//! Loops over many bytes, written for the vector unit of the CPU this host has.
//!
//! Two kinds of kernel are here:
//!
//! * **Portable kernels** ([`is_zero`], [`first_other`], [`first_difference`], [`find`], [`sum_be16`],
//!   [`xor_mask`]).  They are safe Rust that works on fixed-size blocks, a shape the compiler
//!   turns into SSE2, NEON or VSX instructions.  They need no choice of CPU.
//! * **CPU kernels** ([`sha256_blocks`]).  They use instructions that the compiler does not
//!   select by itself.  The kernel asks the CPU when the program runs, and uses the portable
//!   code on a CPU without the instructions.
//!
//! Each kernel gives the same result on each host.  `examples/simd_bench.rs` measures each one
//! against the plain loop it replaces.

mod bytes;
mod sha256;

pub use bytes::{find, first_difference, first_other, is_zero, sum_be16, xor_mask};
pub use sha256::{backend as sha256_backend, compress as sha256_blocks, portable as sha256_blocks_portable};
