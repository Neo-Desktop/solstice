# Contributing

## Building and testing

```sh
cd crates
cargo build --release -p solstice                 # the program
cargo test --profile ci --workspace               # every crate's tests
cargo clippy --workspace --all-targets -- -D warnings   # clippy reports nothing
```

The tests build in the `ci` profile (`crates/Cargo.toml`): the release's optimisation without its
whole-program link, which would otherwise be repeated for each of the forty test executables,
and incremental, so a rebuild after a change recompiles little more than the change.
The CI's `test` job runs them so, and builds the program in the same profile to check that it
starts.  `--release` runs the same tests, more slowly to build.

The tests cover the processor, the bus and its controllers, the devices, the service
processor's wire, the image profile, the declaration and its refusals, the boot flags and their
refusals, the console link and the display on composed screens, the front panel, snapshots, the
machine directory, the LAN port's declaration, TAP interface and address, and the documents
against the program (the schema and the example in configuration.md, every link between the
pages, every flag the README names).  They run anywhere: they need no install media.  A whole
install, from blank disks to a normal IPL, is run by `solstice-qa` from a written procedure
([testing.md](testing.md)); it needs the release's media, so it runs on your machine, not in
the CI, and a pull request that touches the machine carries its result
([testing.md](testing.md#a-qa-pass-for-a-pull-request)).

The tree is free of clippy warnings, and the CI's `clippy` workflow, which runs the command above
with the stable toolchain, fails a pull request that brings one.

The crates build with Rust 1.71 or later (`rust-version` in `crates/Cargo.toml`).  They depend on
no crate outside this repository but one exception: Meridian's TLS to a `wss://` snusnu
concentrator (the `tls` feature of `solstice-meridian`, passed up as `tls` of `solstice-system` and
`solstice`, on by default) takes `rustls` with its `ring` provider and `rustls-native-certs` for
the host's trusted roots -- TLS is not code to write here.  `cargo build -p solstice
--no-default-features` builds without them: no crate from outside the repository, and a
`wss://` concentrator reached through a local TLS tunnel.  A crate inside the workspace names
another with `default-features = false` and passes `tls` on, so the opt-out holds.  A newer compiler accepts library calls the declared version
does not have, so check a change with

```sh
cargo clippy --workspace --all-targets -- -W clippy::incompatible_msrv
```

which names every call newer than the declared version.  The lint sees library calls only, and
not all of them in test code: the CI's `msrv` workflow compiles every crate, tests included, with
1.71 itself.  To do the same locally:

```sh
rustup toolchain install 1.71 --profile minimal
cargo +1.71 check --workspace --all-targets
```

`crates/Cargo.lock` is kept at lock-file version 3, and its crates from outside the repository at
versions that build with 1.71: resolve a change to them with
`CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback`.

## How a change is described

A change describes a machine behaviour, or a defect in one:

* **what the machine does** -- the device, the register, the interrupt, the bus operation, the
  panel -- in the terms of the hardware;
* **the reference it follows** (references.md): the architecture, a manual by form number and
  page, a standard, or a device's documented behaviour.  A declaration the machine
  makes without a published reference says what it declares and why the system accepts it, in
  one line;
* **a test that pins it**: a composed datastream, a constructed page table, a bus exchange
  built in the test.

## New configuration: the example first

A change that adds or changes what a user writes -- a key or section in `chassis.toml`, a
command's option, a directive in a pack -- shows it as a short example to copy, a few lines that
work as they stand, right after a sentence or two saying what it does, and explains it after:

```toml
[disk_unit.2]
type = "6717-050"
image = "storage/dasd1.qcow2"
```

The example comes before the explanation in all three places a user meets it: the section of the
docs that describes it, the pull request's description, and its changelog entry.  A short summary
may come first; the details, the options and the reasons come after the example.  It uses the real
key names and a realistic value, not a description of them.  One minimal example is enough;
the options beyond it go in a list or a table below it.  A reviewer asks for the example when it
is missing.

## The changelog

A pull request's entry for the changelog is a file of its own in
[changelog.d](../changelog.d/README.md), named after its branch, with the changelog's section
headings; `CHANGELOG.md` itself changes only when a release is made. Two pull requests then
never change the same lines, whichever lands first. `scripts/changelog.sh --check` reports a
file whose sections are not the changelog's; a release gathers the files under its heading with
`scripts/changelog.sh` and deletes them.

## No vendor material

The repository carries nothing of the vendor's: no code or data from the system's software or
firmware, no text from its manuals, no explanation copied from them, and no screen text of the
system's panels.  A reference is cited by title and form number, never quoted.  Messages and
codes the system produces are shown raw -- a reference code as its eight hex digits, a panel by
its identifier -- and the user looks them up in the system's own documentation.  Test data is
composed for the test; a fixture taken from a running machine keeps only what the machine is
answerable for -- an exchange's shape, addresses and statuses, a digest in place of any
payload -- and none of the system's code, data or text.

## The role table

`crates/solstice-media/roles/roles.toml` is the one file that names functions of the image, and
it names them as data: each role the machine acts at (the function name from the image's
traceback records and the rule that finds the site in it) and the image's layout.  The machine's
code names the role, never the site or the function.  A new role is a new row, derived in every
copy the load source carries.  A row carries no instruction words, no object and no per-release
operands: a register, a field offset or a table-of-contents slot the machine uses at a site is
read off the site's code by its rule (`crates/solstice-media/src/site_rules.rs`).  A new rule is a
shape, not a word list; it returns every candidate it recognises, and it comes with tests on
synthetic code for the site found and for the refusal of none and of more than one
(`site_rules/tests.rs`).

What the machine itself is does not go in the role table.  The bus number, the I/O processor's
bus unit, the format of the IPL parameter block and the register that carries the idle request's
deadline (r3) are the same for every release and are part of the engine (architecture.md, "The
bus"; `solstice_machine::sched`); a change that makes one of them depend on the release needs a
measurement that shows the releases differ.

## The four inputs

A boot reads four things and nothing else: the disc in the optical drive (an ISO image the user
supplies), and the machine directory `init` made: the declaration, the DASD images (the files
the disk units are), the service processor's store, and the session its logs go into.
Anything the machine needs to IPL is either derived from those (the ISO's directory, the load
source's objects, the function names in the placed image) or supplied the way the hardware
supplies it (the service processor, the IOPs, the chassis).  A change that needs a fifth input
-- an extracted file, a prepared table, a symbol file -- is not accepted.

## The landmark

The landmark is a run of the machine from the install disc to the AS/400 logo panel, and of an
installed system to the sign-on panel, compared with a reference run event for event: every SRC,
every console panel and the stop, at the same instruction count.  It needs install media, which
the repository does not carry: the CI's `ipl` workflow takes each release's disc from a directory
of install media at the URL in the repository secret `OS400_MEDIA_URL`, a subdirectory per
release (the workflow names the disc's path under it), and runs the first half, the disc to the
logo panel, on main, on a pull request that carries the label `ipl`, and by hand with
`gh workflow run ipl --ref <branch>` (a fork's pull request has no secrets, and the job passes
without a run); the comparison event for event is yours to make.  With the clock on
instructions, the
time of day pinned and the identity given (`init` otherwise picks the serial number and unique ID
at random, and the licensed internal code's path through them depends on their value, so two
machines with different identities reach each SRC at different steps), a run with no operator
input is reproducible instruction for instruction, so a capped run is the reference for the next:

```sh
solstice init ref --station 0.0=3477-FC:2323 --serial 10-12345 --unique-id 0004AC012345
printf '\n[clock]\nsource = "instructions"\ntod_start = "2026-01-01"\n' >> ref/chassis.toml
solstice boot ref --ipl D --keyswitch M --cdrom I_BASE_01.iso --stop 45000000 --no-panel
```

and the same, with the same identity, in a second machine directory with the change built in;
the two sessions' `events.jsonl` files (`solstice session DIR` names each session's directory)
hold the same events at the same steps.  A change that alters a
machine event says which event and why.

## Style

Rust, with the crates' existing conventions and no crate from outside this repository (TLS, above,
the one exception); one owner
per piece of state (architecture.md); an owner prints nothing where it can return a record and
let its caller report it.  Comments state what the code does and the reference; one line where
one line will do.
