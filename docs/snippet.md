# The PowerPC snippet harness

The snippet harness, an example program of the `solstice-cpu-ppcas` crate, runs a block of PowerPC
AS instruction words over the processor core alone -- no bus, no devices, no
operating-system image -- and checks the result against what the block declares it must
produce.  It answers, in milliseconds, whether a hand-written routine branches where it meant
to, constructs its addresses correctly, keeps the registers it promised, and writes the
bytes it was supposed to, all without an IPL.

```sh
cd crates
cargo run --release -p solstice-cpu-ppcas --example snippet -- FILE [--json]
```

The runner executes in real (identity-mapped) supervisor mode by default: an effective
address is its own real address.  It stops at a return sentinel, at a named address, or at
an instruction limit, and every runtime fault -- an unmapped access, an illegal
instruction, a program interrupt, a system call -- ends the run as a reported result, never
a crash.

The exit code is `0` on a pass, `1` on a failed assertion or a non-clean stop (a fault or
the instruction limit), and `2` on a usage or input error.  `--json` prints the result as
one JSON object instead of the human summary.

## The input

The input is a TOML document.

```toml
pc = "handler"                 # entry point: a label or a number
ram = "0x10000"                # optional flat RAM at real 0 (default: none)

[labels]                       # names for addresses, usable wherever a value is
handler = "0x1000"
buffer  = "0x8000"

[mode]                         # defaults: 64-bit, tags inactive, translation off
bits = 64                      # 64 or 32 -> MSR[SF]
tags_active = false            # MSR[TA]
translation = false            # MSR[IR] | MSR[DR]; off is real (identity) mode

[registers]                    # initial registers; r0..r31, lr, ctr, cr, xer, msr, pc
r2 = "0x8000000000008000"
lr = "return-sentinel"         # the keyword resolves to [stop].sentinel

[stop]
sentinel = "0xffff0000"        # LR set here; reaching it is a clean stop (default 0xffff0000)
address  = "0x2000"            # optional explicit stop address
limit    = 1000000             # instruction limit (default 1000000)

[[memory]]                     # bytes placed before the run; the pages are mapped
at   = "handler"               # label or number
hex  = "90640000 4e800020"     # OR text = "..." OR ebcdic = "..." OR zeros = 256

[expect.registers]             # expected final register values
r3 = "0x8000000000001234"

[[expect.memory]]              # expected final memory contents
at   = "buffer"
text = "snippet ok"

[expect]
preserved = ["r1", "r2", "r13", "r30", "r31"]   # must be unchanged across the run
```

### Values

A value that names an address or register content is a string holding one of:

* a number, in `0x` / `0o` / `0b` / decimal form (underscores allowed), held in 64 bits;
* a label from `[labels]`;
* the keyword `return-sentinel` (or `sentinel`), which is `[stop].sentinel`.

### Memory

Each `[[memory]]` block places bytes at `at` and maps every page the block spans; a block
under `[[expect.memory]]` is compared against memory after the run.  A block gives its bytes
one of four ways: `hex` (hex digits, whitespace ignored), `text` (ASCII), `ebcdic` (code
page 037), or `zeros = N` (N zero bytes, which only maps the range -- for a scratch buffer
an assertion reads back).  An address the snippet touches that no block maps and `ram` does
not cover is an unmapped fault, which is how a wrong buffer offset is caught.

### The stop condition

`lr = "return-sentinel"` and a `blr` at the end of the routine is the usual stop: the
sentinel is an address nothing backs, so returning to it ends the run cleanly.  An explicit
`[stop].address` halts before that instruction executes.  `[stop].limit` bounds a run that
never returns.

## The result

The human summary names the stop, the final program counter, the number of instructions
retired (completed; a faulting instruction is not counted), and every mismatch: a register
whose final value differed from the expected one, a preserved register that changed, or an
expected memory range that differed (with the first differing byte).  `--json` reports the
same fields as `{ passed, stop, final_pc, retired, mismatches }`.

A fault reports its kind (`unmapped`, `illegal`, `privileged`, `page_fault`, `protection`,
`alignment`, `trap`, `system_call`, and the rest), the program counter, and the faulting
effective address or instruction word.

## Tests

The harness's own tests are a test module of the example (`test = true` in
`crates/solstice-cpu-ppcas/Cargo.toml`), so `cargo test -p solstice-cpu-ppcas` runs them with the core's.
