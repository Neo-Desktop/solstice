# Changelog

The notable changes in each release of Solstice. Each entry names the pull requests it comes from.
The numbers in v0.6.1 and earlier are from the repository Solstice was developed in before this one,
and are not this repository's.

## Unreleased

The entries for the next release are files in [changelog.d](changelog.d/README.md), one for each pull
request, until the release gathers them here ([the changelog](docs/contributing.md#the-changelog)).

## v0.6.1 (2026-12-24)

**System/38 snapshots saved by v0.6.0 do not resume on v0.6.1**: the System/38 state is
version 12 and an older one is refused by name. Boot the machine from its disks instead; the
disks are unaffected. CISC and RISC snapshots saved by v0.6.0 still resume: the CISC state is
still version 15, and the bus state, now version 6, still reads version 5.

**Tracing is now opt-in.** A run's `trace.log` holds only the stop unless `[log] trace = true`
(or `boot --trace`); `operator.log` and `events.jsonl` are written as before.

### Highlights

- **Meridian runs inside the machine's own run**, configured under `[meridian]` in its
  `chassis.toml`, and dials a `wss://` snusnu concentrator over TLS. It answers the
  concentrator's node probe, and gives a V1R1 machine that refuses a full-duplex BIND the same
  BIND again half-duplex, so a newer AS/400's pass-through to V1R1 works. (#454, #471, #484)
- **Own-code cards take about half the host time**: a V1R1 B10 whose 2507 and 6140 run their
  own code installs to Sign On in about half the time, with the same trace on the instruction
  clock. (#501)
- **The System/38's 3370 disk, models 1 and 2**, on the processor's file attachment; CPF
  installs on a 62PC with one 3370 or a full string of four. (#414, @dmjb)
- **`solstice-as400-panel`: the control panel in a window of its own**, for the 9404 B10 and
  the 9401-150, a client of the machine's control port. (#443, #445, @dmjb)
- **OS/400 V3R1 runs further**: RCLDLO reclaims the document library, Retrieve Data Queue
  Message no longer machine-checks, and Install all no longer hangs about one run in five.
  (#456, #462, #463, #482, #491, @dmjb)
- **AS/400 Office's word processor works on V1R1** over a twinax controller that runs its own
  code. (#483)
- **Logs that stay small**: tracing is opt-in, and `[log] twinax_trace = "quiet"` (the
  default) holds back the twinax line's repeated poll lines. An idle machine left running no
  longer fills its disk. (#495, #499)
- **Harder against damaged files and greedy clients**: damaged snapshots, qcow2 images and
  compressed objects are refused instead of asking for gigabytes; the control port and the
  consoles limit what a client can ask; a disk image reached by a second name, or a System/38
  disk another run holds, is refused; and the service processor's store and `init --from`
  survive a host crash. (#441, #447, #448, #489, #490, #492, @dmjb)
- **A CISC machine installed before v0.6.0's system-VPD fix IPLs again**, where it stopped at
  A600 5090. (#473, @dmjb)

### Processor

- **IMPI: a task interval timer exception is not lost when its task is switched out.** When the
  timer passed zero just as an event switched to another task, or with no CRE free to take the
  exception, the exception was never raised and the task could run on with no time limit. It now
  stays pending in the task's TDE and is taken when the task is dispatched again. (#491, @dmjb)
- The cards that run their own code take less of the host. The 2507's 68000 no longer advances
  its devices and its panel before each instruction while none of them has anything due; the
  68000 and the 6140's x86 keep the instructions they have decoded and decode again only when
  the words fetched differ; the 6140's fetch reads its sixteen bytes at once; the 2507's ROM is
  read without the device checks; while every check byte of the 2507's storage is the one its
  logic makes from the data (always, except during the ROM's storage tests), a read leaves out the
  check, and the check register's byte is made only when it is looked at; the 68000 is compiled
  for each card's bus, so a storage read no longer goes through a call it cannot see into; and
  the IMPI processor's bus is held in a box, so taking it out to run beside the processor no
  longer copies it.  Nothing a card does changes: on the instruction clock a V1R1 own-code
  B10's trace to the Install LIC screen is the same, line for line. The V1R1 B10
  install to Sign On takes about half the host time. (#501)

### Debugger and tools

- **Tracing is opt-in: `trace.log` takes the run's trace lines only when asked for:**

  ```toml
  [log]
  trace = true
  ```

  By default (`trace = false`) a run's `trace.log` holds a line saying the trace is off and,
  as the run ends, the stop's dump and STOP block, so a stop can still be diagnosed.  The other
  `[log]` settings that choose trace lines (`bus_trace`, `sp_trace`, `lan_trace`,
  `twinax_trace`, `level`) apply only with it on.  `operator.log` and `events.jsonl` are
  written as before.  The boot flags `--trace` and `--no-trace` set it for one boot.  Before,
  every run traced and a machine left running wrote its trace without end: an idle B10 on an
  SDLC line wrote about 2.5 GB a day.
  ([Running](docs/running.md)) (#499)

### Clock, panel and service processor

- **`solstice-as400-panel` draws the 9401-150's control panel** for a machine whose system unit
  is a 150:

  ```toml
  [machine]
  model = "150"
  ```

  or, for a machine presenting a 150's system unit under another model, `hardware_model = "150"`
  beside its `model`.  The panel has the Function/Data display of eight characters, the
  increment, decrement and blue Enter buttons, the card of functions, the label, the System
  Attention, Processor Active and Power On lamps, and the power button (Power On; asked twice,
  off, in Manual mode only).  The 150 has no keylock: function 02 shows the IPL type and the mode
  together (`02   B M`), each step of the increment or decrement is the next of the eight pairs
  (`A N` ... `D N`, `A M` ... `D M`, and round), and Enter takes the pair; the mode is the
  machine's keylock.  The window, and its desktop entry, are named by the unit (*9401-150 Control
  Panel*, and *9404-B10 Control Panel* for the B10), and the 150's has its own icon, the black
  tower.
  ([The front panel](docs/running.md#the-front-panel)) (#445, @dmjb)
- **`solstice-as400-panel DIR`: the 9404 B10's control panel in a window of its own**, a new
  program that is a client of the machine's control port and nothing else.  It draws the 9404
  system unit's panel and is worked with the mouse: the Power switch (Power On, Delayed Off) and
  its lamp, the Function and Data displays, the Select rocker and Enter (01 shows the IPL
  selected, 02 selects the IPL type, 03 starts an IPL, 04 is the lamp test, 12-19 show the
  reference code's words, any other function is sent to the machine), the keylock as a key slot
  among its four positions, the nameplate with the machine's serial number, and the Unit
  Emergency switch; in its menu bar, the tape unit's cartridge and the optical drive's disc.  It attaches when the machine runs and again when it runs next; `--png FILE`
  writes one frame.  The desktop names the window *AS/400 Control Panel*, with an icon of the system
  unit.  The panel window `solstice panel --window` is unchanged.
  ([The front panel](docs/running.md#the-front-panel)) (#443, @dmjb)
- **The control port's `power` request takes `emergency-off`**: the Unit Emergency switch, which
  removes the processor's power whatever the keylock's position.
  ([The control port](docs/control.md)) (#443, @dmjb)
- **The tape pickers list AWSTAPE `.aws` reels** beside SIMH `.tap`: the terminal panel's Tab
  completion and both window panels' Load dialogs. (#475, @dmjb)

### Bus, workstations and storage

- **A behavioural specification of a 5250 display session**, written from IBM's public manuals
  and from observation of a display driven as a black box, with 203 conformance vectors: what
  host records do to the screen, what each key does, and the records that go back
  ([docs/5250-display-session.md](docs/5250-display-session.md), `docs/5250-vectors/`). (#436)
- Meridian runs inside a machine's own run. A System/38's line to a snusnu concentrator, in its
  `chassis.toml`:

  ```toml
  [communications_line."22"]
  line = "meridian"

  [[meridian.line]]
  machine = "22"
  station = "C1"
  snusnu = "SNUSNU.SVC"
  cp = "NET.S38"

  [meridian.snusnu]
  url = "wss://concentrator.example.net/router/v1/ws"
  token_file = "snusnu.token"
  ```

  `[mfiop] line = "meridian"` (a B10's 6152) or
  `[communications_line."OU"] line = "meridian"` (a System/38's line) sends the line to a Meridian
  in the same process, configured under `[meridian]` in the machine's `chassis.toml` with
  Meridian's own tables (`[[meridian.line]]` with `machine = "mfiop"` or the line's transmit OU,
  `[meridian.dlsw]`, `[meridian.snusnu]`, `[meridian.summary]`).  No second program and no UDP
  between the machine and Meridian; Meridian's log is the session's `meridian.log`.  The
  `meridian` program stays, unchanged, for a router that serves several machines. (#454)
- Meridian dials a `wss://` snusnu concentrator itself: TLS by rustls (ring), the concentrator's
  certificate checked against the host's trusted roots (`SSL_CERT_FILE` / `SSL_CERT_DIR` name
  others).  With TLS built in, a plain `ws://` goes only to this host (a local tunnel's end),
  unless `[snusnu] insecure = true` (a tunnel on a gateway, a concentrator on a trusted
  network).  `token_file` is read when Meridian starts, not when its configuration is; an
  inline `token` is blanked in a problem package. (#454)
- **The 3476 model EA joins the display catalog**, a 24 x 80 station:

  ```toml
  [station."1.0"]
  device = "3476-EA"
  port = 23001
  ```

  It reports type 3476, model EA (resource model `0EA`), and its client announces
  `IBM-3476-EA`.  RFC 1205 does not list it, so a TN5250 client offers it only when told to.
  Its 24 x 80-only geometry is inferred.
  ([The stations](docs/configuration.md#the-twinax-stations)) (#4)
- A display on a 2661's cable can be another program's, an emulated terminal that runs its own
  firmware:

  ```toml
  [twinax_controller."3"]

  [twinax_station."3.0.0"]
  port = 5251
  link = "twinax"
  ```

  The station's port then listens for that program instead of a terminal, and the program takes
  the cable itself (protocol TWX1: each message of frames out, the station's answer back). The
  line device waits (bounded) while a linked station answers busy, after a command and before the
  next one. The display is not drawn or traced here, and `init`/`config` do not write the key.
  (#467, @dmjb)

### System/38

- **The 3370, models 1 and 2.** `storage/3370-C0.img` and `storage/3370-C1.img` declare a model 1
  drive's two actuators on string 1 of the processor's file attachment, with no I/O processor (up to
  `3370-CF.img` on string 2), and `3370-2-C0.img` and so on a model 2's: the start-up's string
  set-up, attachment buffer, sense (which tells the VMC the model) and CE cylinder, and blocks by
  cylinder and ID with their headers. MCR Update adds them to the Service Library's own Model 200
  record on string 1, and Auxiliary Storage Init adds them to the system ASP; snapshots carry them
  (System/38 state version 10, so a v0.6.0 System/38 snapshot is refused by name).
  `qa/packs/s38-cpf-3370.pack` installs CPF on one 62PC and a 3370, and `s38-cpf-3370x4.pack` and
  `s38-cpf-3370-2x4.pack` on one 62PC and a full string of four model 1s or model 2s ([The
  3370](docs/s38.md#the-3370)). (#414, @dmjb)

### Build

- The crates build with Rust 1.71 or later (was 1.70). (#454)
- TLS brings the first crates from outside the repository: rustls, ring and
  rustls-native-certs, behind the `tls` feature (on by default).  `cargo build -p solstice
  --no-default-features` builds with none of them, and without TLS. (#454)

### Fixes

- A load-source copy whose objects carry no description block was started whatever its load table
  placed, so a zeroed vector object started again. Such a copy now starts only when its load table
  places the nucleus object, and is refused otherwise, as before V3R6 support. (#227)
- Every `attn` is served in one place, the processor's trap; the between-lap check is gone and the
  stop names the function. `[image.attention]` refuses a command byte outside the request slot. (#227)
- CVLFB, CVLFBT and CVSFBT to an 8-byte integer took 2^63 as in range and stored 7FFF...FF; it is
  exception 4A, invalid floating-point conversion, as every other out-of-range value is. (#227)
- `running.md`'s command list names `init --factory-from`, `panel cpfunction`, `report` and
  `dis --impi`. (#227)
- **Bus: an op-end the interrupt stack cannot take stops the run once.** An op-end owed to a
  unit whose ring was never programmed, or whose base names storage the bus cannot read or
  write, was kept and retried every step, each try adding a decline to the run's events, and the
  unit stayed busy for the rest of the run. It is now one halt that names the request and why,
  and the op-end is dropped. (#477, @dmjb)
- **A DASD image reached by a second name is refused while a run holds it.** The lock was a
  file beside the path the image was opened by, so a symbolic link, a hard link or another
  mount of the same image had a lock of its own, and two machines wrote one image. The lock
  file is now named from the image's canonical path, and the image itself is held too (the
  host's advisory lock on the file, and the process's list of the files it holds), before
  anything is written through it. Checkpoint overlays are locked the same way. A run letting go
  removes the lock file only while it is still its own. (#441, @dmjb)
- A DMA buffer that runs past its I/O page onto a TCE entry that does not continue it is moved
  page by page, each page through its own entry: the bytes past the boundary used to land at
  the real address after the first page (DATA-IN) or be read from there (DATA-OUT, an
  out-of-line request), and the run stopped on it. A held command keeps its buffers in those
  pieces (bus state version 6). (#449, @dmjb)
- **The service processor's store, the 2507's nonvolatile storage, a new machine's declaration and `init --from` survive a
  host crash.** They were written without syncing: the stores and `chassis.toml` were renamed
  into place unsynced, and `init --from` wrote the declaration, the store, the LAN ROM, the
  resume state and the manifest one after another with plain writes. Each is now written whole
  (a synced temporary file renamed into place, then the directory synced), the disks `init
  --from` copies are synced, and the resume's manifest is written last, an earlier one removed
  first: an `init --from` stopped part way leaves a directory `boot --resume` refuses, not a
  half-made resume. A write to the session's `trace.log`, `operator.log` or `events.jsonl` that
  fails (a full disk) is now said once on stderr instead of silently cutting the file short.
  (#447, @dmjb)
- Meridian, stopped, ends its snusnu connection with a WebSocket close (1001, going away) and
  TLS's close_notify, and answers a concentrator's close with one of its own; before, the socket
  was dropped and the concentrator found it gone. (#454)
- Meridian's status board names how the machine's line is carried (UDP, or in this run) where it
  said TCP, and the machine as "machine" where it said B10 (it is a System/38's line too). (#454)
- A machine's run puts Meridian's banner (whether this build has TLS, and each line) in the
  operator log as MERIDIAN events, not only in the trace. (#454)
- A stopped Meridian lets its summary page's address and its DLSw switch's listener go and waits
  for their threads, so a System/38's next IML starts it again on the same addresses.  A start
  that fails partway stops what it had started; the concentrator's connection starts last.  A
  dial gives the concentrator five seconds to answer, and the upgrade and the welcome ten, each
  wait ending early when Meridian is stopped.  A host with no trusted roots is looked at again at
  the next dial. (#454)
- **The word processor of AS/400 Office works on a twinax workstation controller that runs its own
  code.** The controller code was started with its stack in segment 3000, a guess; the code takes
  its stack segment to be 1000. Its cold start writes the initial IDs of its text-support tables
  through the stack segment, so with 3000 those tables kept ID 0, the host's pitch table (also
  ID 0) was taken as already loaded and dropped, and the controller then refused the editor's
  scale line with device response 1005 0112: OS/400 V1R1 reported CPF5063, and the editor ended
  with an internal error. The controller code now starts with its stack in segment 1000. (#483)
- **Meridian lets a full-duplex partner start a session with a machine older than full-duplex
  conversations.** A newer AS/400 offers full duplex in the send/receive mode of its BIND
  (byte 7) and takes half-duplex flip-flop in the answer of a partner that has only that; a
  V1R1 machine takes full duplex for an invalid parameter and ends the session with an UNBIND,
  sense X'08350007', so a V3R2 pass-through to it stopped at "Pass-through initialization in
  progress". Meridian now gives that machine the same BIND again with half-duplex flip-flop,
  once, and passes its response on: the partner sees a half-duplex LU's answer. (#484)
- **`[log] twinax_trace` holds back the twinax line's repeated poll lines**, as `lan_trace`
  does the LAN port's:

  ```toml
  [log]
  twinax_trace = "quiet"
  ```

  `quiet`, the default, writes the first 8 poll lines of each kind and after them every one
  whose station answers otherwise than it did last time, such as a printer that goes not ready
  and ready again; the rest are counted at the end of the run.  `silent` writes none and
  `verbose` every one; the boot flag `--twinax-trace` sets it for one boot.  The card's other
  lines are written whatever the setting.  Before, every poll's line was written at any `[log]
  level`: a printer that gives the same status to each poll filled `trace.log` at about half a
  gigabyte an hour.
  ([IMPI](docs/impi.md)) (#495)
- **The control port, the consoles and the plain terminals bound what a client can ask of them.**
  A client that never ended a line, a record or a telnet option, or never read its answers, grew
  the machine's memory without limit.  Lines, records and unread answers now have a limit, and 64
  connections are served at once on each. (#492, @dmjb)
- **A port no longer closes for the rest of the run when a connection cannot be taken.** Running
  out of file descriptors once left the control port or a console refusing every later client.
  (#492, @dmjb)
- **Meridian answers a snusnu concentrator's probe of a machine's control point.** The
  concentrator asks each router, every few minutes, whether the node behind one of its CP routes
  can be reached, and shows the answer as the node's status; Meridian passed the question over,
  so a machine on a Meridian line was always shown as of unknown status. Meridian now answers:
  the link active while the machine's line has its link up (any station of a multipoint line),
  unknown while the link is still coming up, no answer while there is no link; a route that is
  not one of its CP routes, it cannot probe. (#471)
- **A B10 on the 2507's own code no longer answers a day behind in 1988.**  The card's program
  keeps a leap-day flag in the clock chip's battery-backed holding register (`406013` bit 1)
  and puts the chip back a day when the flag is clear in a leap year from 29 February on, or in
  the year after one.  The ROM stand-in's start-up cleared the chip's holding registers, so at
  every IPL with V1R1's default year 1988 the date lost a day.  The start-up now leaves them,
  the host's date leaves the flag set, and 29 February is written as the card writes it (#487, @dmjb)
- On a B10 whose 2507 runs its own code, tape writes the host refused (a full disk) were
  forgotten after the first failure: the change of the cartridge was refused once, and a second
  try took the cartridge out with the writes on no image. They are now kept until the tape image
  has them, and the change is refused until then. (#466, @dmjb)
- **A damaged file no longer asks for gigabytes.** A snapshot package, a qcow2 image or a
  compressed (LZ1) object whose lengths say far more than the file holds is refused. Before, the
  program aborted when the memory could not be had, or decoded zeros past the object's end. (#489, @dmjb)
- **solstice-qa: a pack's `keep` and `from` take one directory's name, not a path.** The name
  was joined onto the run's `kept/` as written, and keeping a disk first removes the directory
  it replaces, so `keep ../..` or `keep /some/dir` removed that tree. Such a name is now
  refused when the pack is read, with its line. (#465, @dmjb)
- **qcow2: damaged sizes and snapshot tables are refused at the open.** A disk size no table
  covers, or a snapshot whose table or disk size the file cannot hold, no longer panics a write,
  runs out of memory, or leaves a repair counting without end; a persistent bitmap past the end of
  the file is ignored. (#490, @dmjb)
- A System/38's units keep only their last 64 commands (the 62PC drives, OU 00, the 9332's and
  9335's IOPs and actuators, the 3370's actuators), with a count of all they took. Before, each
  kept every command it took since power on, a 62PC one for every disk operation, so a long
  run's memory grew without bound, and every snapshot with it. The logs are no longer in a
  snapshot; the state's version is 12, and a snapshot taken before this cannot be resumed.
  (#500, @dmjb)
- **A System/38 console key that arrives too late is refused on the record, and typed again by the
  QA runner.** A TN5250 client can send a command just as CPF takes its screen down for a break
  message. The console now also refuses such a record once the message display is up, where its
  Enter answered the message and its command was lost. Each refusal is an event of the run, and
  `solstice-qa` sends the key again when its screen is back. (#496, @dmjb)
- **A System/38 disk image another run holds is refused.** The 62PC drives', the 9332's or
  9335's and the 3370's actuators' images took no lock of their own: two machines whose
  `storage/` files were links to one image both ran on it, each from its own copy in memory,
  overwriting what the other wrote. Each image file is now held while the machine has the drive,
  with the host's lock taken on the file itself (as a diskette in a drive already is), and a run
  that finds it held stops at the IMPL saying so. Writes go through the held file instead of
  opening it again for each one. On a file system that takes no lock the drive opens as before,
  and the trace says so. (#448, @dmjb)
- A System/38 snapshot asked for while the operator/service panel holds the processor (CPU Stop,
  or the reset Eject Diskette leaves) is taken in the hold. Before, it waited for CPU Start, and
  under the reset it was never answered. (#440, @dmjb)
- A System/38 snapshot keeps the console's alarm and Attention light, whether its outstanding
  read has given way, the reset Eject Diskette leaves and the machine's Auto-IMPL function. The
  9332's or the 9335's disk, and each 3370 actuator's model, is named in the state, and a resume
  over the other is refused. The state's version is 11. (#440, @dmjb)
- **A battery clock set before 1928 reads back as set.**  OS/400 V1R1 keeps a two-digit year
  and writes 19YY to the service processor's clock, so an operator's `12/02/26` at IPL Options
  is 1926, before the time-of-day epoch.  The stand-in service processor read it back through a
  64-bit wrap as 2069, the next IPL showed `08/18/69`, and the system then wrote 1969 into the
  clock for good.  It now answers 1926, as IBM's own card does, and V1R1 shows `12/02/26`
  (#486, @dmjb)
- **IMPI: IXW takes its index signed.**  An index of 0 steps back one entry instead of carrying
  into the segment number.  OS/400 V3R1's RCLDLO no longer dies in QWCSCVDR with MCH3402, so the
  document library can be reclaimed. (#456, @dmjb)
- **IMPI: V2 and V3 take exception 0C on a monitored SRM's send**, as V1 and the System/38 do.
  Retrieve Data Queue Message (QMHRDQM) on V3R1, and the B10 IPL of #289, no longer machine-check
  on an underflowed pin count. (#462, @dmjb)
- **IMPI: a FIFO data queue (SRQ type 110) keeps its messages in a ring**, as V3R1 and later read
  it.  MATQMSG no longer walks off the end (MCH3203 from QMHRDQM), and MATQAT counts every
  message.  A queue saved as a chain by an earlier solstice is read as one until its next
  enqueue. (#463, @dmjb)
- **IMPI: the task interval timer passing zero raises its exception**, so a timed task's time
  slice ends.  V3R1's Install all no longer hangs (about one run in five) with a task spinning
  at ILE RPG/400. (#482, @dmjb)
- **A CISC machine installed before v0.6.0's system-VPD model fix IPLs again.**  It is handed the
  VPD it was installed with instead of stopping at A600 5090 (configuration changed).  Machines
  installed since keep the fix. (#473, @dmjb)

### Testing

- The `ipl` workflow runs on main, where a newer push cancels the run before it, and on a pull
  request only while it carries the label `ipl`; any branch can still be run by hand with
  `gh workflow run ipl --ref <branch>`. (#498)
- The `ipl` jobs run on the smaller `e2b-small` runner. (#502)
- A closed or merged pull request runs no `ipl` jobs when it is labelled. (#502)
- **The RISC install packs wait for the operating system install's status screens as shown.**
  Since #353 a status screen's read is not sent to the client, so its keyboard stays locked, and
  a plain `step` waits only for a screen with a read: `v4r4-install.pack` stopped at
  ">> 1 Creating needed profiles and libraries" while the install went on. The status steps of the
  V4R3, V4R4, V4R5 and V5R2 install packs are `step shown` now, as their later ones already were. (#494)
- `qa/packs/v1r1-b10-install.pack` has a third phase: OS/400 V1R1 on the own-code B10 saves a
  library to a blank cartridge, the cartridge is loaded again from its file, and the library is
  deleted and restored from it. (#466, @dmjb)
- **`qa/packs/v5r1-install-820-hardware.pack`** takes V5R1 from blank disks to the Main Menu and
  through a normal IPL under the hardware environment, presented as an 820 over the 150's system
  unit (`--model 820 --feature 2395 --hardware-model 150`), as the V5R2 pack does as an 810.
  ([The hardware environment](docs/testing.md#the-packs-are-here-the-media-are-not)) (#497)
- `qa/packs/s38-cpf-62pc6-9335x8.pack` expects the VMC's check stop by name at the end of phase
  6, as the other System/38 packs have since #356: its bare `end exit GUEST`, which now passes only
  on the guest's power-off, failed the phase the VMC ends as it should. (#458, @dmjb)
- **solstice-qa: a disk that could not be kept fails its phase**, and the phases after it are not
  run. Before, the keep failure was only reported, and the phase passed. (#476, @dmjb)
- **solstice-qa: a pack's `clock` line also applies to a phase that starts from a kept disk.**
  The phase log says so, and says when a disk keeps an instruction clock under a `clock wall`
  pack. (#478, @dmjb)

### Contributors

Thank you to @dmjb, to @jgeorge44, @PoC-dev and @peclark1 for their testing and QA, and to
the IBM i hobbyists Discord community for their help and support.

## v0.6.0 (2026-12-20)

**Snapshots saved by v0.5.0 do not resume on v0.6.0**, on any machine: the bus state is version 5,
the CISC state version 15 and the System/38 state version 9, and an older snapshot is refused
by name. Boot the machine from its disks instead.

### Highlights

- **The 9404 B10, and OS/400 V1R1 on it.** `init --model B10` declares a B10 with its 2507 MFIOP
  and 6100-015 disk units, 4 to 255 MB of main store; OS/400 V1R1 installs and IPLs on it, with a
  stand-in for the B10's model-unique LIC tape that `init` composes. (#333, #335, #348, #362,
  #432, @dmjb)
- **A B10 whose cards run IBM's own code.** `init --model B10 --own-code`: the 2507 MFIOP and the
  twinax controller (as the B10's 6140) run their own code on stand-ins for the ROMs no media
  carries, and OS/400 V2R1, V2R3 and V3R2 install on it from blank disks to the Main Menu. (#352,
  #361, #430, #433)
- **SNA lines between machines.** The B10's 6152 Comm Adaptor runs SDLC over a serial pseudowire
  (#420), and **Meridian** (`meridian`, crate `solstice-meridian`) carries machines' SDLC lines
  onto an Ethernet LAN, over DLSw and to a snusnu concentrator (#428).
- **The CISC machine's Ethernet: the 2617 LAN IOP**, whose own code can run on the card. (#152,
  @friedkiwi; #255)
- **OS/400 V3R6 installs on a 9402-400** under the hardware environment. (#209)
- **The 9404-200**: `init --model 200`, and OS/400 V3R2 installs on it. (#438, @stlalpha)
- **The CISC machine's main store: 8 to 2040 MB**, 32 MB by default. (#253, @friedkiwi)
- **The System/38 grows its devices**: work station controllers with 5250 display stations over
  TN5250 (the basic WSC's 960-character 5251-1 and 5252 too) and twinax printers, the 9332 and
  9335 disk subsystems, the 3410 tape unit, communications lines CPF varies on, and the console
  in a window. (#140, #141, #144, #190, #215, #234, #248, #279, #283, #425, @dmjb)
- **A profile-guided build** (`scripts/pgo-build.sh`, opt-in): the interpreter runs about 30%
  faster on V4R4, V4R5 and V5R2. (#176, @friedkiwi)
- **The PowerPC AS interpreter runs about a fifth faster**, every machine event at the same step.
  (#186, @friedkiwi)
- **OfficeVision/400's editor works** on a station whose client does Text Assist. (#184, @dmjb)

### Releases and models

- `init --model B10` composes a stand-in for the B10's model-unique LIC tape,
  `storage/model-unique-lic.tap`: the one file Restore LIC searches for, with the fields it reads
  and zeros where the processor's control store would be, write-protected. OS/400 V1R1, V2R1, V2R3
  and V3R2 install with it loaded when the restore asks (A6xx 6051); the tape that came with a B10
  is no longer needed ([its model-unique tape](docs/cisc-b-models.md#the-9404-b10-and-b20)).
  (#432)
- `solstice init DIR --model 200` declares a CISC 9404-200 chassis: processor feature `2030`
  (pseudomodel `00B`, control-store load `84800030`, extended `818002F1` model-feature table),
  machine type `9404`, `16 MB` default main store (`8`, `16`, or `24 MB` enforced), `917B-001`
  MFIOP, blank `6606-030` load-source disk, `6378-001` tape unit at bus position `07` (refusing
  colliding `[disk_unit.7]` declarations), and the default twinax console at `0.0`. (#438, @stlalpha)
- Added `qa/packs/v3r2-install-200.pack` verifying unattended fresh OS/400 V3R2M0 installation on
  the emulated 9404-200 through LIC install, OS/400 install + `PWRDWNSYS`, normal A-IPL, and
  `QMODEL` (`200`), `QSRLNBR`, and `WRKHDWRSC TYPE(*STG)` (`917B`, `6606`, `6378`) checks.
  (#438, @stlalpha)
- **The AS/400 B models.** `docs/cisc-b-models.md` describes the nine B models, the 9404 B10
  and B20 and the 9406 B30 to B70: what each was announced and later sold with, the B10's
  features and disk unit, what the licensed internal code knows of them (its model, storage
  card and disk unit tables, the 6100 as an IBM 0671), what makes an install ask for the
  model-unique LIC tape, and what solstice's `B10` does and does not model. (#412, @dmjb)
- CISC: the B10's disk unit is its own, the 6100-015: 0x967C8 sectors, the count OS/400 V1R1's,
  V2R1's and V3R2's disk tables give it and the count of the physical drives in #347. `init
  --model B10` declares one; `--disk-unit 2=6100` adds another, as a B10's configuration list
  shows two. The 9335-B01 (0xCC0E4 sectors) is in the catalog too, for
  OS/400 V1, which knows it. On V1 each disk unit answers as its own type where V1 knows it and
  as a 9335-B01 otherwise, and names the microcode loads of its class (82700381/82700301 for the
  6100-015, 82700281/82700201 for the 9335-B01). A type named alone (`6100`, `9335`) is the
  catalog's one model of it. (#348)
- CISC: `--model B10` declares a machine for OS/400 V1R1. Its MFIOP's card type is 2507, the
  type V1R1's bus manager tests the IPL parameters for; its processor feature 2508, from the
  name of the B10's model-unique LIC tape file; the model is also in the processor's VPD entry
  and the control-store load id is that tape's, as V1R1's install compares them. V1R1's model
  table (IML load 8070011E) is placed as V2's and V3's are, and V1's FRAT entries are 10 bytes
  apart. On V1 a read of BCU register A answers "no card", which V1's bus manager passes over.
  The disk unit, the tape unit and the workstation function are the D02's, and the register's
  answer is one V1R1 accepts: the B10's own are not known. V1R1 does not IPL on it yet.
  (#333, @dmjb)
- CISC: the B10 takes any whole number of MB of main store from 4 to 255 (`--main-store`,
  `[machine] main_store`), beyond a real B10's 16 MB. 255 MB is the most OS/400 V1R1 runs at:
  at 256 MB its storage management creates no page-out tasks and the system hangs at the first
  shortage of free frames, so 256 is refused. (#362, @dmjb)
- **The CISC machine's main store: 8 to 2040 MB, 32 MB by default.** The 9402 A02 and F02 take
  any whole size from 8 to 2040 MB that main-storage cards present (1 to 8 cards of one size: of
  at most 32 MB each up to 256 MB, of at most 256 MB each above); `init` declares 32 MB. A size
  no cards present is refused with the nearest sizes taken, a size above 2040 MB with the
  largest. The processor's frame words take a unit that grows with main store, which the
  hand-over sets (the System/38's is always the real address), and the translator's hash table
  grows with main store, so a large store costs little speed; a CISC or System/38 snapshot
  saved before this change is refused on resume. The D02 and F04 keep their sizes, and the B10 its 4 to
  255 MB, presented as one entry as before (V1R1 reads no cards). `info` names
  the cards a CISC machine presents, where it said 0 x 0 MB. (#253, @friedkiwi)
- OS/400 V1R1 installs and IPLs on a B10: the licensed internal code from a V1R1 SAVSYS
  cartridge and the B10's model-unique LIC tape, then the operating system, Sign On, PWRDWNSYS
  and an IPL from the disk. On V1 the MFIOP's disk units answer as 9335-B01 and its tape unit
  as a 6346-001, parts V1R1 knows (the catalog's are later ones); both name microcode loads in
  the resource scan table, which V1R1 looks up before an IPL or an install and needs to build a
  resource; Write VPD (0x0331) is kept, answered by later reads and carried in a snapshot (the
  CISC state's version is 11); the microcode downloads (0x2033 and 0x0400 on the disk
  connection, 0x0A11 to the IOP's control function) are completed and dropped; and Read DASD Parameters answers a microcode area at +0C. The parts,
  the load ids and the area's size are values V1R1 accepts, not the B10's own, which are not
  known. (#335, @dmjb)
- CISC B10: OS/400 V2R1 and V2R3 install on a 9404 B10 whose 2507 MFIOP runs IBM's own code
  (`init --model B10 --own-code`), from blank disks to the Main Menu, and PWRDWNSYS turns the
  machine off, on the card's ROM stand-in. (#430)
- CISC B10: OS/400 V3R2 installs on a 9404 B10 whose 2507 MFIOP runs IBM's own code
  (`init --model B10 --own-code`), from blank disks to the Main Menu, and PWRDWNSYS turns the
  machine off, on the card's ROM stand-in. QA: `qa/packs/v3r2-install-b10.pack`. (#433)
- **OS/400 V3R6 installs on a 9402-400** under the hardware environment, from a blank disk to the
  Main Menu, and its installed system IPLs to Sign On: `init --model 400 --feature 2130
  --hardware-model 150`, the 400's 9162 IOP and a 2661 workstation controller
  (`qa/packs/v3r6-install-400-hardware.pack`, [the releases](docs/running.md#the-releases)). (#209)

### Processor

- **The PowerPC AS interpreter runs about a fifth faster.** The run loop no longer makes its
  tests before every instruction: it knows the step below which none can be true (the budget's
  end, the callout deadline, the decrementer's first possible interrupt) and runs to it with one
  compare an instruction, and a code page that holds no callout site skips the callout check. An
  MSR write, a decrementer write, a device access or a debugger stop sends the next instruction
  down the full path, which is the old loop unchanged. Every machine event stays at the same
  step. (#186, @friedkiwi)
- The IMPI processor's clock keeps the machine's time and the guest's epoch apart: the time of
  day is the machine's time plus an epoch, and a SETTOD moves the epoch alone. Interval timer 2
  and the task interval timer are kept on the machine's time, so the date the licensed internal
  code sets in an IPL no longer has to be carried into them or into the host clock's reference.
  The processor's saved state changed with it: a CISC or System/38 `machine.state` saved by an
  earlier build is refused (state versions 12 and 5). (#351)
- **IMPI under the host clock: the machine's time moves with the work.** Each instruction
  carried the machine's time 1 µs on until it was 10 ms ahead of the host, then not at all:
  work could be done in no time, and a wait first repaid the whole lead, so a card that runs
  its own code on the machine's time answered 10 ms late at best. Now the time moves on every
  trip of the run loop at the pace the host last measured, a wait keeps the lead the
  instructions took, and the host clock's time-base raise leaves a clock that follows the host
  alone. A wait for a bus unit's answer (a disk access) carries the machine's time by the
  answer's latency, at most 10 ms, instead of passing in no time: a disk-bound task no longer
  finishes a hundred accesses inside one second of the system's timers. The instruction clock
  is untouched. (#360)
- IMPI `CVSFPD`/`CVLFPD` (float to packed decimal) and `CVSFDF`/`CVLFDF` (float to decimal
  form) round by the task's floating-point rounding mode, the one `SSCA` sets, unless their
  options ask for decimal round, as `CVSFB`/`CVLFB` already do. They rounded to nearest whatever
  the mode. `CVSFPD`/`CVLFPD` now round the float's exact decimal value, not its product with a
  power of ten. The float arithmetic and the conversions to a float still round to nearest. (#273)
- IMPI `CVSFB` and `CVLFB` (float to binary) round by the task's floating-point rounding mode,
  the one `SSCA` sets, unless their options ask for decimal round. They rounded to nearest
  whatever the mode, so a compiled truncation (`SSCA` toward zero, `CVLFB`, `SSCA` back) came
  out one too high for a fraction of a half or more. On OS/400 V2R1 this ended the TCP/IP timer
  job, after which an FTP upload larger than the sender's first window never completed. The
  arithmetic and the other conversions still round to nearest. (#264)
- IMPI: taking a low-water CRE from the ACQ no longer sends a count to the counter named at
  CAT+88 on OS/400 V1. V1 keeps the System/38's hold tables in the CAT, and its CAT+88 names
  the hold hash table: each such count added one to the table's entry 4, which then named an
  arbitrary hold record as the head of a chain. A hold on an object hashing to that entry
  linked records that were in use on other chains or still available, and the system later
  check-stopped (URC 0506) after hundreds of end-of-chain exceptions. V2 and later, which name
  their hold tables in registers, keep the count. (#358)
- IMPI: SVX no longer writes the task's TDE +0x92 back to the value it had at the SVL; as the
  architecture has it, SVX restores the CC, the IAR and the base registers and nothing of the
  TDE. OS/400 V1R1 counts a task's locks in that halfword, and every lock and unlock done in a
  routine entered by SVL was undone: its power-down wrote "TDE LOCK COUNT, HOLD TABLE DIFFER"
  dumps to the system log. `79 eE` (STTDH), whose bare store the restore made up for, now does
  what its microcode does: an operand whose low byte is zero tests the task's state (CC 1 in
  system state, CC 0 in user state) and stores nothing, so V2 and V3's domain checks no longer
  drop a system-state program into user state. CISC snapshots are now state version 12 and
  System/38 snapshots version 5; older ones are refused. (#357)
- IMPI `5A e6` (SETB04I): take a byte interlock. (#151, @friedkiwi)
- IMPI `6D eF` (TRYLK): take a lock without waiting, functions 0 and 2. (#143, @friedkiwi)
- IMPI: a dequeue that empties a send/receive queue's message list stores zeros in the queue's
  first-message address, and a list's last message has a zero next address, on every release.
  Until now only OS/400 V1 had this; V2 and V3 kept the old addresses. On OS/400 V3R2 a
  station contacted again after carrying sessions walked its request queue into a message
  dequeued and freed earlier: the system logged SRC B600 FDC5 and disconnected the station
  right after its link came up. (#435)
- The IMPI MF2 power (CLFMF2, CSFMF2) is a delegated form: `[debug] implicit_svl` can name
  CLFMF2 and CSFMF2, and its default routes both to the guest's routine, as the real AS/400
  does.  The emulator's own power, used when `implicit_svl` leaves a form out, follows
  SC21-9037 for each form: a result too large, zero to a negative power among them, is the
  floating-point overflow exception; an unmasked not-a-number operand is the invalid operand
  exception and a masked one is propagated (the larger fraction of two); CLFMF2's complex
  result and +infinity to the -infinity are the invalid operand exception; CSFMF2's complex
  result and 0 ** 0 are the specification exception, and any infinite source the invalid
  operand exception.  A System/38 traps every MF2 form to its routine, as before.
  (#206, @friedkiwi)
- IMPI's processor and task-control assists are named and stop cleanly: EIAS (`0D eE`), DIAS
  (`0D eF`), INJMCK (`6D eC`) and SETEH (`BE eD`) disassemble with their names and operands, and
  `6D e7` stays the manual's DIAG. None is executed, since what each does to the processor is not
  established: each stops as `UNIMPLEMENTED <op> e<x> <mnemonic> (<reason>)` before it reads an
  operand, with the processor's state unchanged. (#156, @friedkiwi)
- A translation cache for the IMPI processor (`system/tlb.rs`), like the PowerPC processor's:
  the pages the AS/400's translator found present, each hit checked against the page directory
  entry in main store, the whole flushed by the translation instructions and by stores into the
  hash table or the directory. V=R addresses and hits are answered in `xlate` without building a
  lookup. A V3R2 IPL runs 10-14% faster an instruction, and the V3R2 operating system install
  (QA pack, phase 2) takes 2m55s against 3m19s; an IPL on the instruction clock meets the same
  events at the same steps and stops in the same state with and without it. A step-speed
  benchmark (`system/speed.rs`) measures it. (#150, @friedkiwi)
- IMPI: a frame word's form is the system's to declare. OS/400 V1's licensed internal code names
  a frame by the offset of its entry in the primary directory (frame x 32) where V2 and V3 use
  the frame's real address (frame x 512): in the hash chains, the page directory's links, the
  operands of LPDEA, LPDEAR, EPDE, IPDE, RPDE, RRCRR, NPDESI and OPDESI, and HWA's result. The
  machine declares V1's form when the nucleus modules were built 1987-89, and then never V2R1's
  forms with it; every other release runs as before. V1 does not IPL yet. (#305, @dmjb)
- IMPI: three more forms OS/400 V1's licensed internal code needs from the processor, declared
  with its frame words when the nucleus modules were built 1987-89. HWA gives the I/O form
  (word 1 the byte's real address) for immediate bit 0x80 alone, where V2 and V3 ask with 0x81.
  EPDE of a V=R entry whose valid bit is set gives the entry the free form with its status
  cleared, off its hash chain if it is on one. The synchronous bus operation (0D r,8) enables
  task dispatching, as ETD does, once its block is translated. Every
  other release runs as before. (#306, @dmjb)
- IMPI: four more forms of OS/400 V1's licensed internal code, declared with the others when the
  nucleus modules were built 1987-89. HWA stores word 2 (the byte's real address, for an
  I/O descriptor) for immediate 32, where V2 and V3 ask with 33: V1's pager builds its page
  I/O descriptors from it, and with word 2 left stale every page-out wrote another frame. The
  holds are the System/38's (the hold hash table and the available record in the CAT, a
  two-byte request block). CAT+4A names the current TDE by the address it was enqueued by, as
  on the System/38, since V1 derives a process's structures from it. TI's code goes to the
  machine check log at +22, where V1's machine check handler reads it (+44 on V2 and V3).
  Every other release runs as before. (#332, @dmjb)
- **A Motorola 68000 core, `solstice-cpu-m68k`.** The I/O processor cards of the CISC machines
  run 68000 code of their own; this crate decodes, disassembles and runs it: the 68000
  instruction set, the 68000's exception frames, interrupts by level. One decoder serves the
  disassembler and the processor (`cargo run -p solstice-cpu-m68k --example dis`). The 2617
  LAN IOP on its own code is the machine that uses it. (#255)
- **An MCS-51 core, `solstice-cpu-mcs51`.** The 8051 family's processor, for a panel or card
  that runs firmware of its own: the instruction set, timers 0 and 1, the serial port, the
  interrupts and the port pins, whose levels the board gives. (#361)

### Debugger and tools

- **A postmortem at a fatal stop.** `[debug] on_fatal = "debugger"`, or
  `solstice boot ... --debug-on-fatal`, holds the machine where it stopped instead of ending the run,
  and the run then ends as it would have. The default stays `stop`. (#205, @friedkiwi)
  - **The CISC machine:** a guest check stop (`TI`), a machine check, a bus or IOP stop, an
    instruction not implemented, a machine where nothing can ever run, or a path the architecture
    lacks, or an error serving the bus or an IOP. The IMPI debugger waits on `console_listen`, or on
    any free loopback port, named in the session's new `console.port`. A step at the held stop is
    refused on the PowerPC AS machine.
  - **The PowerPC AS machine:** the guest's `attn`, an interrupt with no delivery vector, an emulator
    fault, or a hang. Its debugger serves a `fault` pause on `gdb_listen`/`api_listen`, or on any free
    port when neither is set.

### Clock, panel and service processor

- Each CISC model now declares its own 4-character machine type (`9402` or `9404`) and exact
  4-character service-processor model alignment at SP `0x0A31`/`0x0A35`, in `sp-nvram.json` at
  `solstice init`, and in the boot banner, preserving leading-space models such as `" 200"`.
  (#438, @stlalpha)
- CISC boot and panel re-IPL now seed the 9404-200 system-package byte (`0x70`) at SP IPL
  parameters +24 (`SP 0x0AA4`) alongside the `917B` card type at `SP 0x0AA0`, allowing V3R2
  Restore LIC to recognize feature `2030` as requiring no model-unique LIC tape (`A6026051`).
  (#438, @stlalpha)
- **The panel's window opens on macOS.** It was refused there; with Homebrew's GTK 4 installed
  (`brew install gtk4`) `--window` and `--png` now work, and `boot` opens the window as it does
  on Windows. The program finds Homebrew's libraries itself, a window's menus go in the Mac's
  menu bar, and the System/38 console's window gives the Dock its icon
  ([The front panel](docs/running.md#the-front-panel)). (#279, @dmjb)
- **The window's toolkit gains a menu bar and a folder dialog**, key events for the face, the
  mouse's presses on the picture and a link cursor over what can be clicked. (#279, @dmjb)
- The service processor answers an `attn` that leaves a request in the attention area the boot
  control block names, and resumes the processor; a signalled termination, or a command it does
  not answer, ends the machine with the reason. (#209)
- The IPL parameters name the load-source device (`+0x06`), the address an A or B IPL's IOP marks
  as the load source. (#209)
- The processor's type (`+0x410` of processor area 0) is the declared processor feature: the
  service tools showed `****`. (#209)

### Bus, workstations and storage

- **OfficeVision/400's editor works on a station whose client does Text Assist.** A station
  declared `text_assist = true` takes the 5250 text data stream (Write Structured Field `d9 30` to
  `3b`): it keeps the text screen and the controller's tables, enforces the IBM workstation IOP's
  DP/WP command rules, and holds the client's answer to the editor's Read Text Screen for the
  system, as for any operator read. Save Screen, Restore Screen and a client attaching mid-edit
  put the edit back as it was. A Write Structured Field carrying several structured fields is
  split by their lengths; before, a field whose length began with `04` was read as a command.
  Without `text_assist`, Read Text Screen is rejected as before and the editor ends with
  "Internal error occurred." ([Text Assist](docs/console.md#text-assist)) (#184, @dmjb)
- **The 2661's own code runs on a timer tick of 100 ms.** The tick was 10,000 machine steps
  (5 ms), chosen; by the code's own measure of its idle loop an idle card then counted as
  loaded, and its discovery polls came every 150 ms. The code sends a station nothing when it
  drops its session and counts on the station going unpolled long enough to start over: a
  display that runs its own firmware never did, and got no Sign On after a code-patch
  download. The tick is now 200,000 steps. (#344, @dmjb)
- **A B10 whose 2507 runs its own code has its 6152 Comm Adaptor** (EIA-232 / V.24) in the card's
  adapter slot 2: the card's program finds it at start-up, tests it, and reports its port to
  OS/400. **`[mfiop] line_speed`** sets the line's speed (600 to 19200 bits a second; 9600
  undeclared). **`[mfiop] line`** carries the line to another process as UDP datagrams, a
  serial pseudowire (`"udp ADDRESS:PORT [PEER:PORT]"`): another B10's 6152, Meridian, or the
  `sdlc_peer` example's SDLC station; the datagrams are a first form and may change in a later
  release. Two B10s
  joined this way bring up an SDLC link between them on IBM's own code at both ends and exchange
  SNA distributions. **Meridian** (`meridian`, below) carries the line onto an Ethernet (IEEE
  802.2, SAP 04), and `lan_peer` is a station there. The stand-ins report no 6152. (#420)
- A unit of the CISC bus can read the machine's time (`BusIo::time`) beside the step count, for a
  card that runs its own code and keeps a clock of its own. The System/38 channel's devices are
  handed the same time (`ChannelIo::time`, before `tod`). (#351)
- **The CISC machine's Ethernet: the 2617 LAN IOP.** `[lan] type = "2617-001"` (or
  `solstice init --model A02 --ethernet TAP`) declares a LAN IOP of its own at bus card position
  3. V3R2 varies a line on to its port, runs TCP/IP (STRTCP, PING, telnet), APPC over 802.2 link
  stations and IPX (`*ETHV2`, `*SNAP`, `*ETHNTW`), and takes a communications trace. Its wire is
  the host's, declared as the RISC port's is: a TAP interface on Linux, a vmnet mode on macOS
  (under `sudo`), a mode's TAP interface on Windows. A RISC model with SPD I/O carries one
  under the hardware environment. (#152, @friedkiwi)
- `solstice lan DIR down|up`, and the control port's `link` request (`state`: `down` or `up`),
  pull the LAN port's cable out of its wire and plug it back in, on the 2617 and the 2723 alike.
  (#152, @friedkiwi)
- The SPD bus's state moves to version 5 (versions 1-4 still load); the CISC state sections
  move to version 9 (8 is #203's), and an older snapshot is refused on resume. (#152, @friedkiwi)
- CISC: a display on the 2661 twinax workstation controller's cable is the color 3179-2 unless
  its table or `--station` names another (it was the monochrome 3196-A1). `twinax-station`
  takes the same default. A machine whose `chassis.toml` names its displays is unchanged. (#293)
- CISC supports the 6105-020, a 320 MB disk unit in the B10's feature 6106. Each unit has
  625,356 sectors of 520 bytes. OS/400 V2R3M0 IPLed from original B10 disk images with
  6105-020 units at MFIOP positions 1 and 5 and 6100-015 units at positions 2 and 3. (#374)
- CISC machine declarations now accept `6378-001` in `[tape] type`, reporting `*QIC525` (`0x0800`)
  in Read Tape Parameters and its format-2 VPD density sets (`*QIC120 | *QIC525` written,
  `*QIC24 | *QIC120 | *QIC525` read), and each CISC model now specifies its MFIOP tape bus
  position (`00` on `A02`/`F02`/`F04`/`D02`/`B10`, `07` on 917B-based models) with explicit tape
  unit-address binding in `Mfiop::new`. (#438, @stlalpha)
- CISC: a B10 takes the twinax workstation controller that runs its own code
  (`[twinax_controller."C"]`) as its own card, a 6140: the board names itself 6140, model 1, and
  answers "not loaded" until its code runs, as OS/400 V1 needs to load it and open it. V1R1 then
  loads its own 1988 build of the controller's code. At card position 2 its display is the
  console through an install, a manual IPL and a normal one; at another position V1's automatic
  configuration creates the controller and display. The A02's and F02's card is the 2661 as
  before. (#352)
- Twinax line device: a ring poll's response is told as new only when its level changed and its
  keyboard frame holds a key, and a ring block turned into a watch for not busy is polled until
  the station is not busy. The 1988 code took every response for a keystroke (operator error
  0002) and ran out of buffers; the 1997 code reads either rule alike. (#352)
- **`solstice init --model B10 --own-code`** declares a 9404 B10 whose cards run IBM's own code,
  with no file of the user's: the 2507 MFIOP on its own program (`[mfiop] code = "own"`, the
  emulator standing in for its ROM and its control panel) and the 6140 workstation controller
  on its own code at card position 2, the console its display 2.0.0 and the model's 5225 on
  its cable. Without the flag a B10 is declared on the stand-ins, as before. (#361)
- **`solstice init --model B10` declares the B10's two 6100-015 disk units**, as the machine was
  shipped (`--remove-disk-unit 2` takes the second out), and says that its install asks for
  the B10's model-unique LIC tape. (#361)
- **A 5225 printer on the cable of a twinax controller that runs its own code**
  (`[twinax_station."C.P.A"] device = "5225-1"`, no port): the controller's code polls it as a
  printer, OS/400's automatic configuration creates its device, and its jobs go to
  `printers/C.P.A`, one file per spooled file. The front panel shows it as it shows a
  stand-in controller's printer: the PRINTER bar, its jobs and pages. (#361)
- **The 9404 B10's panel can be worked key by key.** `solstice panel DIR key select-up`,
  `select-down`, `enter` and `delayed-off` (the control port's `key` request) each press one key
  of the panel once, on a B10 whose 2507 runs its own code: the operator steps the Function
  display and presses Enter as at the machine, where `cpfunction N` did both at once. A machine
  whose panel has no keys of its own refuses and says so. What the card's panel shows is
  the control port's `status` key `panel_display`. (#361)
- CISC: a twinax printer may be a 5225 model 1, the continuous-form line printer
  (`--printer 1.0=5225-1`, or `device = "5225-1"`), beside the 3812 model 1. `init --model B10`
  declares one at 1.0, which `--remove-printer 1.0` takes out. OS/400 V1R1's
  automatic configuration creates and varies on a device for it, where it creates none for the
  3812 (its own CRTDEVPRT refuses the form feed it chooses for one); the first job of a writer
  stops for the forms alignment inquiry, as on a continuous-form printer. (#350)
- A twinax printer's station is named by its address on the CISC releases: port and switch
  setting in its resource key's first two bytes (`pp ss 00 FF`, the console's `000000FF` its 0.0),
  and it is activated on 7 x port + switch setting.  OS/400 used to configure a printer at 1.0 as
  port 0, switch setting 1; it now creates PRT01 at port 1, switch setting 0, on V1R1, V2R1, V2R3,
  V3R1 and V3R2.  On V1R1 a printer station's VPD record starts with its key, as a display
  station's does, so its device description varies on. (#339)
- CISC bus: what OS/400 V1's licensed internal code sends differently, declared with its
  processor forms when the nucleus modules were built 1987-89. Bus command 82 is a message
  to a unit (V1's bus manager sends its messages so; V2 and V3 send 02 and 42). An IPCF request
  message is read for its whole length across its page's end: V1's are contiguous in real
  storage and carry no continuation descriptor. The MFIOP routes the selector 0008/0008, V1's
  run-time open of its load source, to the disk or the tape by the open's unit address, as it
  routes 0008/0000. Every other release runs as before. (#307, @dmjb)
- CISC: OS/400 V1 finds its console. On V1 the workstation function answers at its card position's
  bus unit, 2, without an address written to it (V1 sends no direct select F0), and a twinax
  display station's VPD record starts with the station's resource key and carries its keyboard
  identification at +20: V1's console search takes a display only with a keyboard named there (SRC
  A6005004 otherwise), and its configuration manager answers the console's activation only when
  the record starts with the key (A6005002 otherwise). The B10's workstation function is a 6140,
  the B10's own twinax workstation IOP. On V1 every unit of the bus reads a request message whole,
  the workstation function's too. V1R1 on a B10 then binds its console session and shows the
  Dedicated Service Tools sign-on of an installed disk. (#334, @dmjb)
- **The CISC 2617 LAN IOP can run its own code.** `[lan] code = "own"` puts the card itself in
  the machine: a 68000, its storage, its bus adapter and an Intel 82596 Ethernet controller
  (`solstice-lan-iop`), running the card's boot ROM, its diagnostics, its base and the LLC and
  MAC programs the system downloads to it. The ROM is read from the user's V3R2 install tape
  (`solstice init --lan-code-from TAP`); nothing of the card's code is in the emulator.
  `code = "stand-in"`, the default, is the port as before; a 2625 takes the stand-in only.
  V3R2 on an A02 installs with the card, varies an Ethernet line on, runs TCP/IP over the
  host's TAP and passes the FTP pack on both clocks; snapshots hold the card. The card's
  diagnostics add two to three minutes to an IPL. The card keeps a clock of its own on the
  machine's time (`BusIo::time`): its speed does not depend on how busy the system processor is. See [docs/impi.md](docs/impi.md#the-card-on-its-own-code). (#255)
- **Other routers reach a machine behind Meridian.** A snusnu line's machine is published as
  this router's CP and LU routes; an open another router sends toward one of them in the
  concentrator's session profile (`CIRCUIT_PROFILE_SESSION_V1`: one LU-LU session a circuit,
  its units reduced to sequence number, RH and RU) is now accepted when that line's link to its
  machine is up or coming up, and refused as busy when it is not or the line already carries 32
  such sessions. Only an open in another profile is still refused as unsupported. Each session
  shares the machine's one link with the line's own circuit: its BIND is given a local-form
  session identifier of its own -- the ODAI that of the converter's end of the machine's line
  (0 the primary's, 1 the secondary's), the addresses the highest pair no session on the link
  holds -- and goes to the machine as a FID2 unit, in segments no larger than the machine's
  identification says it takes; what the machine sends on that identifier is taken off the link
  for the session's circuit (the BIND's response as its result, UNBIND, an isolated pacing
  response as one pacing credit, the rest as information on its flow), and everything else
  stays the native circuit's. A pacing credit from the circuit is an isolated pacing response
  to the machine (a solicited pacing message under adaptive pacing). Units go to a circuit
  within its byte credit; a circuit that ends with its session up has the machine sent a cleanup
  UNBIND; the link's end resets the sessions' circuits. Of the stations of a multipoint line
  the one whose own circuit reaches the opening LU takes the session. (#428)
- **Meridian (`meridian`, crate `solstice-meridian`)** carries machines' SDLC lines onto an
  Ethernet as IEEE 802.2 logical links (SAP 04), one converter per line, each line a `[[line]]` of
  a TOML file (`machine`, `station`, `tap`, `own`, `other`, `role`, `status`, `commands`); one line
  can also be given on the command line. `role` is the end of the machine's line the converter
  takes: `auto` (the default) finds it from the machine -- a machine that speaks first (XID or
  SNRM) has a primary's or negotiable line and the converter is its secondary, one that stays
  silent until the far end identifies itself has a secondary's and the converter is its primary,
  and a negotiable machine is made the secondary when the far one is the primary, or negotiable
  too with the lower LAN address -- so any two lines but *SEC/*SEC and *PRI/*PRI link. `secondary`
  (the machine the primary) or `primary` set it; a set role goes to the LAN as a fixed one. An
  identification carrying an XID negotiation error (control vector X'22') is reported with its
  byte, bit and sense data, and ends the exchange; with a set role, one whose fixed role is the
  machine's own is answered with a negotiation error (roles not compatible), and the converter
  changes ends once if its machine's node identification gives way (of two primaries the lower, of
  two secondaries the higher). Frames
  to other SAPs (an OS/400 Ethernet line's SNAP IP traffic) are left alone. The machine's last identification answers the LAN station only
  while the machine is there. A line can instead say `dlsw = true`: its link then goes over TCP to another data link switch
  (RFC 1795, one connection between two switches as RFC 2166 has it; a `[dlsw]` table gives the
  port to listen on, 2065 by default, and the peers to dial), so two Meridians carry a link across a
  routed or NATed IP network: the circuit is found and started (CANUREACH, ICANREACH, REACH_ACK),
  identifications cross as XIDFRAMEs, the mode as CONTACT/CONTACTED, information as paced
  INFOFRAMEs, the link's end as HALT_DL. A `[[lan]]` table (`tap`, `stations`, `remotes`) is the other kind of
  end: a data link switch on an Ethernet, where an OS/400 machine's LAN line reaches a far station
  through DLSw; the switch ends the station's logical link there (it tests that the station is
  present before it answers for it, and slows it with RNR while the circuit is behind). A line whose machine polls more slowly than
  the LAN sends says RNR to the LAN until it has caught up, and over DLSw the next window is granted
  only when the link has taken the last. An SNA unit on the expedited flow (a pacing response) goes
  ahead of the normal flow waiting in Meridian's queues, and the backlog of a busy line is held just
  before it, so a file going one way no longer starves one going the other. (#428)
- **Meridian reaches a snusnu concentrator itself.** A line that names a route in place of a TAP
  (`snusnu = "NETID.NAME"`, with the machine's `cp` and optional `lu`) is carried as one circuit
  of snusnu's router protocol: a WebSocket (`snusnu.v2`, native DLC/PIU profile) to the
  concentrator, with no router or TAP between. A `[snusnu]` table gives the `url` (`ws://` only:
  a `wss://` concentrator is reached through a local TLS tunnel such as socat), the `Host` header
  and the router credential (`token` or `token_file`). Meridian publishes each line's machine as
  this router's CP and LU 6.2 routes, opens the circuit when the machine first identifies itself,
  and ends the machine's LLC2 link as a router's LLC2 adapter does: identifications cross as XID
  events (a far end that has settled has the machine's retries answered with its last response),
  TEST and SABME are answered locally, information crosses within the circuit's byte credit. A
  route the concentrator answers ROUTE_GONE for (its router reconnected or left) is not asked
  for again: the target is looked up in the routes published now, and the stale route is tried
  again only after a minute or when its router publishes. No new dependencies: the WebSocket
  framing and the protobuf fields are written here. (#428)
- **Multipoint lines.** Lines of Meridian's file that name the same `machine` are the stations of
  one multipoint SDLC line (`CRTLINSDLC CNN(*MP)`, a controller each at its own `STNADR`): the
  wire is opened once, every station's converter hears the machine and answers the polls to its
  own address, the carrier is up while any station sends, and each station has its own link -- a
  TAP, DLSw or snusnu circuit -- so one B10 line reaches several partners at once. Each station is
  a secondary (the machine polls it); two at one address are refused. Stations that are one
  machine publish its CP and LU to a snusnu concentrator once. (#428)
- **Meridian summary.** A `[summary]` table shows every line at a glance: `file` a short block each
  station (link, polls, traffic, errors, the latest events), written once a second; `json` the
  same as JSON; `http` an address where a page of it (one card each station, the last minute's
  traffic as a graph, refreshed each second, no script) and `/status.json` are served. The
  stations of a multipoint line are shown together, in station order. Each line's own `status`
  screen stays as it is. Serve the page on a loopback address: it shows the machines' network
  names and traffic. (#428)
- **A 9404 B10's 2507 MFIOP can run its own code.** `[mfiop] code = "own"` puts the card itself
  on the service side of the bus (`solstice-mfiop-2507`): it loads the card's program from the
  load source, IPLs the system, and is then the system's I/O processor for the disks and the
  tape unit, with its control panel. The card's program is the system's own,
  from the machine's media; the card's ROM and the panel's firmware are the emulator's
  stand-ins, or the user's images (`solstice init --model B10 --mfiop-rom FILE`, `--panel-rom
  FILE`). With
  the panel's firmware in the machine's storage and `[mfiop]` undeclared the card runs its own code;
  `code = "stand-in"` is the service processor and MFIOP as before. The IPL type is the one
  the panel holds: the system writes it there and reads it from there, the panel keeps it
  while the system's power is off, and the machine's storage keeps it from one run to the next
  as the panel's battery does (`storage/panel-2507.mem`). An install from tape, a tape change,
  the system's own unload of a cartridge, a power-off and a re-IPL the system asks for are
  carried; the card's power-off frame makes the panel switch the system's power off itself. A
  snapshot of the card is not: a run on the card's own code does not resume. `[mfiop] rate` sets the card's pace against the machine's time.
  See [docs/impi.md](docs/impi.md#the-2507-on-its-own-code). (#361)
- **The CISC bus reaches bus units 0 and 1 through one owner, the service side.** The service
  processor and the MFIOP were two fields of the bus; they are one type
  (`solstice-machine-impi`, `service_side.rs`) whose roles the bus and the run ask for: storage,
  the control panel, the media, the disks, the state. Nothing a machine does changes; a machine
  model can now put another implementation behind the same roles. (#361)
- **The 2507 on its own code needs no file of the user's.** The control panel's firmware is on
  no media either, so the emulator stands in for the panel as it does for the card's ROM
  (`solstice-mfiop-2507`, `panel_standin.rs`): it answers the card's frames, shows its reference
  codes, steps the Function display by the keylock and the limits the card gives, passes Enter
  on functions from 12 up to the card, selects the IPL type at function 02, keeps the panel's
  two battery-backed bytes and switches the system's power, on the firmware's own timing.
  `[mfiop] code = "own"` now runs with nothing in the machine's storage. A user who has the
  firmware can still run the panel on it (`init --panel-rom FILE`, which declares `[mfiop]
  panel = "image"`). What the stand-in does not have stops the run and names itself.
  See [docs/impi.md](docs/impi.md#the-2507-on-its-own-code). (#361)
- **The B10's 6152 line is a serial pseudowire over UDP, and only that.** `[mfiop] line = "udp
  ADDRESS:PORT [PEER:PORT]"`: the two ends are peers (neither listens nor dials; without `PEER`,
  an end answers whichever far end sends first). A datagram lost on the way is a frame lost on the
  line, which SDLC recovers from by itself; duplicated or reordered datagrams are dropped, the
  leads ride in every datagram, and a far end not heard for five seconds drops its leads. The TCP
  forms, `"listen ADDRESS:PORT"` and `"connect ADDRESS:PORT"`, are gone: a file that has one is
  refused, naming the UDP form. Meridian's `machine` takes the same spelling, or `"udp fd:N
  [PEER:PORT]"` for a UDP socket it was started with (a parent in the machine's network namespace
  bound it); its TCP forms (`ADDRESS:PORT`, `fd:N`) are refused likewise. (#428)
- A twinax controller on its own code tells in the operator log of a station it left unpolled
  for more than 270 ms. (#408)
- `init --model B10 --remove-station 0.0 --remove-printer 1.0` takes the console and the printer
  beside it off together: each was refused for the other. (#408)
- `init --model A02` and `--model F02` name the V3R2 master tape (`os400_v3r2master.tap`) as the
  tape to install from, and the README, impi.md, running.md and configuration.md install from it,
  with no second volume. (#208, @friedkiwi)
- **The 2507 on its own code needs no ROM image.** The card's ROM is on no media, so the
  emulator stands in for it (`solstice-mfiop-2507`, `rom_standin.rs`): the ROM's address range
  holds landing addresses, and when the card's processor arrives at one the emulator does what
  the card's program expects of the ROM there. Start-up asks the panel for the IPL, reports its
  progress to the panel (the `C1xx B1xx` codes), scans the disk bus, loads the card's program
  from the load source or the install tape and starts it, in the time the ROM takes; while the
  program runs the stand-in is the services it calls. A service it does not have stops the run
  and names it. A ROM image is no longer needed; a user who has one can still run the card on
  it (`init --mfiop-rom FILE`, which declares `[mfiop] rom = "image"`).
  See [docs/impi.md](docs/impi.md#the-2507-on-its-own-code). (#361)
- CISC B10: the 2507's ROM stand-in answers the two bus functions of V2's walk of the card
  that the ROM handles itself: CE with subcode 70, and CF with subcode 01, the card's test of
  its path to the system's storage (a page written, patterned, read back and checked, then
  the reply). The run stopped there before. (#430)

- CISC B10: the system's walk of the own-code 2507 as one of its I/O processors (bus functions
  CF and CE, which OS/400 V2R1 sends and V1R1 does not) reaches the card's own code; the service
  side dropped them, and the card's answers are posted from the card's position. (#430)
- CISC B10: the 2507's tape unit accepts PREVENT/ALLOW MEDIUM REMOVAL. OS/400 V2R1's MFIOP code
  sends it while it readies the tape for a type D IPL, and stopped at SRC 6346 0001 when the unit
  refused it. (#430)
- CISC B10: the 2507's tape unit reports a block of another length than asked with the drive's own
  code (0x0F) in sense byte 13. OS/400 V2R1's MFIOP code classifies a check condition by that byte;
  with 0 there, the short volume label stopped the type D IPL at SRC 6346 0001. (#430)
- CISC B10: the 2507's tape unit gives the drive's own codes in sense byte 13 for a tape mark
  (0x0B), not ready (0x12) and a unit attention (0x1C); it accepts ALLOW MEDIUM REMOVAL with no
  cartridge; the system's UNLOAD leaves the cartridge seated and not ready until a LOAD or the
  operator's change. OS/400 V2R1's install now asks for the machine-unique tape (A602 6051) after
  its Licensed Internal Code, as on the stand-in MFIOP. (#430)
- CISC B10: the own-code 2507's scan operations on the processor (a direct select of unit 0, port
  D9) are answered while the system runs, as they are in the IPL's diagnostics. OS/400 V2R1's card
  code gives two clock controls before the IPL that ends its Licensed Internal Code install; the
  run stopped there. (#430)
- CISC B10: the own-code 2507 runs at its own pace while it sets its real-time clock for the
  system (service function 0x41, which OS/400 V2R1 gives): its code waits in a delay loop and
  takes the clock for failed unless it then reads later than it was set. At the faster pace
  OS/400 reported the service processor's clock failed (CPF1096), and its PWRDWNSYS then never
  turned the machine off. (#430)
- CISC B10: the 2507's tape unit gives the drive's own code (0x15) in sense byte 13 for a read past
  the recorded data. With another code the card's code reported an equipment check. (#430)
- CISC B10: the own-code 2507's disk units take the microcode download OS/400 V2R1's card code
  gives them: the vendor command C0, SEND DIAGNOSTIC with a parameter list, and an INQUIRY of
  0x88 bytes. The card ended the system's download request with an error and logged the unit.
  (#430)
- CISC B10: an SDLC line on the own-code 2507's 6152 varies on under OS/400 V2R1. Its card code
  asks the adapter's identification ROS for the length of a block it keeps for the card's ports
  (record "BL"); with no such record its line program stored through a null pointer and the
  machine stopped at the vary-on. (#430)
- CISC B10: the own-code 2507 IPLs a V3 load source. V3's directory holds the nucleus in two
  loads, the second compressed; the card's own code expands it, and the processor's microcode
  stand-in now asks the card for both. The IPL stopped by name before. (#433)
- CISC B10: a request the own-code 2507 sends on its own (its tape unit's volume statistics at
  an unload) goes to the queue the system's own table of I/O queues names for it. It went to
  the queue of the first asynchronous request the system had sent the card, which in V3 is an
  I/O manager's own: the manager took a program exception and the system terminated (SRC D600
  0298). In V1 and V2 the two are the same queue. (#433)
- The service processor's OLC answer and CE acknowledgements come from the unit the message was
  addressed to; every answer does, by construction. (#209)
- The storage controller takes V3R6's disk selector (IPCF service `0x0002`). (#209)
- The IOP answers `0x0442` RetrieveMeas NOT COMPLETED, as it does StartMeas. (#209)
- The hardware environment's I/O VPD carries copper tag `0x100a`, the one V3R6 and V4R5 both take. (#209)
- **The System/38's basic work station controller and its 960-character displays.** A WSC (the
  controller whose microcode is in ROS, the one that takes the 5251 model 1 and the 5252 Dual
  Display Station) runs CPF with them: `[work_station."OU-UU"] device = "5251-1"` or `"5252-1"`
  on a `type = "WSC"` controller, presented to a TN5250 client as the 5251-11 (CPF's 12-line
  stream in its top rows), and `--work-station-controller OU=WSC|WSCE` declares a controller or
  changes its kind.  The declaration refuses them on a WSCE, and a WSC at a WSCE-only OU, as CPF
  does.  The controller keeps the device type each LU-LU bind names (the VMC's codes: X'41' a
  5252, X'81' a 5251-1, X'C2' a 1920-character display, X'20'-X'2D' the printers) and the session
  says when it is not the declared station's.  `qa/packs/s38-cpf-wsc.pack` installs CPF on a WSC
  made in MCR Update (IOC RAM Installed N) and varies a 5252, a 5251-1 and a 5251-11 on.
  (#425, @dmjb)

### OS/400 V2

- **OS/400 V2R1 on the LAN: the 2625 Ethernet IOP.** `[lan] type = "2625-001"` declares the
  LAN IOP V2R1 knows, at the 2617's card position and with its wire: the same port, answering
  V2R1's own records for the activation, the SAPs (opened and closed), their registration
  (and its undoing) and the MAC's configuration. On a D02 with V2R1's TCP/IP an Ethernet line
  varies on, PING runs both ways and FTP stores and retrieves members over a TAP interface;
  ENDSBS QTCP, the line's vary-off and PWRDWNSYS complete. `init --ethernet` declares the 2625
  on the D02. The 2625 carries TCP/IP on an `*ETHV2` line; SNA over it does not
  connect yet. The LAN IOP's state carries its card, so the CISC state sections move to
  version 10 and an older snapshot is refused on resume. (#267)

### System/38

- The System/38's check that an operation is one its processor executes (else an implicit SVL,
  or the operation exception for 00, 40 and FF) is a table lookup by operation code and
  extender: it decoded every instruction a second time to read its name's status. An IPL of an
  installed CPF system takes 12.5% less CPU time, and on the instruction clock leaves the same
  trace. (#276, @dmjb)
- A SENDM or EQM whose message is monitored (descriptor byte 1 nonzero) now takes the
  monitored-SRM exception (`0C`) on the System/38 before the element is enqueued, with the queue
  set busy for the task and its page pinned, as SC21-9037-03 describes for the send and enqueue
  instructions; only RECM and DQM took it before. CPF's Materialize Queue Messages counts on it:
  it enqueues a monitored marker to have the processor make the queue busy for it, then unpins
  the page with HVVA, which underflowed and stopped the machine with a machine check. The AS/400
  is unchanged. The pin and unpin an interrupted queue access takes are traced at the verbose
  log level. (#225)
- **The 3410 answers as the 3430 does.** A command to the 3410 with no reel stopped the run; it
  now ends not ready, so CPF says `Device QTAPE1 dropped ready` and a reel mounted after it
  works. A write to a reel without its ring stopped the run too; CPF now says `Missing write ring
  on vol on dev QTAPE1`. Its write recovery's erase gap (X'44') erases the reel from the position
  on, so the rewrite lands where the failed block was, and its loop write-to-read (X'69') passes,
  as the emulated drive's electronics do. The System/38's snapshot sections move to version 3,
  the 3410's state carrying the unit check its next sense reports, and an older System/38
  snapshot is refused on resume. (#211, @dmjb)
- **The 3410 tape unit** on its 3411 control, OU X'15', the second tape unit the machine
  configuration record names: `[tape] type = "3410"` puts the reel on it. It reads labels and
  data (several blocks a read, wrong length and tape marks reported in the 3411's device status),
  writes labels, a save's blocks and tape marks, and spaces blocks and files: CPF installs from
  it, and INZTAP, SAVLIB and RSTLIB save a library to it and restore it. (#144, @dmjb)
- **A tape loaded after the IPL works, and a command to an empty 3430 no longer fails its control
  unit.** A command to the 3430 with no reel now ends in the unit check CPF's 3430 error
  recovery (`#LOSGERP`) reads as the drive not ready, E014 0013 "tape not mounted": CPF says
  `Device QTAPE5 not ready` and, once the operator mounts a reel, the same command works. The
  sense it replaces sent CPF to "Control unit QTAPEA failed", which took the tape unit down until
  it was varied off and on. `s38-cpf.pack` phase 17 starts without a reel, finds the drive not
  ready, mounts one, and saves and restores a library. (#202, @dmjb)
- **Erase gap on the 3430.** The IOM's write recovery after a data check backspaces over the
  block, erases a gap and writes it again; the erase gap stopped the run. It now erases the reel
  from the position on, as clear tape does, so the rewrite lands where the block was. (#202, @dmjb)
- **Loop write-to-read on the 3430.** When a data check outlasts the retry passes the IOM sends the
  block through the drive's electronics (command X'69') to tell a bad tape from a bad drive; that
  stopped the run. It now passes, as the emulated drive's electronics do, so CPF blames the tape
  ("Media error writing file ... (C G)") and the tape unit stays usable. (#202, @dmjb)
- **Up to six 62PC drives.** `storage/62PC3.img` to `storage/62PC6.img` declare drives 3 to 6 at
  OU X'91', X'D1', X'10' and X'50', the OUs MCR Update takes a 62PC on, as `storage/62PC2.img`
  declares drive 2; an empty file is a new drive. A drive the machine configuration record does
  not name is not used: MCR Update adds it and Auxiliary Storage Initialization's Add Selected
  DASD adds it to the system ASP, as on a real System/38. `info` lists the drives there are,
  snapshots carry them (the state's version is now 4), and a pack's `drives N` takes 1 to 6.
  `qa/packs/s38-62pc-6.pack` installs CPF on all six, and `qa/packs/s38-62pc5-9335.pack` on
  five 62PCs and a 9335. (#280, @dmjb)
- The 72MD holds its commands to the diskette as the real drive would, and stops the run naming
  the FOB where they differ: the access arm keeps its cylinder, and a command's seek must bring
  it to the cylinder its ID names (2C seeks; 0C and 04 recalibrate). Byte E must be the track's
  whole format, FM or MFM included. A transfer runs on to head 1 of its cylinder and no
  further. A format writes the sector IDs its data gives and refuses wrong or repeated ones
  ([What the 72MD checks](docs/s38.md#what-the-72md-checks)). (#192, @dmjb)
- **The 9332 model 400 disk subsystem.** `storage/9332-C0.img` and `storage/9332-C1.img` declare
  its two actuators at OU X'C0' and X'C1', behind its I/O processor at X'96': the start-up's I/O
  processor commands, code loads (kept, not run) and wrap test; the SCA's attachment status for
  the I/O processor; blocks by relative block number with their headers. Auxiliary Storage Init
  adds them to the system ASP ([The 9332](docs/s38.md#the-9332)). (#140, @dmjb)
- **The 9335 model B01 disk subsystem.** `storage/9335-C0.img` and `storage/9335-C1.img` declare
  its two actuators, 428 MB each, at OU X'C0' and X'C1' behind the 9332's I/O processor at
  X'96', in the 9332's place. MCR Update makes the machine configuration record name it, and
  Auxiliary Storage Init adds the actuators to the system ASP; the VMC's read of the
  controller's microcode area at each IPL finds none kept, and it sends none
  ([The 9335](docs/s38.md#the-9335)). `qa/packs/s38-cpf-9335.pack` installs CPF on one 62PC
  and a 9335 from blank drives (`drives 1 9335`). (#248, @dmjb)
- **Strings 3 and 4, and the second I/O processor.** `storage/9335-E0.img` to `9335-EF.img` (or
  `9332-...`) declare up to eight more units on strings 3 and 4 (OU X'E0'-X'EF'), behind a second
  I/O processor at X'97' with its own wrap buffer and its attachment status under SCA key X'16'.
  MCR Update offers them only on the larger models (the sales manual: Models 400, 600 and 700,
  codes MODB, MODD, MODE). A pack's `drives N 9335 UNITS` now takes 1 to 16 units. (#286, @dmjb)
- **Up to eight 9332s or 9335s.** `storage/9332-C2.img` to `9332-CF.img` (or `9335-...`) declare
  further units, two actuators each, on strings 1 and 2 (OU X'C0'-X'CF') behind the I/O processor
  at X'96', as `9332-C0.img` and `C1.img` declare the first. MCR Update adds them to the machine
  configuration record with their registers; strings 3 and 4, a second I/O processor's, are not
  modelled. Snapshots carry the files, a pack's `drives N 9335 UNITS` makes 1 to 8 units new, and
  `qa/packs/s38-cpf-62pc6-9335x8.pack` installs CPF on the largest machine modelled: six 62PCs
  and sixteen 9335 actuators. (#281, @dmjb)
- **The address regeneration asked for at the rotary switches**: an IMPL with the right rotary
  switch at C (`--ipl 5C`, or the switches and Load at the panel) asks the machine for the
  address regeneration routine, as indicator code 0911's procedure has the operator do. The
  VMC already read the switch; now the IMPL's log, Load's answer and the terminal panel's
  question before Load say what is asked. The VMC runs the routine when more than four fifths
  of the permanent addresses are used, and the IPL is the normal one otherwise. The condition
  indicators do not show the routine's code 3F30 yet. (#252, @dmjb)
- **The Auto-IMPL switch and a utility power interruption**: the operator/service panel has the
  Auto-IMPL feature's switch (`panel DIR auto-impl on|off`, the control port's `auto-impl`, `a`
  on the terminal panel), and `panel DIR power fail` interrupts the utility power. With the
  switch on and the machine's Auto-IMPL function enabled, the system powers off where it stands
  and IMPLs by itself in the same run; the SCA tells the VMC it is the Auto-IMPL, so CPF starts
  without its START CONTROL PROGRAM FACILITY PROMPT and QAUTOIMPL reads '1'. Each IMPL enables
  the function; the switch turned off, PWRDWNSYS, Force Pwr Off, the operator's power off and the
  check stop disable it, and then a power interruption leaves the power off. The control port's
  status carries the switch as `s38_panel.auto_impl`. `qa/packs/s38-cpf.pack` phase 20 covers it.
  (#418, @dmjb)
- **A binary overflow on the System/38 is the binary overflow exception.** AH, AHI, AHR, AHRI,
  SH, SHR, SLA, AC, SC, ZAC and CVPB whose signed result does not fit raise X'20', the instruction
  completed, when the task's exception mask allows it (TDE byte +14, 0x80); masked, the occurrence
  is recorded in the TDE (byte +1C, 0x80). AHI's condition code on an overflow is the sign the sum
  would have had, not 3 (SC21-9037-03 p.2-20, p.5-6, p.10-6). The AS/400 is unchanged. (#178, @dmjb)
- **A System/38 communications line can have a far end**: `[communications_line."22"] line =
  "udp ADDRESS:PORT [PEER:PORT]"` carries the line on the serial pseudowire, as `[mfiop] line`
  carries the B10's 6152. A frame the VMC writes goes out whole; the frames that answer a poll
  end the read, each followed by its status and length, up to the one with the final bit. The
  line holds DTR and RTS up from its initialize. Without `line`, nothing changes. Once
  a station is contacted the line's controller polls it by itself (autopoll, commands 21 and 34),
  until an answer differs or the VMC has frames to send; a snapshot keeps the autopoll, so a
  System/38 snapshot from an earlier release is refused by its state version. A frame that comes
  with no read out on the line is lost, as on a real line. Two lines on one UDP address are
  refused when the machine's file is read. (#442)
- **A communications line CPF can vary on.** `[communications_line."22"]` declares a line of
  the communications I/O controller (transmit OU 20 to 27, the receive OU eight above). The
  VMC wakes the controller, initializes the line and polls: CPF's `CRTLIND`, `CRTCUD` and
  `CRTDEVD` of a primary SDLC line with another system on it, `VRYLIN` and `VRYCTLU`, run to the
  XID poll, traced frame by frame. No station is on the line yet, so every poll's read ends with
  the idle time-out and CPF reports the control unit as not answering. The controller's state
  is in a snapshot (the System/38 state is version 5; an older snapshot is refused)
  ([The communications lines](docs/s38.md#the-communications-lines)). (#283, @dmjb)
- **The console's Attention indicator and its alarm.** A console write's second control byte
  turns the audible alarm and the Attention indicator on and off (GA21-9800-1 p.22); the console
  read only its keyboard bits, so the indicator never lit and the alarm never sounded. CPF sets
  them: Attention on at an inquiry, the alarm on at a break message. The console now keeps both,
  and Read Buffer's status gives them back. The native protocol's screen record carries both in
  two flag bits, and what an alarm that is on sounds like is the client's: `solstice s38tn` shows
  ATTN and rings the terminal's bell once. The picture a TN5250 client is shown is as it was
  ([The console](docs/s38.md#the-console)). (#244, @dmjb)
- **`PWRDWNSYS` no longer waits for a key on the TERMINATION DISPLAY.** The console held that
  display's read for the operator while CPF's request waited behind it on the console IOM's
  queue, so the console job never ended and the power down's time limit ended the machine in
  0821. The operator's read now gives way, with its device end, when a message sits on that
  queue and the IOM still waits there (`SysImpi::ou_work_behind`). A display with nothing behind
  it keeps its read, and so does SM1's console, whose IOM receives with no key: the
  first form of this change (#146, reverted in #217) ended SM1's reads too and hung Link Load
  after MCR Update deleted communication lines. (#221)
- **The console's own protocol, on the console's port.** A client announcing the terminal type
  `S38-CONSOLE` is served the console's own data stream, not the 24 x 80 TN5250 picture. It gets
  each write with its command/response bytes, each read modified begun and how it ended, and the
  whole 16 x 64 buffer. It answers with read-modified replies and System Request. TN5250 clients
  are served as before, on the same port
  ([The console's own protocol](docs/s38.md#the-consoles-own-protocol)). (#190, @dmjb)
- **`solstice s38tn`, a System/38 console client for the terminal**, as tn5250 is a 5250
  display's. It speaks the console's own protocol (`S38-CONSOLE`) to a machine directory's console
  or a host and port, draws the 16 x 64 screen with a status line, and keys as tn5250 does, with
  Hex as `C-v`. `--log` records both directions with non-display data masked, and `--script` runs
  it without the terminal
  ([The console client](docs/s38.md#the-console-client-solstice-s38tn)). (#190, @dmjb)
- **The System/38's console in the window.** `solstice panel DIR --window`, and the window `boot`
  opens, show a System/38 as its system unit has it: the console's 16 x 64 screen beside the
  operator/service panel, on one face. The screen is a client of the console's own protocol and
  takes the keyboard; the panel's switches, the Auto-IMPL switch, Load and Power On are worked
  with the mouse. A menu
  bar holds what the panel has no control for: force power off, the maintenance mode switch, the
  tape unit, and the diskette drive place by place. The Attention indicator on the screen's
  bezel and the panel's Attention light are lit while the system has a message for the operator,
  and the console's alarm sounds as the Alarm Volume switch is set: off, once, or until the
  system turns it off. Escape does not close this window. The
  desktop is given the window's name, System/38 Console, and an icon of the console: the window
  keeps a desktop entry and the icon's files in the user's data directory
  ([The window](docs/s38.md#the-window)). (#279, @dmjb)
- **`solstice s38tn` shows a non-display field as the console does: blank.** The sign-on's
  password field was shown reversed so it could be seen; it now shows nothing, typed into or not.
  (#279, @dmjb)
- **`solstice-console`, the console's client as a library.** The screen's core, the protocol's
  records, the telnet connection and a session that drives one from the other are a crate of
  their own; `solstice s38tn` and the window are two frontends of it. (#279, @dmjb)
- **A diskette is its ImageDisk file.** The system writes to the `.imd` file you name, in place,
  or by writing the file again whole when a write grows one of its records; a file read-only on
  the host stops the run at its first write (the 72MD has no write protect); whether a file is
  writable is found by opening it so. A writable diskette is locked while it is in the drive, so
  a second run, or a second place in the drive, is refused. Raw images
  (`.img`) are no longer taken. `solstice media mk-blank-diskette FORMAT OUT.imd` makes a blank
  diskette; `mk-s38-aipl-floppy` writes an ImageDisk file. (#200)
- **The drive's state is `storage/diskettes.json`**, each place and its file, replacing the
  `storage/diskettes/<position>-<VOL>.img` names. Places are CPF's: `M1.1`-`M2.10` and
  `S1`-`S3`; one slot of a magazine can be loaded (`--diskette load M2.3 FILE`). A change made
  while the machine runs is kept for the next boot. A machine directory made before this keeps
  no diskettes: load them again. (#200)
- Packs name places (`diskette M1.1 slv1a`), and the runner copies each diskette into the
  machine, so the system never writes the pack's media. (#200)
- The panel's `d` shows the diskette drive: a grid of places, and a file list with a path line
  to type in that opens where the place's diskette is and makes a blank diskette on request. (#200)
- **Eject Diskette at the operator/service panel.** Load with the left rotary switch at 8
  Save/Restore and the right at 0 Normal is the Operator's Guide's Eject Diskette (SC21-7735-03
  p.1-18, p.3-17): the system is reset where it stands, with no shutdown, its main storage
  cleared, and the diskette in the drive station is returned to its place in its magazine or
  its I/O slot. Manual lights and Run goes out; CPU Start does not resume it, and Load at an
  IMPL position starts the system again. The terminal panel's `l` asks first, as it does at an
  IMPL. The setting was refused as not modelled
  ([Eject Diskette](docs/s38.md#eject-diskette)). (#242, @dmjb)
- **Force Pwr Off at the operator/service panel**: Load with the rotary switches at 34 (left 3
  Enable, right 4 Force Pwr Off) removes the system's power where it stands, as the power
  switch's off does. If the machine was started with `plugin`, it returns to standby; if it was
  started with `boot`, the run ends. The terminal panel's `l` asks first. (#243, @dmjb)
- **An operation code the System/38's processor does not implement is an implicit SVL.** An
  unassigned byte, an extender Fig. B-2 leaves blank, an AS/400 addition, SSCA and the AE/CE
  conversions the figure marks are trapped to the SVL whose index is the operation code, with
  byte register E, B1 and B2 loaded as SC21-9037-03 p.6-8 gives (they stopped the run or ran as
  the AS/400's); 00, 40 and FF are the operation exception X'30'. `0D e7` is unassigned on the
  S/38 (DIAG is `6D e7`). (#174, @dmjb)
- **`init --model S38` declares a work station controller and four display stations.** A new
  System/38 has a WSCE at OU 30 and four 3179-2s at unit addresses 00 to 03 (CPF's
  `WSCADR(000000)` to `WSCADR(030000)`), their TN5250 listeners on ports 2324 to 2327 beside the
  console's 2323, so its displays need only CPF's `CRTCUD` and `CRTDEVD`. `init` and `config`
  declare display stations by flag: `--station OU-UU=TYPE-MODEL:PORT` puts a display at unit
  address UU on the controller at OU (and a WSCE at OU where none is declared), `--remove-station
  OU-UU` takes one off, and `--remove-work-station-controller OU` takes a controller out with its
  displays. The QA runner moves the default displays to free ports, as it does the console,
  unless a pack's machine line names them. (#234)
- **The Lamp Test at the operator/service panel**: Load with the rotary switches at 3B (left 3
  Enable, right B Lamp Test) shows every light of the panel lit, with the system's power on or
  off, until a rotary switch is moved to another position. The machine's panel holds the test,
  so the terminal panel, the control port's status and every other client of the wire show the
  same lights. (#245, @dmjb)
- **The System/38's models.** `docs/s38-models.md` describes the fifteen models of the 5381 and
  5382 in their three generations (Original, Kodiak, Gemini): their MCR codes, cycle times and
  control stores, the main storage, disk and DASD strings each was sold with, what MCR Update
  checks and what Link Load takes by model, and why 32 MB is the System/38's limit and how
  `main_store` relates to the control address table. (#295, @dmjb)
- **Present Fault/Search at the operator/service panel**: Load with the rotary switches at 38
  (left 3 Enable, right 8 Present Fault/Search) lights condition indicators 10-15, the pattern the
  Operator's Guide gives for "all faults have been indicated": nothing here records a power
  fault. It works with the system's power on or off, like the Lamp Test, and ends when a rotary
  switch is moved to another position. (#415, @dmjb)
- The 3430 ends a check tape (its mode set) away from load point with device end and a sense
  that finds the drive ready, so the IOM answers "ready, but not at load point" and CPF's tape
  open spaces on from where the reel is. `RSTLIB` with `SEQNBR(*SEARCH)` (the default) now finds
  its library by the file's label; before, every open rewound to the first file, and after
  32,767 tries the restore ended in a function check, MCH1210 in QSRRSFIL. (#219)
- Load with the rotary switches at left 9 (Dump MS), right C, the rotary switch shutdown, is
  refused with its reason in place of "not modelled": the microcode on an installed disk does not
  start the task that acts on it. `#RMINIT` starts `#RMMIBDY`, which brings the machine to an MI
  boundary, only when the halfword at CAT +1AC is X'9000' or more, and an installed system holds
  X'2000', so the SCA's request is taken and never acted on. The likely reason is that the
  function belongs to the 5382 system unit. (#284, @dmjb)
- The System/38 takes snapshots and resumes from them. `solstice snapshot DIR` and
  `boot --snapshot-at` save the machine between two laps. The state covers the processor and
  its OU tasks, every unit on the channel, the console and each work station, and the snapshot
  carries copies of the 62PC and 9332 images. `init --from` then `boot --resume` runs on from the
  step it was taken at. `solstice report DIR` gives the running machine's wait census, and
  `solstice report PACKAGE` a snapshot's. (#224)
- The IMPI translation cache serves the System/38's translator too: a hit is checked against
  the PD entry's SID, PID and valid bit (the tables are latched at IMPL), and a store flushes it
  only when it changes a byte a walk reads -- the hash table, or an entry's SID, PID, valid bit
  or chain link -- so the reference and change bits the translator sets, and the pin count, do
  not; the translation instructions flush it only by such a store. An IPL of an installed CPF
  system takes about 5% less CPU time and hits 98.8% of translated accesses, and on the
  instruction clock leaves the same trace with and without it; in verify mode 1.79 G hits over
  `s38-cpf.pack` walked again with no mismatch and no stale entry. (#232, @dmjb)
- **Twinax printers on the work station controllers.** A `[work_station."OU-UU"]` with
  `device = "5256-1"` (or another twinax printer) and an `output` folder, and no `port`, is a
  printer station: CPF's SNA Character String writes to it are rendered as the AS/400's twinax
  printers' are, one text file per job in the folder and the job's raw SCS beside it, the job
  ending with the printer's LU-LU session or the run ([Printers](docs/s38.md#printers)).
  (#215, @dmjb)
- **A printer's writes are answered.** A write asking for a definite response (X'08' in cmd/resp
  B, as a printer's do) gets a DFC positive response (read type X'03') on the station's next
  read; until it comes the IOM sends the device nothing more, and a print stopped after the
  page set-up. (#215, @dmjb)
- **A printer's session is paced.** Its bind carries the pacing count; the controller answers
  the bind, and each write asking for a pacing response (X'80' in cmd/resp D), with an isolated
  pacing response on the LU's MSCP-LU session (read type X'2A'). Until one comes the IOM sends no
  more than a window of RUs: a listing longer than three writes hung, and one whose window ended
  mid-chain ended with "Session terminated by request of device". The System/38's snapshot
  sections move to version 2, a work station's state saying whether its session is paced, and an
  older System/38 snapshot is refused on resume. (#215, @dmjb)
- **CF3 and CF6 at CPF's Programmer Menu no longer lock a work station.** CPF writes a lone Save
  Screen (`04 02`) before such a display and waits for the image on the station's read; the
  station relayed it to the TN5250 client, which takes it as nothing, so CPF waited for ever with
  the old menu up and the keyboard locked (#223). The station's display now answers the Save Screen
  itself with its own Restore image, as the AS/400's twinax stations do, and the client is sent
  nothing for it and the display's screen for CPF's Restore. (#231, @dmjb)
- **Work station controllers: 5250 display stations over TN5250.** An `s38` machine takes
  `[work_station_controller."OU"]` tables, a WSCE (32 stations) or WSC (20) at transmit OU `OU`,
  and `[work_station."OU-UU"]` tables, each a 5250 display on one at unit address `UU`, served to
  a TN5250 client on its own port, as an AS/400 declares its workstation controller and twinax
  stations. The controllers (the transmit and receive OUs) carry the VMC's native I/O manager's commands --
  the vary-on's start and load, write data, the outstanding read -- and pass the 5250 data
  stream through between CPF and each client; the SCA answers the vary-on's IOC preparation
  ([The work stations](docs/s38.md#the-work-stations)). (#141, @dmjb)
- **A work station switched on or off is reported to CPF.** A TN5250 client connecting is the
  station switched on, its last client leaving the station switched off; while the station's
  LU-LU session is bound the controller reports either as Logical Unit Status (X'0001',
  X'0831'), and CPF gives a station showing its sign-on a fresh one. (#141, @dmjb)
- **Attention and System Request from a work station reach CPF.** A TN5250 client's Attn is
  the controller's SIGNAL (X'0001 0001') on the station's LU-LU session, which runs the job's
  attention program. Its Sys Req opens the station's system request line, as a 5250's and the
  AS/400's twinax stations' does: Enter sends the message keyed there to CPF on the station's
  MSCP-LU session -- nothing keyed, CPF's System Request menu; `3`, its Display Job menu
  ([The work stations](docs/s38.md#the-work-stations)). (#141, @dmjb)
- **A work station controller varies off cleanly.** `VRYCTLU ... STATUS(*OFF)` no longer
  waits about 90 seconds and leaves the system operator a message that the controller has
  partial damage. The controller answers the IOM's request on its own MSCP-PU session with an
  empty reply on the outstanding read, and the vary-off's deactivate (24, ending X'0800'), status
  (0A, eight bytes) and reset (04) are modelled, the reset ending the outstanding read purged
  (X'8000') ([The work stations](docs/s38.md#the-work-stations)). (#216, @dmjb)

### Storage

- **Two more disk unit models: the 6714-050 and the 6719-050.** The 6714 is 17.55 GB
  (0x20B0000 sectors) from V4R3, behind its own type of disk controller; the 6719 is 35.16 GB
  (0x4180000 sectors), twice the largest unit before it, from V5R1, and is declared behind a 6717
  controller as the 6718 is. The table of disk unit models now gives each model's minimum release.
  The machine does not check a unit against the release: which units suit the release is the
  user's choice; only a CISC unit on a RISC machine, or the other way round, is refused
  ([Disk unit models](docs/configuration.md#disk-unit-models)). (#170, @friedkiwi)
- **The tape unit takes AWSTAPE images.** A cartridge named `.aws` is read and written in the
  P/390's container (the one Hercules keeps tapes in: 6-byte chunk headers, a record in one chunk
  or several, no pad byte) and a `.tap` in SIMH's as before; the name decides, and a blank file
  takes the form its name gives. An IPL type D places the licensed internal code from an `.aws`
  install tape as it does from a `.tap`, and `solstice-qa` sends an `.aws` to the tape unit too.
  (#166, @dmjb)

### Platforms

- **On Linux the main store is on huge pages where the host allows them.** A main store of 2 MB
  or more is its own mapping, aligned to 2 MB and advised `MADV_HUGEPAGE`, so a guest's
  scattered accesses take fewer host TLB misses; the host memory it costs is still only the
  pages touched. Where transparent huge pages are off, and on macOS, Windows and AIX, it is
  ordinary memory as before. (#186, @friedkiwi)

### Build

- **A profile-guided build, `scripts/pgo-build.sh`**, opt-in: it trains an instrumented build on
  a type D IPL from the licensed internal code discs it is given and builds the program again with
  the profile. The interpreter runs about 30% faster on V4R4, V4R5 and V5R2, whichever release
  trained it, and the landmark holds the same events at the same steps. The plain
  `cargo build --release` is unchanged
  ([a profile-guided build](docs/running.md#a-profile-guided-build)). (#176, @friedkiwi)
- The CI's tests build in a new `ci` profile, the release's optimisation without fat LTO or debug
  information, and incremental; the command-line check builds in it too. The release profile is
  unchanged. `cargo test --profile ci --workspace` runs the tests locally the same way. (#257)
- The CI's `test` job saves its cache only on `main` and a pull request builds from it, so a pull
  request recompiles about half of what a cold build does; it runs only when the crates, the
  documents or the job change, and a new push to a pull request cancels the run before it. (#257)
- The CI's `test` job ends after 25 minutes: a hung test stopped it only at GitHub's six-hour
  limit, all of it billed. A cold run takes about 12 minutes. (#266)
- The workspace is free of clippy warnings (33 cleared, none of them a change in behaviour), and
  a `clippy` workflow in the CI runs `cargo clippy --workspace --all-targets -- -D warnings`, so a
  pull request that brings a warning fails. The check that the crates build with Rust 1.70 is
  its own workflow, `msrv`, apart from the tests. (#256)
- The release build links with fat link-time optimisation instead of thin: the V4R4, V4R5 and
  V5R2 IPLs from the install disc to the logo run 6 to 8% more instructions a second, and no
  machine event moves. A clean build of the binary takes about twice as long, and its largest
  process 2.2 GB instead of 1.6 GB. (#175, @friedkiwi)

### Fixes

- 5250 display: a byte below hex 40 that is not an order was dropped from a Write To Display
  instead of taking a position, so the rest of the text landed too far left. A job log message
  whose data held such bytes pulled every later line out of its column. The byte is now data at
  the display address, painted as a blank and kept in the buffer. (#260)
- 5250 display: a Write Error Code was read as carrying two control bytes, which it does not, and
  its text was never written. The text now goes on the error line, and an Insert Cursor order in
  it moves the cursor. Seen by a QA pack's own display, which never showed the system's
  error-line message for a rejected key. (#292)
- 5250 display: a Start of Field now writes the field's ending attribute after the field's last
  position, as the station does. An input field followed by nothing kept its underscore to the
  end of the row on a display that draws attributes. (#292)
- 5250 display: a Clear Unit, a Clear Unit Alternate and power-on leave nulls, not blanks. A Save
  Screen image no longer repeats the cleared nulls and writes the blanks the system wrote. (#292)
- 5250 display: a display that loses System Available goes blank. (#292)
- The twinax work station controller took a `04` inside a Write To Display's orders for the
  start of a command: a buffer address in row 4 (`11 04 11`, `11 04 40`, `11 04 50`) moved its
  keyboard-lock model or cleared an operator's pending aid. The controller now takes a
  datastream's commands from the one reader the display decodes with
  (`solstice_devices::datastream`), which takes each order by its own length. (#238, @dmjb)
- The 2723's link stations answer an I or supervisory command, or a DISC, sent to no open
  station with DM (F = P), as IEEE 802.2's disconnected mode does, and ignore a response; before,
  they dropped both. (#152, @friedkiwi)
- 2661 twinax controller: the line device polls a station once for each time the controller's
  code arms the station's poll block, and tells nothing while the code holds it frozen. It
  polled by itself before, and every poll acknowledges the keystroke before it: a poll that
  came before the code had taken a key made the station drop it, so a typed character was
  lost, and the code, told of a key that was no longer there, ended in its kernel's assert.
  Typing through a word wrap in OfficeVision/400's editor lost letters this way, and windowing
  a wide document back to the left ended the session or stopped the display. (#296)
- The CISC machine no longer offers a `6713-030`: the V3R2 licensed internal code install halts
  on it as the load source (B63D6160), and until that is understood the unit is withheld in
  every position. `init --model A02|F02 --disk-unit 1=6713-030` is refused with the units the
  machine models. (#135, @friedkiwi)
- CISC: a request whose command block the system sends out of line (`0x2800`, a real address)
  stopped the run with "no REQUEST (0x3000) descriptor in the RRCB", for example an FTP `RETR`
  of more than about 64 KB from a V3R2 system on the 2617; the CISC bus read only the in-line
  form. It now reads the block at the address its descriptor names. (#182, @friedkiwi)
- A TN5250 client of the console now shows every status screen the system writes, as it comes:
  the console sent at most two a second and dropped the rest, so a manual IPL's "Running IPL
  Step" screens, written within a fraction of a second, mostly never reached the client. A
  status screen's read is no longer sent to the client, and the screen sent to a client that
  attaches or at a BIND keeps the keyboard locked while it is locked, so the client's keyboard no
  longer unlocks while the system is still working. A Clear Unit now locks the controller's
  keyboard model, as SA21-9247-06 2-9 says. (#353)
- A session that ends while the system runs (an UNBIND, a DACTLU, a station down) now clears the
  display and the client's screen and locks the keyboard, as IBM's controller code clears its
  station, in place of the "System not available" prompt over a blank screen: V1R1's
  "Installing data base files" status line now stands alone on a blank screen, as on a real
  station. The prompt shows before the first BIND and while the system is powered off. (#353)
- CISC: the bus keeps the earliest look its units ask for. A later ask replaced an earlier one,
  so the unit that asked last decided for all: a card on its own code that asked to be looked at
  in 20 ms pushed back another's look asked for 100 us. A look's time, once a wait has set it,
  no longer moves on when the wait is woken by a timer under the host's clock. (#361)
- The debugger's checkpoints of two machines sharing one `[debug] checkpoints` directory, their
  sessions begun in the same second, went to one run directory: the second machine's save
  replaced the first's package of the same name, and its failed overlays removed the first
  run's directory, packages and live overlay layers with it. Each run's directory is made new
  now (`<session>-2`, ... when the name is taken), and a failed first save removes only what it
  made. (#147, @friedkiwi)
- `solstice config --disk-unit` and `init --blank-image` refused every disk unit of a CISC machine
  (`6103-030`, `6607-030`, ...), looking it up among the RISC units only; they now make the CISC
  unit's image, as `init` does. A type named alone (`--disk-unit 2=6103`) is model 030 on a CISC
  machine. `solstice info` named no unit for a 6103-030 or 6104-030 image and read a CISC unit
  as a RISC one; it now names the unit from both machines' tables and reads a CISC unit's DASD
  unit descriptor. (#263, @friedkiwi)
- **The CISC console takes Sys Req and Attn.** A TN5250 client sends the two keys as
  header-only records, and the CISC machine's console dropped them: Sys Req did nothing, so a
  display station pass-through session could not be left by the System Request menu. They now
  reach the workstation function's controller as on the RISC machines: Sys Req opens the
  system request line (Enter brings the System Request menu), Attn sends the host its Signal. (#337)
- CISC: the IPL parameters did not say the IPL's type. Byte +16 of the block (service
  processor storage 0x0A96: 0 A, 1 B, 2 C, 3 D) was left 0, so every IPL said A there whatever
  side it loaded. OS/400 V1R1 reads that byte and writes it back as the next IPL's type: a
  system IPLed from the B side told the service processor "A", and its next restart
  (`PWRDWNSYS RESTART(*YES)`) came from the A side. The hand-over now writes the type of the
  IPL, from the disk and from the install tape, and a directed re-IPL's staged block gets it
  too. (#345, @dmjb)
- CISC: a re-IPL the system asks the service processor for with no parameters staged (a
  programmed IPL, message 0x4E) wrote the IML's service processor fields over the kept storage
  and left the hand-over's card type 2642 at IPL parameters +20, where the boot puts the MFIOP's
  own. On a machine whose MFIOP is another card (the D02's 9146, the F04's 9143) the next IPL
  saw a different load-source IOP than the boot did. The re-IPL now sets the MFIOP's own type
  as the boot does. (#331, @dmjb)
- On a CISC D02 or F04 every multi-word SRC showed as zeros: the licensed internal code's bus
  manager kernel takes the SRC words' address (and the IPL request area's, among others) from a
  directory of the service processor's storage at SP 0x0AC0 when the load-source IOP is an MFIOP
  of the 9143-9146, 2615 or 915x/917x family, and the directory was never filled, so the words
  went to SP 0x0000. The service processor now publishes the directory for those card types
  (`SP_AREA_DIRECTORY`, `sp_area_directory`) with the kernel's own table values; a 2642 (the A02
  and F02) keeps its fixed map, which the kernel never asks about. The D02 install packs now key
  their first step on the utility's own A6xx6001. (#197)
- CISC D02: the IPL the V2R1 licensed internal code install asks for no longer check-stops (TI
  with R1 = FFFF in VMCIR, SRC C6004003). The same empty directory sent the IPL parameters the
  system stages for that IPL to SP 0x0000 with length 0, so the directed IPL took an all-zero
  block; they now arrive at SP 0x0E00. `v2r1-install-d02.pack` follows that IPL to "IPL or
  Install the System" in the same run. (#308)
- A TN5250 client that stayed connected and stopped reading held the machine: once its
  connection was full, the next panel's send waited on it without end, on the run's thread and
  under the lock every other sender of the console link waits for, so the machine stopped and
  no longer answered an interrupt. Only the native console clients had a send time-out. Every
  client has it now (2 s): a client whose send fails or times out is let go, the other clients
  go on receiving, and the link counts it gone. (#405, @dmjb)
- The debugger read the PowerPC AS clock's registers as 0: the time base (`spr268`, `spr269`, GDB's
  `tbl`), the decrementer, the time of day and the interval timer are the clock's, never stored in
  a cell, and a register read now takes them from the clock as `mfspr` does, without counting the
  read as the guest's. A breakpoint condition on `spr268` can now test the guest's time.
  (#179, @friedkiwi)
- `solstice dis --address` refused the kernel's effective addresses (`0xffffffff...`), saying it
  takes a number: `--offset`, `--count` and `--address` were read as signed. They take the whole
  unsigned 64 bits now, and still no negative number. (#180, @friedkiwi)
- A screen written with no Insert Cursor order leaves the display's cursor at the first input
  field that is not bypass, as a 5250 station puts it (SA21-9247-06 2-40), or at row 1, column 1
  when it has none. The cursor stayed at row 1, column 1, so a TN5250 client that joined the
  console after Sign On was written was sent the cursor there and could not key into the panel. (#342)
- A 9402 B10 with a second disk unit stopped when OS/400 V1R1 added it to the system ASP: the
  storage IOA did not decode Format with the `0x20` modifier (`0x0520`). It is now answered as a
  Format. (#426)
- Under the hardware environment every wait the licensed internal code timed before measuring
  the time base ran three times long on V5R1 and later: the processor area held no time-base
  period, so the system took its built-in one, a third of the 51.2 MHz time base's. The service
  processor now leaves the processor's cycle time and time-base period in processor area 0, from
  the declared `[clock] rate`. On V5R2 a type A IPL reaches C6004300 in about a minute instead of
  three, and a type D IPL's load-source searches take their 10-second rounds.
  (#172, @friedkiwi)
- IMPI: `83 eB` checked whether B(r)'s page was in main store (exception 4E) before it
  translated its own storage operand. With the operand's page out as well, the program got 4E
  where the processor, which latches the storage operand before the instruction runs, gives the
  address translation exception that brings the page in. V3R2's segment-header fix-up stores the
  pointer into the header page it names, and its 4E handler builds a low segment's halfword from
  a work area it does not set on that path: what it stored was what the last user of the
  call/return element the available-CRE queue handed out had left there. A change in task timing
  could make that 0001, the fix-up then marked the object damaged, and the operating system
  install at 16 MB of main store check-stopped (CPF4221, B9003460). The operand is now
  translated first. (#239, @friedkiwi)
- IMPI: on the AS/400, an `AHI` whose sum overflowed set CC 3, where `AH`, `AHR` and `AHRI` set
  the sign the exact sum would have had. `AHI` now sets that sign too, as SC21-9037 says and as
  the processor's microcode shows: its handler is the same one halfword-add word in the
  arithmetic condition-code mode as `AH`'s. (#213, @dmjb)
- A task waiting in a synchronous bus operation (`0D r,8`) was taken off the prime TDQ and put
  back at the operation's end, behind the licensed internal code's back: a DQTDE meanwhile found
  nothing, and the code later resumed the task a second time, a machine check ("TDE ... already
  on queue"), as V3R2's `ENDTCP` over the 2617 met. The task now stays on the TDQ, passed over by
  the dispatcher, and the end leaves it where the code put it. The CISC state sections move to
  version 8; a version-7 snapshot is refused on resume. (#203, @friedkiwi)
- A plain terminal (a System/38 or twinax display served to telnet) is drawn afresh when its
  window is resized: the terminal's new size (telnet NAWS) was taken and the screen left as the
  old size had it. (#379)
- Printers: a job is one spooled file, and the system sends a spooled file as one SNA chain, so
  a job now starts and ends with its chain. Jobs were split at a Set command (`2B D2 xx 48`)
  that the system sends before a spooled file only for some printers: OS/400 V1R1 sends none to
  a 5225, and all its spooled files went into one text file. The chain is the same on every
  release measured (V1R1 to V3R2) and on both printer types, and the code matching the two
  forms of that Set command is gone. A job's files are now complete when its chain ends, not
  when the next job begins. The System/38's printer, which has no SNA chains, keeps one job per
  printer session. (#349)
- macOS: `init --model S38` was refused: the host's default shared-NAT `[lan]` was
  declared for the System/38, which has no LAN card, and `--remove-ethernet` found none to
  remove. The System/38 is left out of the default as the CISC machines are. (#181, @friedkiwi)
- Hardware environment: every V5R2 IPL stood a minute -- type A before C6004300, type D between
  the two C500E201. The system's IPL of the service processor's unit ends with a type 0x57
  message to unit 1, which its sender finishes on the message's completion; the bus also
  answered it with a CE acknowledgement that nothing waited for, and V5R2's service-processor
  router holds such an acknowledgement 60 s for a claimant before it drops it, every other
  service-processor message waiting behind it (earlier releases drop it at once). The bus now
  takes the message with its completion alone. (#173, @friedkiwi)
- CISC: the twinax workstation controller on its own code (the 2661, a B10's 6140) runs on a
  clock of its own in the machine's time, as the 2617 does: 2,000,000 instructions a second and
  a timer tick every 50 ms (100,000 of its instructions), the system processor busy or waiting;
  the board's line device polls the stations on its own, a pass every millisecond of the card's
  time, not at the code's timer tick, so typing keeps up with the screen. It was paced by
  the system processor's steps, so its speed and its timer followed how busy the system was. A
  message from the system now reaches the card's code no earlier than it was sent; one that
  found the mailbox's three inbound slots full was dropped, and now waits for a free slot. (#361)
- CISC: a display on a twinax controller that runs its own code has its terminal from the time
  the machine is plugged in. The terminals were started at the IPL, so a machine standing by
  (`plugin`, `pluginpanel`) refused the connection until the power-on; a display has power of
  its own, and a terminal connected before the power-on shows one the controller has not yet
  polled. (#379)
- CISC: a held key on a twinax display's plain terminal stops when it is let go. A host
  repeats a held key faster than the controller polls, and the keys queued behind the display's
  four-key buffer went on echoing. The fifth and later repeats of a held key are now lost while
  the display's four keys wait, as a display loses a key on overrun; a key typed two or three
  times in a row, a paste and a key-bar click are always taken. (#379)
- Printer: on OS/400 V2R1 every spooled file a writer printed went into one text file
  (`000001.txt`), with one `started` in the operator log and no `ended`. The printer took a chain
  as a new job only when it began with the start-of-job Set command `2B D2 0A 48`; V2R1 opens
  each spooled file with the same command in its shorter form, `2B D2 07 48 00 00 00 00 FE`. The
  printer now takes either form as the start of a job, and the page set-up chain V2R1 sends
  before it, when the set-up changes, goes with the new job. (#271)
- V3R6 no longer logs B6006910 for every empty card position on the bus at each IPL, which reached
  QSYSOPR as 12 CPI8890 "Failure during an operation with I/O processor" messages. A direct
  select to an empty position now completes suppressed (status `0x80`) and the bus follows it
  with a bus time-out: the time-out bit in the bus status register and an interrupt on source
  `0xb`. The system's recovery takes the position as no card. The bus status register's AND and
  OR ports now change what its read answers, and the bus status word and the stuck-fault test
  register, which the recovery reads, answer valid and 0. V4R5 and V5R1 walk their cards as
  before. (#222)
- The optical drive took the system's eject (`0x5a02`) without reporting it, and stopped the run
  on its load (`0x5a01`). An eject now leaves the disc on the tray, a load takes it back in,
  and the I/O processor reports each with a Resource Alter, as it reports an operator's change.
  V4R4's `STRM36 IPLTYPE(*T1)` from the SSP disc had stayed in "Starting", the system's eject
  timing out and filling the licensed internal code log with optical entries; it now reads the
  disc and the M36 starts. (#185, @dmjb)
- OS/400 V1 on the IMPI processor: a signed result that overflows is now the binary overflow
  exception when the task's exception mask allows it, as on the System/38. The installer adds a
  word into a halfword and expects the size exception when the sum does not fit; without it the
  low halfword was used as a page count and the install grew a space to the 16 MB limit. (#361)
- MFIOP: a request message in main store's last page whose length runs past the page could not
  be read, and the run stopped. Its first piece now ends with the page and its continuation
  descriptor carries the rest. OS/400 V1's storage manager builds a 64-sector write so at the
  top of a 16 MB machine during the operating system's install. (#361)
- OS/400 V1 on the IMPI processor: a dequeue that takes a queue's last message now leaves zeros
  in the queue's first-message address, as V1's licensed internal code expects. It followed the
  stale address into a destroyed segment and marked an APPC device and controller damaged at the
  end of a conversation. (#419)
- OS/400 V1: the send of a monitored message to a queue is suspended for the processor, as on the
  System/38. Without it a page pin count underflowed when Work with Network Files and Receive
  Network File read a queue's messages. (#419)
- The IMPI stop dump prints a base register below X'20' without overflowing its storage rows'
  addresses. (#419)
- **The front panel's IDLE and processor meters on a CISC machine.** IDLE is a lamp, lit while
  the processor is in its wait state (on the RISC machines, while the time base moved for an
  idle request since the last sample), not a count of ticks. The processor meter shows the
  instructions executed; it read the processor's steps, which also count the time a wait
  passes, so an idle machine showed a million instructions a second. The title names a console
  that is a display on a twinax controller running its own code:
  "console (telnet) ADDRESS:PORT". (#379)
- The MACHINE panel's CONSOLE row names the console of a twinax controller on its own code
  `telnet`, as the title does; it said `tn5250`. A drive's load prompt opens with the path the
  drive last held when the drive is empty (ejected, or unloaded by the system), where it opened
  empty. The plain terminal's key bar has a Help key. (#379)
- **Meridian no longer offers a 7-frame station a window of 127.** The converter told its machine
  the LAN station takes 127 frames unacknowledged (XID3 byte 27), which a line set modulo 8 may
  refuse: CPF R8 answers "XID response with invalid data" to X'7F'. When the machine's own
  identification says it takes 7 or fewer, the station's is now capped at 7. (#442)
- System/38: the console left its keyboard open after the system cancelled a read. A TN5250
  client (or a QA pack) that sent a command in the moment between the cancelled read and the
  next one had its key kept and its field dropped: CPF's next read ended with a bare Enter, and
  the command was never run. Seen at Command Entry when QSYSOPR break messages arrive just as a
  command is entered. A completed Cancel now locks the keyboard, as GA21-9331 says it does, and a
  locked keyboard takes no key: the client is shown the console again, locked, and its key is
  noted as not taken. A key taken with the keyboard unlocked and no read out ends the next Read
  Modified at once, and a keyboard unlock by another command loses it. (#274)
- System/38: a library saved to diskette with its data compressed (CPF's save/restore on the
  72MD) would not restore: `RSTLIB` ended with CPF5174 on the first compressed object. The IMPI
  CVTSC instruction, in string processing, examined the next string control byte when the
  receiver was already full and took the sector's X'00' padding for a count of zero (a conversion
  exception); it now ends with the receiver-overrun condition code when the receiver's end is
  reached, as SC21-9037 describes (p.10-157), and the padding is never read as an SCB. The tie
  (receiver full and source exhausted together) stays source-exhausted. (#163, @dmjb)
- System/38: an OU task returned an ORE to its I/O manager by the V=R alias of the ORE's frame
  when the ORE's page had moved to another frame while a FOB was pending (main storage paging
  under load: a long listing to a twinax printer while a twinax display signs on). The I/O
  manager then sent the ORE again by that alias, and once the page moved on the OU task ran
  whatever the frame held as an operation block: the run stopped with "OB ... has type C5: an
  operation program error", and CPF, ended there, could not start again. The ORE now goes back
  by the address the task holds it by, as a SENDM names its message. (#275)
- System/38: the console's read gave way to CPF's work (a break message, an inquiry sent to
  QSYSOPR) only while the console IOM's queue stayed in the frame it was in when the read went
  out. Once that page moved under main storage paging, an inquiry raised from another work station
  waited until the operator pressed a key at the console. The queue is now found where it is
  when the console looks. (#275)
- System/38: a primary-directory entry freed above 16 MB (RPDE, EPDE's reuse) named a frame
  16 MB lower. The freed entry holds its frame's own V=R address, and from frame X'8000' on
  the index carries into the segment identifier, which becomes 0000 02xx; the carry was ORed
  into the 01 and lost. A machine whose primary directory covers more than 16 MB stopped
  with every task waiting once CPF started; with 16 MB or less nothing changes. (#285, @dmjb)
- A System/38 snapshot carries a 9335's actuators (`storage/9335-C0.img`, `9335-C1.img`), as it
  does a 9332's: before, it left them out and the package's machine could not resume. (#280, @dmjb)
- A copy with no self-description (V3R6's, on the install disc and on the load source) is held to
  its load table on every IPL type. (#209)
- 5250 display: the image a display gives for a Save Screen, and the repaint a TN5250 client is
  sent, left out the screen's Start of Header. After System Request the restored screen had no
  command-key mask, so a function key the program had set to return no data (F3 to leave, say)
  sent the fields instead, and a mandatory-entry field then refused it. The image now writes the
  last header in force after its Write To Display. (#423, @dmjb)
- IMPI under the host clock: the time the wait state carries for a disk access no longer piles up
  for good. The carried waits hold the machine's time at most one second ahead of the host's,
  and the host pays the lead back at half its own pace, so the time of day the system shows and
  writes to the battery clock stays with the host's instead of gaining minutes over a
  disk-bound command and more with every IPL. (#431, @dmjb; issue #407)
- A qcow2 image a host crash or power loss left with a clean header over refcounts that never
  reached the disk is no longer opened to write as it stands, which could give a cluster in use
  out again or cut it off the end of the file. An open to write checks the counts and COPIED
  flags against the tables, and refuses an image that counts a cluster short (or flags a shared
  one as its own) with the choices a dirty image gets; `solstice dasd repair` makes it whole,
  and a debugger overlay is repaired as it opens. A sync that finds the dirty bit set puts the
  counts on the disk before it clears the bit. (#416, @dmjb; issue #381)

### Testing

- `qa/packs/v1r1-b10-install.pack`: a 9404 B10 on its own code installs OS/400 V1R1 from blank
  disks through the 6140's console, signs on, IPLs the installed disk and prints a listing on the
  cable's printer. It needs the V1R1 distribution tape only, and the `ipl` workflow runs it. (#432)
- A pack names a file `solstice init` leaves in the machine, `media NAME = in machine "PATH"`,
  and loads it with `media load NAME`: the B10's stand-in model-unique tape, which every B10 pack
  now loads. (#432)
- `solstice-qa run --isolate` and `soak` with a URL as the media root no longer try to fetch a
  medium the runner builds. (#432)
- The postmortem test (`a_fatal_stop_is_held_for_a_postmortem`) reads the debugger's pause count
  before the machine runs. Read in its client thread, it could already count the fatal stop when
  the machine reached it first, and the client waited for a later pause while the machine stood
  held for it: the test hung, and with it the CI's test job, until GitHub ended the job at six
  hours. (#265)
- A pack's `chassis TABLE KEY = VALUE` keys are set on the disk a phase starts `from` (a kept
  disk of the run, or one `--from DIR` holds) as on a fresh machine: `solstice-qa` dropped them
  there, so a pack declaring `[debug]` or `machine environment` got the disk's declaration
  unchanged. (#368)
- `solstice-qa`: `end exit GUEST` is the system powering the machine off, and nothing else. The
  runner went by the exit status alone, and every guest stop has the same one: a phase whose
  power-down ended in a machine check passed as a power-off. The runner now reads the run's
  STOP record from its events: under `end exit GUEST` a machine check, a program check, a
  termination or a halt fails the phase as STOPPED, the stop's text in the failure.
  `end exit CLASS "TEXT"` names another stop by its text; the System/38 packs, which end in
  their check stop before CPF is installed, say `end exit GUEST "GUEST TERMINATED"`. Each
  phase's stop, in its own words, is in `summary.json` (`stop`) and `report.html`. (#356)
- The FTP soak's host server marks the guest's QUIT before it replies 221, not after:
  `ftp::tests::the_server_sends_its_file_and_judges_what_is_put` read the mark as soon as it had
  the reply and failed now and then on a busy runner. (#363)
- The System/38 diskette's access test sets a file's and a directory's permission bits through
  `solstice_host::fs::set_mode`, not the standard library's Unix module, so the host-boundary
  test passes again; on a host that keeps no permission bits it checks the writable file and
  the missing one. (#247, @dmjb)
- `qa/packs/v3r2-2617-ftp.pack`: an FTP soak over the CISC machine's 2617, a binary file sent
  and fetched in both directions with the guest as FTP server and as FTP client, each copy
  compared byte for byte with the host's. `qa/host/v3r2-2617-ftp.sh` runs it with its host side
  (`solstice-ftp-soak`, a new program of `solstice-qa`) in a network namespace of its own, on the
  wall clock or the instruction clock, and reports throughput, pauses and the host's TCP counters. (#255)
- `solstice-qa` types at the displays of a twinax controller that runs its own code, which are
  plain terminals: the console of such a machine is its display 2.0.0, a pack names more
  displays (`display NAME C.P.A`) and gives each a part of a phase (`with NAME`), done by an
  operator of its own beside the console's (`await NAME` waits for a display's part), and `expect same "PATH" "PATH"` compares two of the
  machine's files.  `qa/packs/v1r1-b10-6140-load.pack` loads a B10's 6140 with four displays
  and three printers at once. (#408)
- The V3R2 packs (`v3r2-install-a02`, `v3r2-install-f02`, `v3r2-licpgm-a02`, `v3r2-licpgm-f02`)
  install from the V3R2 master tape, `V3R2-2924/os400_v3r2master.tap` under `--media`: one volume
  holding the licensed internal code, the operating system and the licensed programs, in place of
  the install tape and the second volume, which the shared media root does not carry. A pack fails
  at once if the install asks for a next volume. The data-gated V3R2 tests
  (`SOLSTICE_V3R2_TAP`) pin the master tape's steps. (#208, @friedkiwi)
- The System/38 pack's phase 12 saves a library to a diskette with its data compressed
  (`SAVLIB ... DTACPR(*YES)`) and restores it, from the installed CPF: a blank diskette the
  runner makes initialized by `INZDKT`, a library of a few objects created in the run, `DSPDKT`
  with an expectation that the volume's data is compressed, `DLTLIB`, `RSTLIB` and the restored
  objects displayed.  It pins the processor's CVTCS and CVTSC on CPF's own save and restore
  ([testing](docs/testing.md)). (#164, @dmjb)
- `qa/packs/s38-cpf-restore.pack` restores what the CPF install leaves on the distribution tape
  (the user profiles, QUSRSYS, QGDDM and QHLPSYS) from the installed system `s38-cpf.pack` keeps,
  displays the libraries after an IPL, and restores QGDDM by its label. (#219)
- **The 3410's writes are tested end to end.** `s38-cpf-3410.pack` phase 9 saves a library to the
  3410 on a blank reel the runner makes (`media save = built blank tap`), deletes it and restores
  it from the reel. The 3430's blank-reel unit test runs again: its EBCDIC label helper overflowed
  a byte at the first letter or digit. (#149, @dmjb)
- **`expect file "PATH" MATCHER`** checks a file of the machine's, by its path in the machine's
  directory: a printer's job file, its lines read as a screen's rows. (#215, @dmjb)
- **`s38-cpf` phase 18 prints to a twinax printer**: the controller and a 5256 declared, their
  descriptions made, `DSPLIB LIB(QSYS) OUTPUT(*LIST)` printed straight to the device, and the
  job file checked to the listing's last line. (#215, @dmjb)
- The System/38 pack's phase 10 exercises the tape unit on AWSTAPE reels: DSPTAP and CPYF off a
  composed reel of text records, INZTAP, SAVLIB and RSTLIB on a blank one. The runner composes
  both (`media NAME = built text-tape aws|tap`, `media NAME = built blank aws|tap`), and
  `solstice media mk-text-tape OUT` writes the same reel by hand. (#166, @dmjb)
- `qa/packs/v2r1-install-b10.pack` and `qa/packs/v2r3-install-b10.pack`: OS/400 V2R1 and V2R3
  installed on the own-code B10 from blank disks to the Main Menu, ending in the power-off. (#430)
- The QA runner copies a System/38's diskettes where `solstice media` takes them back: a
  magazine's into `storage/diskettes/M1/` (`M2/`), each named for its slot (`03-SLV1C.imd`), an I/O
  slot's into `storage/diskettes/S1/`-`S3/`, so a kept machine's magazine loads again with
  `solstice media DIR --diskette load M1 KEPT/storage/diskettes/M1`. Before, every copy went into
  one directory named for its place (`M1.3-SLV1C.imd`), which `solstice media` read as one
  magazine in the wrong order. A phase's `diskette` line takes a whole magazine too
  (`diskette M1 MEDIUM`), by `solstice media --diskette load`'s own rules: a directory of
  diskettes on the host, checked before the run (a medium named by URL is one file). A copy is
  named `.imd` whatever its source's case, an ejected place's copies are removed in a step as in
  a phase, and copies an earlier runner left in the old layout go with their places. (#406)

### Contributors

Thank you to @dmjb, @friedkiwi, @peclark1, @racingmars and @stlalpha.

## v0.5.0 (2026-11-06)

### Highlights

- **A second processor: IMPI, the CISC AS/400's.** `solstice-cpu-impi` decodes, disassembles and
  runs the IMPI instruction set and the system processor around it: the task dispatcher and
  queues, the supervisor linkage, address translation, the timers and the machine-check facility.
  It implements the same `Processor` trait as the PowerPC AS processor.
  ([The IMPI machine](docs/impi.md)). (#122)
- **OS/400 V3R2 installs on an emulated 9402 A02**, from a blank disk unit to the Main Menu,
  licensed programs included: `init --model A02`, then panel function 24 and the install tape.
  The F02 runs it too. (#125)
- **OS/400 V2 runs on the 9402 D02 and F04**: V2R1 and V2R3 install a blank D02 from a
  distribution tape and write one with GO LICPGM. See [OS/400 V2](#os400-v2) below. (#177)
- **solstice runs a System/38.** The IMPI processor's System/38 mode with the machine around it:
  the channel and its units, the IMPL from the rotary switches, SM1 from the Service Library
  diskettes, the VMC from the 62PC drives, and CPF installed from its distribution tape to the
  COMMAND ENTRY DISPLAY. CPF's own SAVSYS writes a tape and a set of diskettes that install CPF
  again. ([The System/38 machine](docs/s38.md)). (#129-#134, #183, #187, #189)
- **DASD images can be qcow2, and new ones are.** The format is read from a file's first bytes, so
  raw images keep working, and `qemu-img convert` turns one into the other. A blank cluster costs
  the host nothing, and one a write leaves blank is released. A snapshot keeps each qcow2 disk in
  its image's own snapshot table (`init --from` writes it as the unit's own image in the new
  machine), all disks or none; `[snapshots] keep = N` (oldest by the instant taken, which a change
  of the clocks does not reorder) and `snapshot DIR --delete NAME` (a snapshot package or table
  entry, nothing else) remove old packages with the disks the tables keep for them, and `info` says what the snapshots pin and
  warns of table entries no package in the machine keeps (nothing drops them unasked). The
  debugger's checkpoints are snapshots in one qcow2 overlay per unit; the debugger says how many
  layers no checkpoint package it can see names any more, and leaves removing them to the user
  ([Layers no package names](docs/debugger.md#layers-no-package-names)). An image
  left mid-update (its dirty bit set) is read but refused to write, naming the choices it leaves,
  `solstice dasd repair IMAGE` among them. Compressed images are
  detected and refused for now ([the DASD image's file](docs/configuration.md#the-dasd-images-file)).
  (#136, @friedkiwi)
- **Every call into the host's operating system goes through one crate**, `solstice-host`, and
  nowhere else: the C library, system calls, device files, `/proc`, host tools, the terminal and
  console, sockets, and the LAN port's wire. The host is a family chosen at build time -- Linux,
  macOS, AIX (with IBM i's PASE as a variant it tells apart at runtime), Windows -- with the CPU
  as a second axis on Linux. An unknown host is a build error, not another family's numbers, and
  `crates/solstice-host/tests/boundary.rs` fails the build if a host call appears outside the
  crate. (#127, @friedkiwi)
- **Windows and IBM i run the machine** (AIX builds, but has not been run). Windows' LAN port is a TAP-Windows6 adapter
  ([the LAN port on Windows](docs/windows-networking.md)); a host with no network backend boots
  with the port declared and unwired, and says so. (#127, @friedkiwi)

### Releases and models

- `init --model A02` and `--model F02` declare a CISC AS/400: one MFIOP card with its disk unit,
  tape unit and twinax workstations, a console on TCP port 2323. The packs
  `v3r2-install-a02` and `v3r2-licpgm-a02` install V3R2 and its licensed programs unattended.
  `solstice-machine-impi` holds the machine; the shared crates gain the CISC bus transport, disk
  and tape answers, service-processor functions and media readers. (#125)
- `init --model S38` declares a System/38: 8 MB, two 62PC drives, the 72MD diskette magazine
  drive and the 3430 tape. `solstice plugin` stands it by, with the rotary switches and Load on
  the operator/service panel. Diskettes and magazines load and unload while it runs or stands
  still (`media DIR --diskette`), ImageDisk `.imd` files converted on the way. `media
  s38-install` builds the installation diskette from the distribution tape. The pack `s38-cpf`
  takes two unformatted drives to CPF's sign-on. (#130-#134)

### Processor

- The IMPI processor (`solstice-cpu-impi`): the decoder and disassembler, every instruction family,
  and its state as one value for snapshots. (#122)
- The IMPI processor's System/38 mode (`Arch::S38`): the V=R form, address translation, the hold,
  queue and linkage objects and the I/O of the System/38. Nothing changes on the AS/400. (#129)
- IMPI fixes shared by the machines: SETIT with a negative interval turns interval timer 2 off;
  SETTOD under the host clock moves the epoch from the reference time; AHSPOI, AHSPO and AFSPO
  (add space pointer offset); tape images without the pad byte. (#128)
- IMPI `80 eA` (LCCB): the condition code into a byte register. V3R2's STRTCP no longer stops at
  it. (#139, @friedkiwi)
- The PowerPC AS crates are named by their architecture: `solstice-cpu` is `solstice-cpu-ppcas`,
  `solstice-powerpc-machine` is `solstice-machine-ppcas`. (#121)

### Debugger and tools

- `solstice report PACKAGE COMMAND`: the CISC debugger's inspect commands (`i`, `bt`, `x`, `dis`,
  `tde`, `tasks`, `pd`, ...) over a snapshot, with no machine running; a command that would run or
  change the machine is refused ([the debugger](docs/debugger.md)). (#126)

### OS/400 V2

- **OS/400 V2 runs on the IMPI machine**, with two new models, the 9402 D02 and F04
  ([The 9402 D02 and F04](docs/impi.md#the-9402-d02-and-f04)). V2R1 installs a blank D02 from a
  V2R1 distribution tape, writes a distribution tape with GO LICPGM and installs a blank D02 from
  it; V2R2's licensed internal code installs from its tapes; V2R3 runs on a D02 (and on the F04),
  writes a distribution tape with GO LICPGM on a 6343 and installs a blank D02 from it. The media
  are yours; the QA packs `v2r1-install-d02`, `v2r1-distribution-tape`,
  `v2r3-distribution-tape` and `v2r3-install-d02` name them. `init --model D02` and `--model F04`
  name a V2 tape as the one their first boot installs from.
- The MFIOP holds one disk unit or several (`[disk_unit.N]`, one the load source), and the 6103-030
  and 6104-030 join its disk types. `[tape] type` takes the 6335, 6341 and 6343 on any model; the
  6343 reports *QIC1000. The workstation function's type is the model's (the D02's 2638).
- The machine reads the load source's licensed internal code level and declares V2R1's and V2R2's
  hold layout and 10-byte FRAT entries before the first instruction. V2R1's one-load nucleus IPLs.
- Processor contracts V2 depends on, each holding for every release: LVTNU on an untagged
  quadword loads the null address; `83 eA` raises 4C without the handler's mark; `83 eB` on the
  null segment; EPDE answers pinned and IPDE leaves a pinned entry alone; an exception SVL waits
  for a CRE on the ACQ; the monitored-CRE exception on the AS/400; a synchronous IPCF request's
  task waits in the instruction; a test-only GHRF conflict loads B1 with the conflicting record,
  which makes the V3R2 licensed-program install complete 70 of 70; `EE 02` trace hooks
  7FFF/FFFF.
- The 5250 display answers Read Immediate itself. The storage IOP compresses and expands tape
  blocks on modifier 0x40. The CISC state sections move to version 6; a version-5 snapshot is
  refused on resume.
- QA packs for the F02: `v3r2-install-f02` and `v3r2-licpgm-f02`.

### System/38

- **The console's System Request read ends after 2 s of the guest's time, not the host's.** Under
  `[clock] source = "instructions"` the wait state carries the time of day far ahead of the wall,
  so the device end the read waited for came after the VMC's own FOB time-out had taken the read,
  logged an error and ended an IPL from disk with 0821; the IPL now reaches CPF's sign-on under
  either clock. A channel's devices read the time of day through `ChannelIo::tod`. (#142)
- The front panel shows a System/38's diskette drive: a DISKETTE row for each magazine and I/O
  slot (M1, M2, S1-S3) with the position and volume of each diskette it holds, and a lone
  diskette's image file; it follows every change.  The control port's `status` gives them as
  `diskettes`.  A machine with no optical drive -- the System/38 and the CISC machines -- no
  longer shows an OPTICAL row or meter. (#188)

### Platforms

- Where hosts differ the API says so rather than pretending they do not: whether the file system
  keeps holes, whether a lock excludes within the process, whether an open file can be removed, a
  file's identity, a shared library's versioned name, a host tool's absence and how to get it.
  (#127, @friedkiwi)
- `sessions/current` is a link on Unix and, on Windows, a file naming the session, as git's
  `HEAD` names a branch: a link there needs a right a user mostly lacks. `solstice session DIR`
  prints the current session's directory on any host. (#127, @friedkiwi)
- DASD images and copy-on-write layers are marked sparse before they are lengthened, so NTFS
  keeps their holes: a new 6607-050 image takes 64 KiB on Windows. (#127, @friedkiwi)
- A problem package's manifest names the host's platform (`host.platform`). (#127, @friedkiwi)
- `[lan] tap` takes a name by the host's rule: Linux's kernel rule as before, a Windows
  adapter's name on Windows. (#127, @friedkiwi)
- **macOS, AIX and IBM i: the panel is the terminal's alone.** No window toolkit is used there: `solstice panel DIR --window` and `--png` are refused with a line that names
  `solstice panel DIR` instead, and nothing looks for GTK, cairo or a display. (#127, @friedkiwi)
- macOS: the vmnet wire has a test of its own, `#[ignore]`d because Apple reserves vmnet to a run
  that is root or carries the `com.apple.vm.networking` entitlement; it names that requirement in
  the test list and prints the `sudo` line to run it with
  ([testing](docs/testing.md#tests-that-need-a-privilege-or-a-setup)). (#127, @friedkiwi)

### Fixes

- System/38: a blank diskette could not be put in the drive. A diskette never initialized holds
  X'00' bytes where its VOL1 label names the volume, and the file the drive keeps it in was named
  by those characters, which the host refuses (`media --diskette load` and a pack's `diskette`
  line alike), so SAVSYS had no diskette to initialize and write. Such a diskette is now kept as
  `<position>-unlabeled.img`; `docs/s38.md` says how to make one. (#183)
- System/38: `PWRDWNSYS` ended in TI 0821 instead of powering off. Its last call, the SCA's
  power-controller overlay at its power-off entry (command X'34', cmd/resp `08 00 23`), was
  taken with no effect, and the VMC, its power still on, check-stopped. The run now stops at
  that call as the guest's power off (standby under `plugin`), and the disk takes a normal IPL.
  The call raises no attention now: that is for the overlay's unit entries. (#145)
- System/38: a page fault in an OU task while its FOB was pending stopped the run (`NOT MODELLED:
  ... program exception 12 address translation`), as when the console's buffer page left main
  storage while the operator thought. It is the task's page fault now, handled by the IMP
  exception handler, and the task resumes from its checkpoint, the device's status kept for it
  (SC21-9037-03 p.6-10). (#187)
- System/38: CPF's SAVSYS to diskette stopped at its first write (`72MD: the ALE ... has type 01,
  not C3`). An ALE stack is now read only as far as its transfer needs, or to the ALE marked
  last, on the 72MD, the 62PC and the 3430 alike (SC21-9037-03 p.7-33). (#189)
- macOS: `init --model A02` and `--model F02` were refused outright. The host's default shared-NAT
  `[lan]` was declared for the CISC machines too, whose MFIOP has no LAN card and whose own rules
  refuse a `[lan]`; `--remove-ethernet` was no way out either. (#127, @friedkiwi)
- Windows: `init` made no disk image (an image was taken for the machine's own by a string prefix,
  not a path prefix); the session lock could not be written and was mandatory rather than advisory.
  (#127, @friedkiwi)
- AIX and IBM i: a run could release its own session lock, `fcntl` locks being the process's --
  the run now answers from what it holds rather than reopening the file. (#127, @friedkiwi)
- The debugger could drop a GDB client instead of telling it the run ended: the run's end is
  posted before a connection's reading side is closed, with a test that pins the order.
  (#127, @friedkiwi)
- Windows: a bridged TAP adapter was not found (a bridge's member loses its IP binding, so the
  lookup is `GetIfTable2`'s now), and a listener refused on a port Windows reserves said only
  that access was forbidden -- the cause and the `netsh` command that lists the ranges are named.
  (#127, @friedkiwi)
- IBM i and Windows: an idle machine's naps were slow. PASE takes the standard library's timed
  waits to about 18 ms and Windows its timed park to about 15.5 ms, however short they are asked;
  a nap sleeps in 0.1 ms slices there now. On PASE a V4R4 install's OS/400 phase had run at a
  sixth of Linux's pace. (#127, @friedkiwi)
- IBM i: a directory tree could not be removed (PASE opens a file asked for as a directory), so
  `solstice-qa` left each run's machine behind, 17 GB for a V4R4 install; and AIX's loader
  errors now name the library they could not open. (#127, @friedkiwi)

### Testing

- The hosts a QA pack runs on are written down: Linux does everything, macOS one run at a time
  (no `bwrap`, so no `--isolate`), Windows not yet
  ([testing](docs/testing.md#the-hosts-a-pack-runs-on)). The V4R4, V4R5 and V5R2 install packs
  pass on an aarch64 Mac, and the V4R4 install pack on IBM i. (#127, @friedkiwi)

## v0.4.1 (2026-10-24)

### Highlights

- **V4R1, the Advanced/36 release, installs** under the hardware environment: the licensed
  internal code with SSP as the planned operating system, SSP's generation and reload from its
  own disc, and an IPL to the System/36 main help menu. Six machine behaviours the release
  depends on are now modelled; none changes what V4R3, V4R4, V4R5 or V5R1 do. (#112, @friedkiwi)
- **A debugger.** A machine whose declaration has a `[debug]` table can be paused, read, stepped,
  stopped at breakpoints and watchpoints, checkpointed and (when allowed) written to, without
  ending the run. GDB and LLDB attach as a remote stub; `solstice debug MACHINE ...` speaks the
  native JSON endpoint. (#110, @friedkiwi)
- **Optical media:** UDF disc images load as well as ISO 9660, and a licensed program that spans
  several discs can ask the drive to eject. (#119, @racingmars)
- **The machine is built over a processor trait** (`Processor`, `MachineModel`), with the
  PowerPC AS machine as its first implementation: the groundwork for a second processor. (#100)

### Releases and models

- V4R1 (Advanced/36) bring-up under the hardware environment. (#112)
- `init`: a new machine takes its model's machine type; the 810 can be presented. (#117)
- Hardware environment: a declared hardware model separates the system unit from its VPD (#104);
  the cache lines follow the declared model's processor (#115); the I/O declarations belong to
  the simulator environment only (#116).

### Processor

- PowerPC AS page protection is enforced on translated accesses. (#69)
- Illegal and privileged instruction interrupts are delivered to the guest. (#70)
- The `bccbr` instruction. (#73)
- CTRL register emulation follows the architecture more closely. (#97)
- Faster: string instructions move their bytes a page at a time (#111); a fetch on the page of
  the last fetch reuses that page's translation (#120).

### Clock, panel and service processor

- The run paces on the time base under the host clock, and on the host clock's own wall, so one
  slow step cannot pace a run to a crawl. A V4R5 restricted-state pack. (#88, #109)
- The battery clock: the service processor's unit answers it as it stands, its offset is kept in
  the service processor's store, and every set is an operator-log event. (#89, #90)
- The panel shows the guest's clock, and the host's below it when they differ. (#91)
- The front panel clears when the system clears its SRC under the hardware environment. (#95)
- Physical service functions reach the system through the SPD bus. (#99)
- The service processor tells type 0x57 and its sibling 0x657 apart (#96), and keeps its store
  across IPLs whichever path a record came in on (#106).

### Bus, workstations and storage

- Workstation controller: a rare backstop poll; an operator record cuts the idle nap (#92); the
  look at an armed display counts as a poll, not work (#94). Idle: two re-arming polls at once,
  and a select by a crossing takes its operand's tag (#93).
- The processor-capacity signal window takes stores at a third base. (#105)
- Disk units: an Initialize clears the unit, so DST's initialize and format work (V4R4). (#101)
- Optical: the storage IOA answers the pass-through's standard INQUIRY (#107); a disc change
  passes through the empty 6320 drive (#108).
- Load source: its directories are found from the disk, and code whose descriptors are kept
  unplaced is named. (#103)
- Media: the VPD field reader's derivation is more accurate. (#98)

### Tools and testing

- `solstice-soak --from`: every run of a soak can start from a kept disk. (#85)
- Execution observer: configurable target addresses, a periodic real-memory scan (bounded), several
  runtime signatures per IPL, execution-state capture and loader tracing. (7 commits, @friedkiwi)
- Symbols: a descriptor's format version is no longer part of its layout (#118); the symbols
  tests take the descriptor counts' default (#123).

### Platforms

- Host calls work on ppc64le Linux. (#114, @racingmars)
- The DASD test's sparse-image bound scales with the host's block size. (#113, @racingmars)

### Contributors

Thank you to @friedkiwi and @racingmars.

## v0.4.0 and earlier

Releases v0.1.0 to v0.4.0 (2026-10-11) came before this file; their tags and the git history
describe them.
