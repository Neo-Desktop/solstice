# A release-independent IPL

Every IPL type (A, B, C, D) and both keylock positions go through one procedure, which takes
what it needs from the image it places.  No release is declared, selected or recognised: the
copy is placed from the load source's own directory, held to the description it carries of
itself, and every site the machine acts at is derived from the placed code.  The role table
(`crates/solstice-media/roles/roles.toml`) carries no per-release row.

## The procedure

An IPL is five steps.  Only the first depends on the IPL type.

1. **Choose the load source and the copy.**

   | type | load source | copy placed |
   |---|---|---|
   | A | the DASD load source | A |
   | B | the DASD load source | B |
   | C | the DASD load source | B: the copy a machine normally runs; A is the spare |
   | D | the tape unit when a cartridge is loaded, else the optical drive (the alternate-IPL search order) | the medium's, which is an A copy |

   `solstice boot --ipl A|B|C|D` (`crates/solstice-system/src/cli.rs`); the type byte and the
   copy come from `ipl_type_code` and `ipl_side` (`crates/solstice-system/src/system.rs`).
   A D IPL with both loaded reads the tape: the search order is the machine's, and nothing
   overrides it.

2. **Place the copy from its own LID directory.**  The directory is the medium's (the disc's
   LID directory file, or the first file of a SAVSYS tape) or the installed load source's.  The
   copy's vector object is LID `80900702`, with the B bit (`b_copy_lid_bit`) set for the B copy.
   Its load table, where the vector's boot control block says (`load_table_pointer`), names
   every other object; each is the LID of that object's id, with the same bit, placed at the
   real address the table gives.  An object the directory keeps no record of, or a record it
   keeps outside any segment, is zeros of the recorded size, and the trace says which.  The A copy's
   location in the directory, `(segment << 24) | offset`, is the address the object's function
   names are keyed by, whichever copy is placed.  No segment is declared: the directory says
   where each copy is kept.  On the installed load source a segment address becomes a disk
   page through the static directory, whose records are extents (a run of a segment's address
   space on contiguous pages; a segment may be kept as several), and each LID record's first
   sector must be where the static directory puts its address.  The static directory is found
   by the addresses its pages' sector headers name, wherever on the disk it is (of the
   directories a disk keeps, the first that places the LID directory: one may be for older
   code), and the LID directory where the static directory places its address
   (`crates/solstice-media/src/loadsource.rs`: `lid_directory`, `static_directory`,
   `page_of`, `first_sector`, `load_table`, `LoadSourceDirectory`).  A copy whose vector the
   directory does not keep, an object kept as an A copy only when the B copy is asked, a copy
   whose size is not the load table's (a longer copy whose excess is zeros is placed at the
   table's size), a copy in a segment the static directory does not name or in no extent of
   it, and a copy whose first sector is not where the static directory puts it are refused, as
   an operator STOP that names the other copy when that one places.  The trace's `LOADSRC|`
   and `PLACE|` lines say what was placed and why.

