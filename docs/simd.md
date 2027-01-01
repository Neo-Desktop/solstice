# Vector instructions

Some loops of the emulator examine many bytes: a disk sector, a page of main store, a whole
snapshot. The module `solstice_host::simd` (`crates/solstice-host/src/simd/`) does this work with
the vector instructions of the CPU. There is no option to set. The results are the same on each
host.

## The kernels

A *kernel* is one such loop. There are two types.

A **portable kernel** is safe Rust that works on fixed-size blocks. The compiler makes vector
instructions from it: SSE2 on x86-64, NEON on AArch64, VSX on ppc64le.

| kernel | what it does | where it is used |
|---|---|---|
| `is_zero` | tells whether all the bytes are zero | disk writes (raw and qcow2 images), copies that keep the holes of a file, main store in a PowerPC AS snapshot |
| `first_other` | finds the first byte that is not a given value | the padded part of the IMPI instruction CLCL |
| `first_difference` | finds the first byte where two strings are different | the IMPI instructions CLCL and CLCR |
| `find` | finds a byte string | the load source's functions, the debugger's search of main store, the CISC module list |
| `sum_be16` | adds big-endian halfwords | the Internet checksums that the LAN port fills in |
| `xor_mask` | applies a repeated four-byte mask | WebSocket frames |

A **CPU kernel** uses instructions that the compiler does not select by itself.

| kernel | what it does | x86-64 | AArch64 | other CPUs |
|---|---|---|---|---|
| `sha256_blocks` | SHA-256 | SHA extensions | FEAT_SHA256 | portable code |

The program asks the CPU for these instructions when it runs. Thus one program operates on a CPU
with them and on a CPU without them. SHA-256 is used for each section of a snapshot, and to name
the decompressed copy of a compressed disc.

## Measure the kernels

```sh
cd crates && cargo run --release -p solstice-host --example simd_bench
```

The program compares each kernel with the plain loop that it replaced. Use synthetic loads of the
correct size before you add a kernel or change one.

These are the results on an Intel Xeon at 2.3 GHz, in GB/s:

| kernel and load | plain loop | kernel | gain |
|---|---|---|---|
| `is_zero`, 4 KB page | 3.5 | 38.7 | 11 times |
| `first_other`, 64 KB | 3.8 | 43.3 | 11 times |
| `first_difference`, 256 bytes | 1.6 | 32.2 | 21 times |
| `find`, 16 MB | 1.7 | 13.7 | 8 times |
| `sum_be16`, 1,480 bytes | 1.7 | 16.4 | 10 times |
| `xor_mask`, 1,500 bytes | 15.9 | 57.8 | 4 times |
| `sha256_blocks`, 1 MB | 0.30 | 1.86 | 6 times |

These are the times of full operations on the same CPU. The main store is 256 MB, and half of its
pages are zero.

| operation | before | after |
|---|---|---|
| collect main store for a snapshot | 76 ms | 54 ms |
| write the snapshot's state to memory, with its digests | 495 ms | 141 ms |
| read the state and make sure that its digests are correct | 460 ms | 93 ms |

## What does not use vector instructions

* **The interpreters.** They do one instruction of the guest at a time, and each step depends on
  the step before it. The PowerPC AS processor that is emulated has no vector unit.
* **Instructions that translate each byte through storage** (the IMPI instructions TR, TRT and
  SCAN). Each byte they read can cause a page fault, which the system must see at that byte.
* **The Ethernet check sequence.** The compiler already makes a table lookup from the loop. A full
  frame takes approximately 3 microseconds, and the line needs 1.2 milliseconds to send it at
  10 Mbit/s.

## Add a kernel

1. Write the portable code first, and measure it. Use instructions of one CPU only when the
   portable code is not sufficient.
2. Keep all the code that selects a CPU in `solstice-host`. The test `tests/boundary.rs` refuses it
   in other crates.
3. Write a test that compares the kernel with the plain loop, for lengths on each side of each
   block boundary.
4. Add the kernel to `examples/simd_bench.rs`.
