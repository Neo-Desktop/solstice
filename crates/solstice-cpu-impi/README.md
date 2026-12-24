# solstice-cpu-impi

The IMPI processor of the CISC AS/400. IMPI is the instruction set of the CISC AS/400: the
System/38's instructions plus the AS/400's additions. The licensed internal code is written in
it, and the programs a user compiles are translated into it. This crate is the processor that
runs them: the decoder, the disassembler and the system processor. It depends on
`solstice-processor` alone. The machine around the processor is `solstice-machine-impi`.

The crate's front page (`src/lib.rs`, or `cargo doc -p solstice-cpu-impi --open`) describes the
processor and every instruction family.

```sh
cargo test -p solstice-cpu-impi
```

The tests need no outside data.