3. **Check the copy against its own description.**  The vector object carries the link step's
   description of the copy (`[image.self_description]`): a nucleus block, and service blocks
   in the vector object and the service object.  Each block names the copy's side and the
   segments its objects live in, and lists the segment mappings the hypervisor makes, each
   with a mask of the IPL types it applies to.  The placed copy must agree: the vector object
   carries exactly one nucleus block, its side byte is the side asked for, and every placed
   object's segment is one a block names in its header's list or in one of its entries.  The
   service blocks' side byte is reported, not checked: their header is not laid out alike in
   every release.  The nucleus block's format word (`format_word`) says where every block of
   the copy keeps its side byte and segment list (`header_formats`: format 2, V4R3's, keeps them
   straight after the format word), else the default keys.  A copy that disagrees is refused before the first instruction
   (`loadsource.rs`: `description_blocks`, `check_description`).  The one-image check (the
   hypervisor area, the IPL parameter block and the system VPD inside one placed object) stays.

   The same entries are where the placed code executes.  Each maps a run of real storage at
   an effective address (`ffffffff_SSoooooo`, or `80000000_00oooooo` for segment 0), so an
   instruction at a mapped real address executes under that run's base, and is also reached
   with the high word 0, with bit 0 set, and at its bare real address (`execution_forms`; the
   trace's `EXEC|` lines).  Every placed object's execution forms come from this map; nothing
   per object is declared.  A copy whose blocks map no storage (V4R3's carry no entries)
   executes each object at the segment form of its load address as well.  The environment
   reads the placed image through the same map.

4. **Hand over the IPL parameters.**  The IPL parameter block carries the type (`+0x16`: 0 A,
   1 B, 2 C, 3 D) and the keylock (`+0x15`, one-hot).  The guest alone acts on them: from the
   type it decides, among other things, whether to start the dedicated service tools (A, B, D)
   or the interactive device exerciser (C).  The machine does not branch on type or keylock
   beyond what it declares to the guest and, for type C, step 5's console choice.

5. **Derive the hook attachment points.**  Every site the environment acts at is derived from
   the placed image: the function by its traceback name, in whichever placed object keeps it,
   and the site inside it by the shape of the code, never by instruction words
   (`crates/solstice-media/src/site_rules.rs`; `profile.rs`, `Resolver::derive_all`).  The
   operands the machine uses at a site -- a register, a field offset, a table-of-contents slot,
   a limit -- are read off the matched instructions, per placed copy.  A rule finds exactly one
   candidate in its function, or the run stops naming the role and the candidates; a name
   found in more than one object stops the run naming each.  The rules and their parameters
   are listed at the head of `roles.toml`.  The trace's `-- HOOKS:` line gives the count and
   the time, and one `SITE|` line per role the address, the rule and the operands.

   Two sites are conditional:

   * **The exerciser's console choice** (`ide.console_choice`, a `linked_site`) is in the code
     the link loader pages in from the load source's static segments
     (`linked_code_segments`), not in a placed object.  It is derived only on an IPL type C,
     in mode 0, on the installed load source: every function of its name, found by its
     descriptor (`loadsource::linked_functions`), must hold exactly one site, all asking for
     the same answer (`profile::derive_linked`), and the answer is a declared patch at the
     site's effective address (`Environment::arm_linked_sites`).  On A, B and D nothing is
     read from those segments and the banner says the site is not armed.
   * **The main-store heap's simulator-mode size check** (`storage.heap_simulator_check`) is
     answered as the hardware mode only for a copy whose object would fail it; a copy that
     passes it is left as it is, and a copy on which the check, its limit or its value does
     not derive is left unanswered, with the reason in the banner and the ledger.  Whether to
     answer is read off the placed copy, not declared.

   Two examples print what these steps produce, in a form two runs can be compared in:

   ```sh
   cd crates
   cargo run --release -p solstice-media --example media_dump -- --digests NAME DASD.img ab
   cargo run --release -p solstice-system --example hooks_dump -- NAME DASD.img a
   cargo run --release -p solstice-system --example hooks_dump -- NAME I_BASE_01.iso
   ```

   `media_dump --digests` gives the SHA-256 of every object of each copy as placed;
   `hooks_dump` places a copy as an IPL does and prints every derived site, rule, operand and
   matched word as one JSON object.

## What stays declared

Everything in `roles.toml` is what is the same in every release measured: the vector object's
id and base, the boot control block's slots (the load table's among them), the load table's
format, the load source's directory pages and record layouts,
the layout of the self-description blocks, the B-copy bit, and each role's function name, rule
and rule parameters.  Nothing names a release.

## IPL type C

With the B copy placed and type 2 in the IPL parameter block, the system starts the interactive
device exerciser (`C6004028`, then `C500C901` to `C500C9F0`) and shows its sign-on panel on the
console, with either keylock position.  Its sign-on takes the dedicated service tools security
officer's password from the disk; the machine keeps no password, and the operator log masks the
nondisplay field.  Two things the machine does for it:

* The exerciser chooses its console by the environment mode: in the simulator mode the machine
  presents, it would build a simulator console whose display calls the image leaves unbound.
  The environment answers that one test with the hardware mode's value (step 5).
* The exerciser opens its own connection to the workstation IOA on the IOP-control service with
  activation 0; the workstation IOA accepts it (`crates/solstice-iop/src/control.rs`,
  `workstation.rs`).  The system opens IOP control naming `0xffffffff` on every other IPL,
  which does not take that path; an open too short to name an activation names none.

## What is measured

Each release: a full install on a machine `solstice init` made, then IPLs of the installed
system, each from a copy of it.  M = keylock Manual, N = Normal.  V5R2 has two licensed internal
code discs; each is a row of its own.

| | full install to Main Menu | A (M) | A (N) | B (M) | B (N) | C (M, N) | D (M) |
|---|---|---|---|---|---|---|---|
| V4R4 | ✔ (16 min) | Main Menu | Sign On | Main Menu | Sign On | M: the exerciser's main menu, signed on; N: the exerciser's sign-on | `05401008` (dedicated service tools) |
| V4R5 | ✔ (31 min) | Main Menu | Sign On | Main Menu | Sign On | M: the exerciser's main menu, signed on; N: the exerciser's sign-on | `05401008` (dedicated service tools) |
| V5R1 | ✔ (32 min) | Main Menu | Sign On | Main Menu | Sign On | M, N: the exerciser's sign-on (1) | `05401008` (dedicated service tools) |
| V5R2, first LIC disc | licensed internal code installs; OS/400 install blocked (2) | blocked (2) | blocked (2) | blocked (2) | blocked (2) | M, N: the exerciser's sign-on | `05401008` (dedicated service tools) |
| V5R2, second LIC disc | licensed internal code installs; OS/400 install blocked (2) | blocked (2) | blocked (2) | blocked (2) | blocked (2) | M, N: the exerciser's sign-on | `05401008` (dedicated service tools) |

Every run derived all 14 sites from the placed image; B and C placed the B copy.  V5R2 needs
more than 128 MB of main store (`solstice init --main-store 512`).

1. A fresh install's dedicated service tools security officer password is reported expired; it
   was not changed, so the exerciser was not signed on.
2. The OS/400 install, and so an A or B IPL to the Main Menu, stops at the disk configuration
   report `15104000` (`B6005090` on the load source).  This is a separate emulator issue, not
   the IPL procedure's.

The A copy under type C is not supported: the B copy is the one a machine normally runs, and
type C places it.
