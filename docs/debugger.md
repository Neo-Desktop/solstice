# The debugger

A machine whose declaration names a debugger endpoint can be paused between two instructions,
read and stepped, stopped at breakpoints, and -- when the declaration allows it -- written to
and checkpointed.  Two endpoints serve it: the GDB remote protocol, which `gdb-multiarch` and
LLDB attach to as to a remote stub, and the native endpoint, a line of JSON each way, which
`solstice debug` and any script speak.  Both drive one backend on the machine's own thread: the
clients never touch the machine, and a pause is not a stop.

A machine whose declaration names no endpoint has no debugger and pays nothing for one.

## Declaring a debugger

The debugger is the machine file's `[debug]` table ([configuration.md](configuration.md)); the
command line names none of it.  Every run of the machine -- `boot`, `plugin`, `pluginpanel`,
`boot --resume` -- serves what the table says:

```toml
[debug]
gdb_listen = "127.0.0.1:0"     # the GDB endpoint: "" = none
api_listen = "127.0.0.1:0"     # the native endpoint: "" = none
access = "checkpoint"          # read, checkpoint or write
checkpoints = "checkpoints"    # the checkpoints' directory
```

| key | default | what it does |
|---|---|---|
| `gdb_listen` | `""` | serve the GDB remote protocol on `ADDRESS:PORT` (`127.0.0.1:0`: a port the host chooses); `""` = none. |
| `api_listen` | `""` | serve the native endpoint on `ADDRESS:PORT`; `""` = none. |
| `access` | `"read"` | what a client may do: `read` = read, break, step and pause, and nothing more; `checkpoint` = also checkpoints; `write` = also write registers and memory and apply patches ([Writes](#writes-patches-taint-and-audit)). |
| `allow_remote` | `false` | an endpoint may listen beyond the loopback address. |
| `checkpoints` | `""` | repeatable checkpoints, their packages and disk overlays kept in this directory, relative to the machine file ([Checkpoints](#checkpoints)); needs `access` `checkpoint` or `write`. |
| `token_file` | `""` | the native endpoint's token is the one in this file (mode 0600, relative to the machine file), or a new one written there; needs `api_listen`. |
| `disk_writes` | `"discard"` | what becomes of the disk writes under the checkpoints' overlays when the run ends: `discard`, `keep` or `new` ([What becomes of the disk writes](#what-becomes-of-the-disk-writes)); `keep` and `new` need `checkpoints`. |
| `disk_writes_to` | `""` | the new machine directory `disk_writes = "new"` writes, relative to the machine file, missing or empty; only with `new`. |

With both endpoints `""` -- or no `[debug]` table -- the run has no debugger, and nothing of it
is built, whatever the other keys say: emptying the two endpoints turns the debugger off, and
the banner then says `debugger: off`.  An endpoint names `HOST:PORT`, `[V6]:PORT` or
`localhost:PORT`; the two endpoints cannot share an address.  With an endpoint, `token_file`
without `api_listen`, `checkpoints` with `access = "read"`, `disk_writes` other than `discard`
without `checkpoints`, `new` without `disk_writes_to` and `disk_writes_to` with another policy, a
`token_file` another user may read, a file where the `checkpoints` directory goes and a
`disk_writes_to` directory that is not empty are refused.  Each refusal names its key:
`solstice config DIR` checks the table, and a boot refuses the machine before power is applied.

The configuration banner shows the table's keys with the rest of the declaration, says what the
run serves (`CONFIG| debugger: gdb 127.0.0.1:40211 api 127.0.0.1:40212 access checkpoint`), and
the trace names each endpoint as it starts (`DEBUG| gdb endpoint ...`, `DEBUG| native endpoint
...`).

### Holding the first instruction

To attach before the guest runs an instruction, power the machine with `plugin`: the endpoints
come up and the machine stands by.  A client that attaches with a pause there is answered at
once, the pause pending (`status` says `pause_pending`), and the next IPL is held before its
first instruction until the client continues.  GDB attaches with a pause; with
`solstice debug` it is `attach --pause`.  Then start the IPL at the control panel:

```sh
solstice plugin mymachine --cdrom I_BASE_01.iso --no-panel &
solstice debug mymachine attach --pause
solstice panel mymachine power on      # an IPL of the panel's type and keylock
solstice debug mymachine wait --timeout 60
```

A detach in standby takes the pending pause back.  A run that IPLs at power-on (`boot`,
`pluginpanel --boot`, `boot --resume`) is not held; a client that attaches with a pause pauses it
within 4096 instructions.

### A resumed machine

A snapshot or a checkpoint carries the machine file, so `init DIR --from PACKAGE` writes its
`[debug]` table into the new directory and `boot DIR --resume` serves it.  Its `checkpoints`,
`token_file` and `disk_writes_to`, when relative, are then relative to the new directory's
machine file.  Edit the table there to change what the resumed run serves.  `boot --resume` runs
on at once: a client that attaches with a pause pauses it within 4096 instructions.  To hold the
resumed machine at the instruction its state stood at, resume it with `plugin`: its first
power-on resumes, and a client attached with a pause in standby holds it there (step and PC the
state's):

```sh
solstice init resumed --from checkpoints/2026-10-18T10-00-00/checkpoints/before.tar
solstice plugin resumed --resume --no-panel &
solstice debug resumed attach --pause
solstice panel resumed power on        # resumes; held before the state's next instruction
solstice debug resumed wait --timeout 60
```

Until that power-on the panel's selections and the drives are the state's, so `keylock`,
`ipl-type`, function 03 and `media load|eject` are refused.

### What is safe by default

A debugger reads, and with `access = "write"` changes, all of the guest's storage, so:

* **Loopback only.**  An endpoint beyond the loopback address is refused unless the table says
  `allow_remote = true`, and without it the native endpoint also refuses a connection from
  beyond it.  Reach a machine on another host through an SSH tunnel rather than binding beyond
  loopback.
* **The native endpoint asks for a token.**  Every run has one: 32 random bytes in hex, in the
  session's `debug.token` (mode 0600), or the one `token_file` holds.  A connection's first
  request carries it, within 10 seconds of connecting; one without it, or with another, is
  refused and closed.
* **The GDB remote protocol has no authentication.**  Whoever reaches its port controls the
  machine.  The trace says so when the endpoint starts.
* **Read, checkpoint, write.**  The default access is `read`.  Below `write` no client can
  change the guest: registers, storage and patches are refused, at the GDB endpoint (`G`, `P`,
  `M`, `X`) as at the native one.  `read` refuses checkpoints too.
* **One controlling client.**  At most one client controls the machine at a time; another is
  refused (`busy`) until it detaches.  A GDB client detaches when its connection closes, and its
  breakpoints go with it.  The native endpoint's attachment outlives its connections
  ([A client that has gone](#a-client-that-has-gone)).
* **At most eight connections an endpoint.**  Each endpoint serves at most eight connections at
  once; a ninth is refused and closed (the native endpoint answers `refused`, the GDB endpoint
  sends `E.refused` and closes).  A connection that closes makes room for another.

### Where a client finds the endpoints

While the run lasts its session names each endpoint, a file each, its owner's alone (mode
0600), withdrawn when the run ends:

| file | what it holds | the debugger |
|---|---|---|
| `DIR/sessions/current/gdb.port` | the GDB endpoint's address, `127.0.0.1:40211` | `gdb`: the GDB remote protocol |
| `DIR/sessions/current/debug.port` | the native endpoint's address | `internal`: the native JSON API |
| `DIR/sessions/current/debug.token` | the native endpoint's token | |
| `DIR/sessions/current/console.port` | the CISC machine's command line's address (`console_listen`, or a postmortem's) | `internal`: the IMPI debugger's command line |

Only `gdb.port` names a GDB endpoint; the others speak solstice's own protocols (the debugger kind
`internal`, `solstice_system::debug::discovery::DebuggerKind`). `solstice debug DIR ...` reads
`debug.port` and `debug.token`; a script reads them the same way.  On Windows
`sessions/current` is a file naming the session, not a link: `solstice session DIR` prints the
session's directory, and the files are in it.

## The CISC machine's debugger

The CISC (IMPI) machine has its own debugger: a command line over TCP that any line-oriented
client speaks (`nc`, `telnet`, a script).  The PowerPC AS keys (`gdb_listen`, `api_listen` and
the keys that go with them) are refused on a CISC machine, and `console_listen` on a PowerPC AS
machine.

```toml
[debug]
console_listen = "127.0.0.1:9240"                 # the command line: "" = none
console_commands = ["bx *"]                      # before the first instruction: pause at the first program exception
```

| key | default | what it does |
|---|---|---|
| `console_listen` | `""` | serve the command line on `ADDRESS:PORT`; `""` = none.  A loopback address unless `allow_remote = true`: the command line has no authentication. |
| `console_commands` | `[]` | commands run before the first instruction (the breakpoints a run needs from its start), their answers in the operator log; needs `console_listen`. |
| `on_fatal` | `"stop"` | what a fatal stop does: `stop` ends the run; `debugger` holds the machine at the fatal instruction for a postmortem ([A postmortem at a fatal stop](#a-postmortem-at-a-fatal-stop)).  Boot flag: `--debug-on-fatal`. |

The client sends one command a line; every answer ends with a line holding a single `.`.  A
breakpoint, an exception trap or a watchpoint pauses the processor at an instruction boundary,
and the whole machine waits with it: its time is the step count, so nothing moves.  The pause
sends its report (first line `TRAP ...`) to the client, waiting for one to connect if none is.
After `c`, `s` or `until` the answer is `running` and the next pause writes its report to the
same connection; a line sent while the machine runs pauses it (`TRAP interrupted`) and is then
served.  `q` deletes every breakpoint and closes the session, and the guest runs on; `kill` ends
the run.  `help` lists every command:

* inspect: `i` (the trap, the task, IAR, CC, the registers, the instruction), `bt`, `frame`,
  `x`, `save`, `dis`, `ring`, `tde`, `tasks`, `census`, `pd`, `where`, `find`;
* modify: `set` (a register), `w` (storage);
* control: `b` (an instruction address), `bx` (a program exception), `wa` (watch accesses),
  `wv` (watch for stored bytes), `l`, `d`, `c`, `s`, `until`, `retry`, `detach`, `q`, `kill`.

An address is a virtual address in hex, `r:REAL` or `vr:REAL` for main storage, `Bn+OFF`, or
`pc`.  A breakpoint with `log` reports and goes on instead of pausing; its reports go to the
session's `debugger.log`.  The debugger outlives the processor: when the system IPLs again (the
licensed internal code's install re-IPLs from the disk, a power-down with restart, function 03)
it moves to the new processor with its listener, its breakpoints and its client, and the client
is sent one block, first line `NOTE IPL n ...`.  The operator's stop signal (Ctrl-C) ends a pause
that waits for a client.

The inspect commands also read a snapshot, with no machine running: `solstice report PACKAGE
COMMAND ...` answers one over the package `solstice snapshot` wrote, as the debugger would at a
pause at the snapshot's step, and exits 1 for a command it cannot answer.  A command that runs or
changes the machine is refused; `help` lists the rest.

```sh
solstice report mymachine/storage/snapshots/snapshot-...tar i          # the step, the task, the registers
solstice report mymachine/storage/snapshots/snapshot-...tar dis pc 8   # the instructions at the IAR
```

### A postmortem at a fatal stop

With `[debug] on_fatal = "debugger"` (or `solstice boot ... --debug-on-fatal`), a fatal stop does not
end the run. The debugger holds the machine where it stopped, with its state as it was, and waits for
a client. This works on the CISC machine (below) and on the PowerPC AS machine
([On the PowerPC AS machine](#on-the-powerpc-as-machine)). The System/38 toy machine has no debugger,
and it refuses the key.

On the CISC machine the debugger holds the machine at the fatal instruction, with the processor, main
store, the queues and the bus as they were:

```text
IMPI debugger: TRAP halt: TI (0D e4) R1=5151: check stop (SC21 p.10-417) -- the machine is held,
waiting for a client on 127.0.0.1:50731 (`nc 127.0.0.1 50731`; `help` lists the commands, `q` lets it
go, `kill` ends the run)
```

It listens on `console_listen` when that names an endpoint, else on any free port of `127.0.0.1`, so
runs side by side never contend for one. The session's `console.port` names the address either way,
and the boot's `DEBUG` line says it. A postmortem whose debugger cannot listen refuses the boot rather
than run without its hold. No breakpoint is set, so the run is the same as without the debugger until
something fatal happens. The debugger still looks at every instruction, which costs about 15% of the
processor's host time: the first 150 million steps of a V3R2 IPL from disk took 4.1 s of CPU time
without it and 4.7 s with it. These stop it:

| the stop | what it is |
|---|---|
| a guest check stop | `TI` (`0D e4`) in machine check mode: the licensed internal code's own machine-check handler terminated the machine |
| a machine check | a state the hardware would take as one, or a structure the processor cannot follow: a TDE already on the queue it is put on, a receive not satisfied with dispatching disabled, a queue loop, an SVL to an HMC routine |
| a bus or IOP stop | what an IOP or the bus refuses: a record a card does not decode, a request it cannot answer (they reach the processor as machine checks), and an error the system meets serving the bus or an IOP between instructions (`solstice: the machine: ...`) |
| an instruction not implemented | an opcode or extender the processor does not carry out |
| nothing can ever run | the TDQ empty, with no timer and no bus event pending |
| a path the architecture lacks | an AS/400-only path on the System/38, or one the processor does not model for it yet |

The operator's own stops do not: the stop signal (Ctrl-C, which also ends a hold that is waiting for
a client), `--stop N`, `--snapshot-at N` and a pack runner's stop. Nor does a stop before the first
instruction, such as a hand-over or a snapshot that cannot be resumed: there is no processor state to look
at yet.

At the pause every inspect command works: `i`, `bt`, `tde`, `tasks`, `census`, `ring`, `x`, `dis`,
`pd`, `where` and `save`. `q` lets the run end as it would have ended without the debugger, with its
STOP block and stop dump, and `kill` ends it at once. A client that disconnects leaves the machine held
for the next. A machine `solstice init` makes has `on_fatal = "stop"`, so an unattended run (a
`solstice-qa` pack, say) never waits unless its machine was declared otherwise.

#### On the PowerPC AS machine

The PowerPC AS machine's debugger (GDB and the native endpoint) holds a fatal stop as a `fault`
pause ([Stop records](#stop-records)). The machine stands where its last lap ended (at an `attn`,
the PC is the `attn`'s), and every frontend serves it as any other pause. With `gdb_listen` and `api_listen` both `""`, the debugger
starts on any free port. The ports are named in the session's `gdb.port` and `debug.port`, and the
boot's `DEBUG` line says where. `solstice debug DIR` attaches to the native endpoint by itself, and
GDB attaches with `target remote 127.0.0.1:PORT`. `continue` or `detach` ends the run as it would have
ended, and the stop stays the run's record. These stop it:

| the stop | what it is |
|---|---|
| the guest terminates the machine | its next instruction is `attn` (`GUEST TERMINATED`) |
| a check the guest cannot take | `PROGRAM CHECK`, `MACHINE CHECK`, or an interrupt with no delivery vector (`GUEST INTERRUPT`) |
| an emulator fault | a lap that could not go on, a trap the system cannot service (a storage access it does not map, a direct-store access), a bus producer held past its time |
| a hang | laps that retire nothing, with or without a console read waiting |

The budget (`--stop N`), the operator's stops, the guest's power-off and the simulator environment's
halt request (`GUEST HALTED`, how a test program ends on purpose) do not stop it. A step at the held
stop is refused (`held`): it would run the machine past the stop the run ends in. Every inspect
request and `continue` or `detach` are served.

## Pausing, and what a pause leaves alone

The machine pauses between two instructions: at a breakpoint, before its instruction; at the
controlling client's interrupt; after a step; or before an IPL's first instruction, for a client
that attached with a pause in standby ([Holding the first instruction](#holding-the-first-instruction)).
While it is paused the processor executes nothing and the instruction clock stands, so the
guest's time does too; the bus is not ticked, so no device changes anything the guest sees.
What lives on host threads stays up: the TN5250 listeners and their clients (a keystroke waits
for the guest), the LAN port's reader (up to 1024 frames wait; more are lost and counted, as on
a busy wire), the front panel and the control port.  The control port's `status` says `paused`
with the reason ([control.md](control.md#paused-by-the-debugger)); a snapshot asked there is
taken where the pause stands; `stop` and `panic` end the pause and the run as they end a
running one.  A clock that follows the host's wall catches up once the machine runs on, as
after any host stall.

**Latency.**  The interrupt is read where the processor already hands control to the system:
at its service tick, every 4096 instructions at most, and between laps.  A pause asked of a
running machine is taken within 4096 instructions.  While the guest naps idle the processor runs
no instruction, and the pause is taken when the nap ends -- at the latest at the guest's own
timer.

**Determinism.**  A debugger that only reads leaves the run as it was: with the clock on
instructions ([The landmark](contributing.md#the-landmark)), a run that is attached to, paused,
stepped, read and stopped at breakpoints, then let go, writes the same events at the same steps
to `events.jsonl` as the run without a debugger.  A breakpoint is the processor's own callout
site, armed beside the observers', never a word written into the guest's storage.

## Attaching with GDB or LLDB

GDB needs to be told the processor and its byte order before it connects:

```text
$ gdb-multiarch
(gdb) set architecture powerpc:common64
(gdb) set endian big
(gdb) target remote 127.0.0.1:40211
(gdb) info registers pc msr
(gdb) x/8i $pc
(gdb) break *0x8000000000400100
(gdb) continue
(gdb) stepi
(gdb) monitor help
(gdb) detach
```

LLDB takes both from the endpoint:

```text
$ lldb
(lldb) gdb-remote 127.0.0.1:40211
(lldb) register read pc
(lldb) breakpoint set --address 0x8000000000400100
(lldb) process continue
(lldb) process interrupt
(lldb) process plugin packet monitor status
(lldb) process detach
```

The endpoint serves the registers (r0-r31, f0-f31, pc, msr, cr, lr, ctr, xer, fpscr, by GDB's
64-bit PowerPC numbering), storage by effective address, continue, step, Ctrl-C, execute
breakpoints (`Z0`/`Z1`) and watchpoints (`Z2`/`Z3`/`Z4`: `watch`, `rwatch`, `awatch`).  A read that runs into an unmapped page answers the part before it.
A watchpoint pauses after the accessing instruction ([Watchpoints](#watchpoints)); GDB, which
takes a PowerPC watchpoint to stop before the access, removes it and steps once, and that step
executes nothing, so GDB shows the storing instruction just before the PC, with the old and new
values.  Detaching (`D`) or killing (`k`) lets the machine run on: the run is the machine's, not the
debugger's.  When the run ends, the client is told the process exited.

### Monitor commands

`monitor CMD` in GDB, `process plugin packet monitor CMD` in LLDB.  Addresses are hex (`0x`
optional), lengths decimal ([Numbers](#numbers)).

| command | what it answers |
|---|---|
| `help` | the list |
| `status` | the debugger's state, step, client, access |
| `stop` | the record of the pause, as JSON ([Stop records](#stop-records)) |
| `reg NAME` | a register: any SPR by name (`srr0`, `dar`, `sdr1`, `pvr`, `hid0`, ...), `sprN`, or by number |
| `translate EA` | the real address an effective address translates to now |
| `xreal ADDR LEN` | real storage |
| `break-real ADDR` | a breakpoint on whatever is fetched from a real address |
| `break-object OBJECT+OFFSET` | a breakpoint at an offset in a placed object |
| `break-symbol NAME` | a breakpoint at a symbol |
| `breaks`, `delete ID` | the breakpoints; one removed |
| `checkpoint save\|restore\|delete NAME`, `checkpoint fork NAME [FROM]`, `checkpoint list` | [Checkpoints](#checkpoints) |
| `writereal ADDR EXPECTED NEW` | a guarded write of real storage (hex bytes; `access = "write"`) |
| `screen-trace on [FILTER...]\|off\|status`, `screen-trace show ID`, `screen-trace history ROW [P.S]` | [The display trace](#the-display-trace) |
| `provenance display ROW [P.S]` | the traced writes that addressed or changed a screen row (natively `screen-trace.history`) |
| `watch-real ADDR LEN [read\|write\|access]`, `watches`, `unwatch ID` | a watchpoint on a real range; the watchpoints; one removed ([Watchpoints](#watchpoints)) |
| `translate-detail EA` | the translation in detail: the map, the page-table entry, each access's answer, the cached copy, the object |
| `object-at EA`, `object-at real ADDR` | the placed object, offset and code at an address |
| `mappings EA [LEN]`, `mappings real ADDR [LEN]` | an effective range's mappings page by page; the effective pages the page table maps into a real range |
| `mapping-history [ADDR]`, `mapping-history select EA [LEN]\|object NAME\|unselect ID` | the recorded mapping changes; a range kept |
| `provenance REAL [LEN]`, `provenance track REAL [LEN]\|untrack ID` | the last writers of a tracked real range; a range tracked |
| `translation-cache` | the translation cache's statistics |
| `mapping-trace start EA\|real ADDR LEN [KINDS]`, `mapping-trace stop\|status` | [the mapping trace](#the-mapping-trace) |

`monitor help` lists the rest of a build's commands; one whose family the build does not
serve says so.

## The native endpoint and `solstice debug`

```text
solstice debug DIR [--json] REQUEST...
```

asks the machine running in `DIR` one request and prints the answer: a short text, or with
`--json` the answer's line as the endpoint sent it.  The exit status is 0 when the request was
performed, 1 when it was refused (or no machine answers), 2 on a usage error.  `solstice debug`
alone prints the requests.  The attachment outlives the call, so a script attaches once and
makes any number of calls:

```sh
solstice debug mymachine attach --pause
solstice debug mymachine break add --ea 0x8000000000400100
solstice debug mymachine continue --wait --timeout 60
solstice debug mymachine registers pc lr r3
solstice debug mymachine memory read --ea 0x8000000000400100 --length 64
solstice debug mymachine detach
```

### The core's requests

| request | what it does |
|---|---|
| `attach [--pause] [--take-over] [--timeout S]` | become the controlling client; with `--pause`, answered once the machine is paused (at the timeout: `timeout`, attached, the pause still asked -- an IPL's end puts it off to the next IPL's first instruction); in standby, answered at once with the pause pending for the next IPL |
| `detach` | let go: every breakpoint removed, a paused machine resumed |
| `status` | the debugger's state, step, PC, client, access, breakpoints, taint, IPL, and whether a pause is pending |
| `pause [--no-wait]` | the interrupt; answered with the pause's record |
| `continue [--wait] [--timeout S]` | run on; with `--wait`, answered at the next pause |
| `wait [--timeout S]` | the next pause's record (the current one when paused) |
| `step [--count N] [--trace]` | N instructions (1 unless named); `--trace` answers a record per instruction (at most 100,000) |
| `step --until-return` | run until the function returns: the link register's address, reached with the stack pointer (r1) back at least where it was |
| `stop-record` | the record of the pause the machine stands at |
| `registers [read] [NAME...]` | registers (pc, lr, ctr, xer, cr, msr and r0-r31 unless named) |
| `registers stop NAME...` | the registers every stop record carries (pc lr ctr msr cr r1 r2 r3 by default) |
| `memory read --ea A\|--real A [--length N]` | storage, all of it or nothing (`unmapped`), at most 1 MiB |
| `translate EA [--forced]` | the real address; `--forced` walks the page table even in real mode |
| `disassemble [EA] [--count N]` | instructions, from the PC unless named |
| `break add ...`, `break remove\|enable\|disable ID`, `break list` | [Breakpoints](#breakpoints) |

`pause`, `status`, `wait` and `stop-record` may be asked by any connection that holds the token
while the endpoint is attached: a second terminal can interrupt a long `continue --wait` or
`step --count N`.  The
other requests are the controlling connection's.  A request is refused with a kind and a
reason: `not-paused`, `not-attached`, `busy`, `refused` (access), `bad-request`, `unmapped`,
`mismatch` (a guard), `no-processor` (in standby), `unsupported` (a family this build does not
serve), `gone` (the run ended), `timeout`, `held` (a step at a fatal stop held for a postmortem).

### The wire

One JSON object per line each way, UTF-8, `\n` at the end, at most 4 MiB a line; at most 8
connections at once.  The endpoint speaks first:

```json
{"hello": "solstice-debug", "protocol": 1, "version": "solstice 0.4.0 ...", "auth": "..."}
```

A request is `{"id": X, "op": "family.verb", ...arguments}`; the first carries `"token"`.  The
answer carries the same `id`:

```json
{"id": 1, "op": "attach", "pause": true, "token": "6f1c...e2"}
{"id": 1, "ok": true, "attached": true, "again": false, "client": "native", "state": "paused", "stop": {...}}
{"id": 2, "op": "break.add", "ea": "1008", "condition": "hits >= 10"}
{"id": 2, "ok": true, "breakpoint": {"id": 1, "target": "ea 0x1008", "enabled": true, "hits": 0, ...}}
{"id": 3, "op": "memory.read", "real": "2000", "length": 4}
{"id": 3, "ok": true, "space": "real", "address": "2000", "length": 4, "bytes": "00000bc3"}
{"id": 4, "op": "registers.read", "registers": "r9"}
{"id": 4, "ok": false, "error": "not-paused", "message": "registers.read: the machine runs; pause it first"}
```

The envelope's `id` is the client's: the server takes it out of the arguments and puts it on the
answer, so a request never names a debugger object by `id`, and an answer's `id` is never the
debugger's.  Each object a request makes or names has its own field instead, the same in the
request and the answer: `breakpoint` (`break.add` answers the whole breakpoint under it; remove,
enable and disable take its number), `watchpoint` (`watch.add`, `watch.remove`), `selection`
(`mapping-history.select`, `.unselect`), `track` (`provenance.track`, `.untrack`), `record`
(`screen-trace.get`), `name` (patches and checkpoints).  Lists (`watch.list`, `mapping-history`,
`screen-trace.records`) name each entry by its own `id`, which is not the envelope's.

`solstice debug` makes the same request from its words: `break add` is `break.add`, a flag its
argument (`--until-return` is `until_return`), `--args JSON` adds members, and `raw JSON` sends a
request as written.

### Numbers

One rule for the native endpoint, `solstice debug`, the monitor commands, conditions, targets
and symbol manifests:

* an **address, offset or value** -- a register's, a compared one -- is **hex**, `0x` optional,
  as the stop records write it, so a record's `pc` goes back as it came;
* a **count** -- instructions to step, a length, a hit count, a breakpoint's number -- is
  **decimal**, hex with `0x`;
* in JSON an integer is always its value; a string follows the two rules above.

So `{"ea": "1000"}`, `{"ea": "0x1000"}` and `{"ea": 4096}` name the same address, and
`{"count": "10"}` is ten.

### Where an answer's list is

An answer that is nothing but a list of one kind of entry answers it under `value`; every other
list is a named member of its answer, beside the members that describe it.  The names are part
of the API, kept as they are:

| request | list member |
|---|---|
| `watch.list`, `patch.list`, `symbols.list`, `screen-trace.records` | `value` |
| `break.list` | `breakpoints` |
| `step --trace` | `trace` (one stop record per instruction stepped; the pause it started from in `from`, the last in `stop`) |
| `disassemble` | `instructions` |
| `mappings` | `mappings` |
| `mapping-history` | `selections`, `changes` (each selection's current mapping in `now`) |
| `provenance` | `tracked`, `doublewords`, `recent` |
| `trace.status`, `trace.stop` | `ranges`, `events` |
| `screen-trace.history` | `writes` |
| `checkpoint.list` | `checkpoints`, `overlays` |
| `symbols.lookup` | `forms` |

### A client that has gone

The native endpoint's attachment is the endpoint's, not a connection's: it lasts from `attach`
to `detach`, and when the connection that controls it closes, the next connection that asks
takes control.  A client that dies with its connection still open -- a hung script, a
suspended process -- keeps control, and the machine may stand paused.  Take control back with
the token:

```sh
solstice debug mymachine attach --take-over
solstice debug mymachine detach
```

The answer says `taken_over`; the old connection is refused (`busy`) from then on.  A GDB client
holds the machine only while its connection is open.

## Stop records

Every pause has one record, which every frontend reports (the native endpoint as JSON, GDB as
its stop reply and `monitor stop`):

```json
{"reason": "breakpoint", "breakpoint": 1, "step": 47, "pc": "1008", "real": "00001008",
 "object": null, "offset": null, "location": null, "instruction": "7ca32214",
 "disassembly": "add r5, r3, r4", "registers": {"pc": "1008", "lr": "0", "r3": "a"}, "ipl": 1}
```

`reason` is `attached`, `interrupt`, `breakpoint` (with its number), `watchpoint` (with the
access, [Watchpoints](#watchpoints)), `step`, `condition` or `fault` (with `why`).  `pc` is the next instruction's effective address and `real` the real
address it is fetched from; `object` and `offset` name the placed object it is in, and
`location` the nearest label of a loaded manifest ([Symbol manifests](#symbol-manifests)).
Addresses and values are hex without `0x`; the disassembly is the processor's own decoder's
(`solstice dis`).

**`step` counts the instructions retired before the PC's instruction.**  At a breakpoint its
instruction has not executed, and the record's step does not count it; a step of n moves `step`
by exactly n; an asynchronous interrupt taken in place of an instruction is one step, its
vector the new PC.  The instruction at the PC is the one `events.jsonl` would number
`step + 1`, so an event's step and a record's step line up by one.

## Breakpoints

A breakpoint is a target, and optionally a condition:

```sh
solstice debug mymachine break add --ea 0x8000000000400100
solstice debug mymachine break add --real 0x00400200 --temporary
solstice debug mymachine break add --object OBJ --offset 0x1c0 --condition "r3 == 0x10 && hits >= 3"
solstice debug mymachine break add --symbol handler+0x10 --disabled
solstice debug mymachine break add --target real:00400200
```

| target | flag | as text | what it names |
|---|---|---|---|
| effective address | `--ea A` | `0x...`, `ea:...` | whatever translates there |
| real address | `--real A` | `real:...` | whatever instruction is fetched from it, under any effective address |
| object | `--object O [--offset X]` | `object:O+X` | an offset in a placed object |
| symbol | `--symbol S` | `label`, `label+0x10`, `OBJ+0x1c0`, `name` | a manifest's label, a placed object, or a function of the placed image by name |

As text (`--target`, `symbols lookup`), a target that begins with a digit is an effective
address; `ea:`, `real:` and `object:` say what the rest is.  A word that begins with a digit and
has an offset, `ID+off` (`--target 12345678+0x1c0`), is a numeric object id, never an address
sum: it names the object placed under ID, as `object:ID+off` does, and is refused (`bad-request`,
not kept pending) when no object is placed under ID in this IPL -- write `ea:ADDR` for an
address, and `object:ID+off` for an object to be resolved once it is placed.  An object or symbol target is
resolved where the image placed it in this IPL, to every effective address its instruction
executes under, so it follows the code through paging; it is resolved again at each IPL, when a
manifest is loaded or unloaded, at `symbols rearm` and after a checkpoint is restored.  One that
does not resolve yet is kept `pending`, with the reason, until it does.

An object is named by the name the load source's directory gives it, without regard to case,
and resolves to the object the current IPL placed under that name.  Should the placed image hold more than one object under the
name, resolution reports the ambiguity, naming each one's real base, rather than guessing one;
name a real base (`real:0x...`) to pick one.  An object whose instruction the image gives no
effective form for is armed at its real address; when the page table changes, such a fallback
(and any still-`pending` object target) is resolved again, so it picks up an effective form the
new mapping affords -- checked at the service tick, so no per-instruction cost.

The emulator knows the objects the IPL places from the load source's load table.  It
does not model the guest's own loader, so a code object the guest
places or pages in after the IPL begins is not observed: a breakpoint there is set by effective
or real address, and a stop in it names its 16 MB segment rather than an object.

A breakpoint stops before its instruction; continuing executes that instruction without
stopping there again.  `--temporary` removes it at its first stop.  `break list` gives each
one's sites, hits and stops.

**Conditions** are evaluated at the hit, before the machine pauses: a hit whose condition does
not hold costs no pause.

| condition | holds when |
|---|---|
| `r5 == 0x40` | a register compares so (`== != < <= > >=`; any register `registers` names) |
| `hits >= 1000` | the breakpoint has been reached so many times, this one included |
| `mem[0x2000] == 0011aabb` | the bytes at an effective address are (or with `!=` are not) these |
| `real[0x40] == ff` | the same at a real address |
| `object == OBJ` | the instruction is in the placed object `OBJ` |

joined with `&&`, `||` (`&&` binds tighter), `!` and parentheses.

## Writes, patches, taint and audit

With `access = "write"` a controlling client may change the guest while it is paused.

```sh
solstice debug mymachine registers write r3=0x10 pc=0x8000000000400100
solstice debug mymachine memory write --target real:0x400100 --bytes 60000000 --expect 48000001
solstice debug mymachine patch apply skip --target handler+0x10 --file new.bin --expect-file old.bin --reapply
solstice debug mymachine patch list
solstice debug mymachine patch undo skip
solstice debug mymachine audit
```

* **Guarded.**  A memory write names what it expects to replace -- the old bytes (`--expect`,
  `--expect-file`) or their SHA-256 (`--expect-sha256`) -- and writes nothing (`mismatch`)
  unless they are there.  A patch needs a guard unless it says `--unguarded`.
* **All or nothing.**  Every page of the range must translate to storage before a byte is
  written.  The processor fetches every instruction from storage, so a patched instruction is
  the one that executes, the one a pause stands at included.
* **Patches** are named writes kept with their old bytes for `patch undo`.  At an IPL each
  applied patch is checked where it was written; with `--reapply` it is written again where its
  target resolves in the new IPL, guarded by the bytes it replaced.
* **Taint and audit.**  Every write is a trace line (`DEBUG| MUTATION step N: ...`: the address
  space, the address, the old and new bytes) and an entry of the run's audit (`audit`).  The
  first marks the run `DEBUG-TAINTED`: the STOP block says so, as do the manifests of the
  snapshots taken since and the problem package (`report/debug-audit.txt`).  A run that only
  reads is never tainted.

GDB's `G`, `P`, `M` and `X` packets and `monitor writereal` are the same writes.

## Symbol manifests

A manifest names one placed object and its labels, as offsets in it:

```json
{"schema": "solstice-debug-symbols-v1", "object": "OBJ", "labels": {"handler": "0x1c0", "retry": "4a0", "entry": 0}}
```

`schema` is `solstice-debug-symbols-v1`; `object` is the object as the placement names it; each
label is an offset ([Numbers](#numbers)).  A label has no `+`, `:` or space.

```sh
solstice debug mymachine symbols load handlers.json
solstice debug mymachine symbols list
solstice debug mymachine symbols lookup handler+0x10
solstice debug mymachine symbols unload OBJ
solstice debug mymachine symbols rearm
```

A manifest is the client's, loaded into the run; the machine needs none to run.  A later
manifest for the same object replaces the earlier.  A label in two loaded manifests is refused
as ambiguous: name it by its object (`OBJ+0x1c0`).  Stop records name the nearest label at or
before the PC (`location`: `handler+0x8`).

## Watchpoints

A watchpoint pauses the machine when an instruction loads from or stores to a range, by
effective or real address:

```sh
solstice debug mymachine watch add --ea 0x8000000000410028 --length 8 --access write
solstice debug mymachine watch add --real 0x00400100 --length 4 --access access --condition "r5 == 0x40"
solstice debug mymachine continue --wait
solstice debug mymachine watch list
solstice debug mymachine watch remove 3
```

In GDB, `watch`, `rwatch` and `awatch` on an expression (`watch *(long*)0x8000000000410028`);
`monitor watch-real ADDR LEN` for a real range.

**The pause is after the accessing instruction**: it has executed, and the record's PC is the
next instruction.  The record's `watchpoint` names the access:

```json
"watchpoint": {"id": 1, "kind": "write", "access": "write",
  "after": "the accessing instruction has executed", "pc": "8000000000400100",
  "pc_real": "400100", "ea": "8000000000410028", "real": "410028", "on_real": false, "size": 8,
  "old": "0000000000000000", "new": "8000000000400200", "instruction": "f8010028",
  "disassembly": "std r0, 0x28(r1)", "location": "...", "object": "...", "offset": "100",
  "backtrace": ["8000000000400200", "8000000000400080"],
  "address_registers": {"r1": "8000000000410000"}, "accesses": 1}
```

`pc` and `pc_real` are the accessing instruction's address and the frame it was fetched from;
`ea`, `real` and `size` the access; `old` and `new` the bytes before and after a store (a load:
the value read, twice); `backtrace` the link register and the return addresses up the stack's
back chain; `address_registers` the registers the address was formed from, as the instruction
left them (an update form has written its base); `accesses` how many of the instruction's
accesses landed in the range (a load or store multiple makes several).  A condition is
evaluated after the access.  `detach` removes the client's watchpoints, and a checkpoint's
restore keeps them.  With no watchpoint the run is the run without the debugger: the same steps,
the same events.

| request | what it does |
|---|---|
| `watch.add` | `ea` or `real`, `length` (8), `access` (`read`, `write`, `access`; `write`), `condition`; answers the new watchpoint, its number in `watchpoint` |
| `watch.remove`, `watch.list` | one removed (`watchpoint`; `watch remove N`); every watchpoint, its hits and stops |

## Mappings and provenance

| request | what it answers |
|---|---|
| `translate.detail` (`ea`) | the real address now and by the forced walk, the map (`E=R`, `real mode`, `hashed`), the page table's geometry, the groups searched, the entry matched (its words, group, slot, frame, protection, WIMG, R, C), what a load, a store and a fetch would be answered, the translation cache's copy, the object |
| `object-at` (`ea` or `real`) | the placed object and offset (`named_by` says how), the function, the code's name |
| `mappings` (`ea` or `real`, `length` 4096) | an effective range page by page (frame, entry, cached copy, load and store answers); for a real range, every effective page the page table maps into it (a search of the whole table) |
| `mapping-history.select` (`ea` or `real`, `length`; or `object`) | keep a range's mappings: effective pages, or the effective pages mapping a real range or a placed object |
| `mapping-history` (`ea` or `real`, optional), `mapping-history.unselect` (`selection`, as `mapping-history.select` answers it) | the selections, what each maps now, and every change: its page, the frame before and after, and the steps it happened between |
| `provenance.track` (`real`, `length` 8), `provenance.untrack` (`track`, as `provenance.track` answers it) | record the writers of a real range from now on: guest stores and host writes (DMA) |
| `provenance` (`real`, `length` 8) | the last writer of each doubleword of a tracked range (the store's PC, frame, code, old and new bytes, or the host write's source) and its recent writes |
| `translation-cache` | the translation cache: entries live, hits, misses (and the tags-inactive share of each), flushes by `tlbie`, by `SDR1`, by host writes into the page table and by segment cause (`slbie`, `slbia`, `slbmte`, `mtsr`, a changed ASR); and the SLB: valid entries, the SLB and segment-register instructions executed, segment faults, writes to the ASR and its value |

An address's object is named by one rule everywhere (stop records, watchpoint hits,
`translate.detail`, `object-at`, `mappings`, an object breakpoint): an effective address by its
own forms -- the effective addresses the placed object's code executes under -- never only by the
frame the page table maps it to now, since the system pages and a frame placed with one object
may hold another's since (`named_by` `form`).  A real address is named through the effective
pages the page table maps to its frame, each by its forms (`mapping`); where none names an
object, by the object the IPL placed in the frame (`placement`).

Every read is the host's: a fresh search that sets no reference or change bit and fills no
cache.  The mapping history records the page table's mapping (not the map an MSR picks), sampled
at the service tick (at most 4096 instructions apart) when the translation generation moved and
at least every 65536 steps, so a change is placed between two samples; a real range's search of
the page table is made at most once per million steps.

### The mapping trace

For selected ranges only, the mapping trace logs events to the trace (`DEBUG| TRACE step N:
KIND ...`) and keeps the newest 4096 for `trace.status`:

```sh
solstice debug mymachine trace start --ea 0x8000000000400100 --length 16 --kinds map,fetch,exec,store
solstice debug mymachine trace status --take
solstice debug mymachine trace stop
```

| kind | event |
|---|---|
| `map` | a page of the range mapped, remapped or unmapped (`MAP obj+off EA ... -> real ...`) |
| `fetch`, `exec` | an instruction of the range arriving to execute, its frame and its text |
| `load`, `store` | an access to the range: the accessing code, the target, the bytes (`STORE code -> obj+off real ... old=... new=...`) |
| `icbi` | an `icbi` on the range |
| `host` | a host write (DMA) into a real range |

A range is at most 1 MiB, and an execution trace at most 4096 instructions.  Off, the trace arms
nothing.

## Checkpoints

With `checkpoints = "DIR"` and `access` `checkpoint` or `write`, a client may save the whole machine while
it is paused and restore it any number of times:

```sh
solstice debug mymachine checkpoint save before
solstice debug mymachine step --count 1000
solstice debug mymachine checkpoint restore before
solstice debug mymachine checkpoint fork variant before
solstice debug mymachine checkpoint list
solstice debug mymachine checkpoint delete variant
```

A checkpoint holds what a snapshot holds -- the processor, main storage, the bus with its
controllers and units, the service processor, the placed image's environment, the system's
ledgers -- and the disks' contents.  The first save puts a copy-on-write overlay over every
disk unit's image -- a qcow2 file, `DIR/<session>/disks/unitN.qcow2`, whose backing file is the
image, marked as the debugger's by `unitN.qcow2.overlay` beside it -- and from then on the images are only read and the machine's disk writes land in the
overlay; each checkpoint is a snapshot in every overlay's snapshot table (a **layer**, numbered
by its snapshot id, never given again in that file), and the layers share every cluster they have in common; an IPL the run takes after it -- the one the system asks for itself after an
install, say -- places the licensed internal code from the load source as its overlay holds it.
A restore discards the writes made since and reads the checkpoint over the
machine; the debugger's own state stays as it is: breakpoints (resolved and armed again), stop
registers, symbols, the client, access, taint and audit.  `fork` restores a checkpoint under a
new name.

A restore in place and a resume in a new process do the same after the state is read: the
saved run's stop diagnosis is dropped, the run's declarations are made again, each display's
link is told what the state says, the service processor's panel is put back, the system's real
callout addresses are disarmed and its sites armed by effective address, and the front panel's
facts of the panel and the drives are published (a disc loaded since the save is not what the
panel shows after the restore).  The state does not carry the control panel's selections (the
keylock, the IPL type the next IPL takes, the system's IPL type writes) nor a power request, nor
what the front panel had already shown of the service processor's panel: a checkpoint keeps
them beside the state, and both a restore and a resume of it put them back, so a resumed
machine neither shows its last reference code again nor takes the boot's keylock.

Each checkpoint is a package, `DIR/<session>/checkpoints/NAME.tar` (`checkpoint list` names it):
the warning, `manifest.json` (kind `checkpoint`, package format 3), `machine.state` and the
machine's configuration under `config/`, as a snapshot is.  Its manifest names each disk's
overlay chain -- the image, the overlay's directory (`DIR/<session>/disks`) and name, the layers,
the image's generation when the overlay was attached -- and carries the panel's selections and
what the front panel had seen.  A run's directory is its own: when another run's in the same
checkpoints directory already has the session's name (another machine's, whose session began in
the same second), the first save names it `<session>-2`, `-3`, ... and the run keeps that name.
A first save that fails removes only the directory it made.  It resumes in a later process:

```sh
solstice init again --from mymachine/checkpoints/2026-10-18T10-00-00/checkpoints/before.tar
solstice boot again --resume          # or plugin again --resume, to hold it (above)
```

The resumed run stands each disk on the checkpoint's chain again: the overlay's file opened, the
checkpoint's layer applied, the layers another run's checkpoints hold never deleted (writes a
run that ended left in the file without freezing them into a layer are no checkpoint's, and are
discarded when the file is opened), its own
writes in new layers of the same file (held while the run has it open by a lock file beside it, `unitN.qcow2.lock`, naming the process, as a DASD image's is: another run is refused, one a run that ended left is taken over).  It is the debugger's from then on: the new directory's
`[debug]` table needs an endpoint and `checkpoints` (`init --from` copies the original's), and
its `disk_writes` applies at the resumed run's end.  The resume is refused, naming the image or
the layer, when a chain's image has been written since its overlay was attached (its
generation moved: the run's writes were folded into it with `keep` or `new`, or the machine was
booted without the overlays) or a layer is gone.

Their limits:

* **Kept until removed, or folded.**  Under `disk_writes = "discard"` the run's checkpoints stay
  in `DIR/<session>/checkpoints` when the run ends, and the overlay layers they stand on in the
  overlay files the run wrote (the layers no checkpoint holds and the writes since the last
  checkpoint go): the run's end names both in the trace, with the space the overlay files take
  on the host.  A resumed run's layers are in the overlay files of the run its resume came
  from, not in its own directory, and every later run borrows every layer of such a file, so
  no run removes a layer it did not make.  To drop checkpoints, remove their packages, then
  the layers they leave ([Layers no package names](#layers-no-package-names)).  Under `keep` and `new`
  they go with the fold: the images they were saved over have been written.
* **No restore across an IPL.**  A checkpoint restores in place only in the IPL it was saved in;
  a resume from its package is a run of its own.
* **At most 64 at once.**  Each layer is a snapshot in every overlay's file (its L1 table and
  the clusters no other layer shares) besides the checkpoint's package; a save or fork beyond 64
  is refused until one is deleted.
* **An earlier engine's overlays are not read.**  Overlays written as layer and map files
  (`unitN.ID.cow`, `unitN.ID.map`) by an earlier build are refused, naming them: finish them
  with that build, or remove them to discard them.  Their fold markers (format 1) keep the image
  refused, by phase: a run's (the image untouched) is removed to discard the debugger's writes; a
  fold's (the image half folded) is finished with the build that made it, as removing it leaves
  the image half folded.  A package
  that names such chains (package format 2 with overlays) is refused by name, and an earlier
  build refuses a package of format 3 by its format.
* **The disk writes made after the first save are dropped at the run's end** unless the
  debugger's `disk_writes` says otherwise ([What becomes of the disk writes](#what-becomes-of-the-disk-writes)):
  by default the DASD images stay as they were at that save.  The boot says what the run will
  do in the operator's log when `checkpoints` is set, and the first save says it again --
  in the operator's log and in its reply (the `disk_writes` field; GDB's `monitor checkpoint
  save` prints it under the save).
* **Snapshots under the overlays name the chains.**  While overlays are attached, an archival
  snapshot, a problem package and a stop's kept state freeze each disk's writes so far into a
  layer and name the chains (package format 3), kept as the checkpoints' layers are; a resume
  of one stands on them as a checkpoint's does.  It takes the boot's panel selections, as any
  snapshot.
* **Observers are not rewound.**  Their counters, and the trace and events already written, go
  on from where they stand; a restore is marked in both (`CHECKPOINT RESTORED`).
* A patch undone after a save and then restored over keeps its "undone" entry, although its
  bytes are back.

With the clock on instructions a restored run repeats itself: the same steps, registers and
events from the checkpoint on, every time.

### Layers no package names

A layer stays in its overlay file after the package that named it is gone: a checkpoint's
package removed, or the run directory that held it.  Nothing removes it: that is yours.  When
checkpoints start (the debugger's start) and at a run's end under `discard`, the operator's log
says how many layers the overlays in the checkpoint directory hold that none of the packages
the program can see names, the space they alone take, and the files and layers they are.  It is
information only: a package kept anywhere else (an archive, another disk) may name one of
them, and resuming it needs the layer.

**Removing a layer by hand.**  `qemu-img` reads and edits the overlay files: list a file's
layers (each layer's id is its snapshot id, `layer N` its name), then remove the ones no
package you keep names:

```sh
qemu-img snapshot -l DIR/<session>/disks/unit0.qcow2
qemu-img snapshot -d DIR/<session>/disks/unit0.qcow2 2
```

Only while no run holds the overlay: a run that has it open (its lock file beside it,
`unit0.qcow2.lock`, names the process) writes the file's tables, and a second writer damages
them; a lock file whose process has ended is no hold.  The clusters only that layer held are
freed in the file for its later writes.  A package that names a layer removed is refused when
resumed (`its layer N is gone`), and no later layer takes its id (below).  A file left with no
layer may be removed too, with its note of machines (`unit0.qcow2.machines`); leave its mark
(`unit0.qcow2.overlay`), which keeps the ids it gave.

**What it reads.**  Every package the program can see, each read up to its `manifest.json`
and no further (a checkpoint's machine state follows it; a `.tar.gz` is read through the
host's gzip, stopped there): the packages under the checkpoint directory; the machine's
snapshots (`storage/snapshots`), its sessions' problem packages (`sessions/`) and the state
`init --from` left (`storage/resume.json`), never its `cache/`; and the same of each machine
that resumed a checkpoint over one of the overlay files.  A resumed run writes its layers into
the first run's file and its packages into its own checkpoint directory, so the machine is
named in a note beside the file (`unitN.qcow2.machines`) as soon as `init --from` makes it,
and again by its resume; its directories and checkpoint directory are read too.  It also reads
the overlay markers (`IMAGE.fold`, below) beside the image each overlay lies over and beside
the images of those machines: the layers a fold not yet finished reads (its chain and the
borrowed ones) are named as a package's are, and a file a run's marker names (a run under
`keep` or `new` that has not folded its writes) is not counted.  A package, marker or mark
that cannot be read (a gzip that fails among them) turns the warning into one that says which
layers are named cannot be told, naming the file.

**Which files count.**  Only the overlay files the debugger made: each is marked when it is
made, by a sidecar beside it, `unitN.qcow2.overlay` (JSON: `solstice_overlay` 1 and
`high_water`, the highest layer id it gave).  A sidecar, not a qcow2 header extension: no
`qemu-img` command reads or rewrites it, and it is read without opening the file.  A qcow2
file without one -- a DASD image or an image imported under the checkpoint directory, an
overlay made before overlays were marked -- is not counted.

**Layer ids are never given again.**  A layer's id is its snapshot id in the file.  A new
layer takes the next id above the mark's `high_water` and above every layer the file holds,
written to the mark before the layer is made, so the id of a layer removed (by a checkpoint's
delete, a run's end or by hand) is never another layer's.  The mark outlives its file: when the
file goes whole (a run's end that keeps none of its layers, the end of a fold), the mark stays
beside where it was, and a file made again at that path -- a resume of a checkpoint saved
before the run's first write, whose chain has no layer -- goes on above it.  A package that
names a removed layer -- one kept elsewhere, brought back -- is refused (`its layer N is gone`,
or the overlay is gone), never stood on another layer's disk.  A file without a mark gives the
next id above the layers it holds.  A mark left alone keeps its directory (`DIR/<session>/disks`);
removing it is safe once no package names a layer of its file.

**A dirty overlay is repaired as it opens.**  An overlay a run left mid-update (killed while it
wrote the file's tables, or a write that failed part way: its dirty bit set) is repaired when
it is next opened -- to clear its active state at a resume, or by the run that stands on it --
its refcounts rebuilt from its tables, as `solstice dasd repair` does (and so is one a host
crash left counting clusters short under a clean header); its active state is
discarded on every open anyway, and its layers are what its tables say.  One line in the trace
names the file and what the repair changed.  Only a marked file is repaired so: an unmarked
one is refused with its choices, as a DASD image is, and a DASD image is never repaired without
being asked.

### What becomes of the disk writes

The debugger's `disk_writes` decides what the run's end does with the writes the overlays
hold, the run's last state of every disk (the overlay the run ended on, whichever checkpoint it
was restored to last):

| `disk_writes` | at the run's end |
|---|---|
| `discard` (the default) | the writes since the last checkpoint are removed; the DASD images hold what they held at the first save, and the checkpoints stay resumable with the layers they stand on. |
| `keep` | the overlays are folded into the same DASD images: each sector the run wrote, as it last wrote it.  The checkpoints are removed. |
| `new` (with `disk_writes_to DIR`) | a new machine directory is written in `DIR`, which must be missing or empty: `DIR/chassis.toml` (the machine's declaration without its `[debug]` table, each disk unit's image named `storage/dasd<N-1>.qcow2`), `DIR/storage/sp-nvram.json` (the service processor's store as the run left it) and `DIR/storage/dasd<N-1>.qcow2` for each disk unit, the image with the run's writes over it.  `solstice boot DIR` boots it; the machine's own images are not changed.  The checkpoints are removed. |

`keep` and `new` need checkpoints (`[debug] checkpoints`); `new` into a directory that is not
empty is refused when the debugger starts and again at the first save.  The fold runs when the
run ends, after the last IPL's units are gone.  A folded or written image's generation is the
one the image had at the first save plus one, so a snapshot taken before the first save is
refused against it, and so is a checkpoint or a snapshot whose chains lie over the image (the
manifest's generation).  A run resumed from a checkpoint folds the whole chain it stood on,
the checkpoint's layers and its own; every layer the overlay's file held when the resumed run
opened it stays (the other run's checkpoints, the one resumed and any other, stand on them), its
own go.

The fold is crash safe.  Under `keep` and `new` the first save writes a marker beside each image,
`IMAGE.fold` (JSON: the phase, the process, the image and its generation at the first save, the
new image when there is one, the overlay's directory and name, the unit's geometry, the
layer to fold and the layers another run's checkpoints hold; marker format 2), and the overlays'
files stay until the fold is done.  At the run's end the marker is rewritten to name the layer
(the run's last writes frozen into it, the overlay's file synced), and a new image carries the
same marker while it is written.  The fold rewrites only the clusters the layer holds, from a
layer that never changes, so it can be run again; a new image is written again from the start.
It holds wherever the process is stopped: each marker and generation file is written
to a temporary file that is synced before it is renamed, the directory synced after; the
overlay's file is synced when a layer is frozen, and the image before its marker goes.  What then happens on the next open of the image (by
any boot, of the machine or of the new directory):

* **a fold that was cut short** (the process killed, an image still in use; the
  STOP block's `disks` line says so when the run could not finish it) is finished, and the
  trace says what was written;
* **a run that ended without reaching its end** (killed while running) left its last writes
  unfrozen -- the overlay's active state is no layer -- so the image is refused with a
  message naming the marker: removing `IMAGE.fold` (and the overlay's file it names) discards
  the run's writes, and the image is used as it was at the first save;
* an image written since its overlay was attached (its generation moved), by the run outside
  its overlay or by anything after it, is refused the same way: the overlay cannot be folded
  into it;
* an image that is gone while its marker is there is refused, and no image is made in its place.

Under `new` the run's end writes `DIR/chassis.toml` before any image; when it cannot, nothing is
folded and each image is refused until its marker is removed.

## The display trace

Where did the text on a screen row come from?  The display trace records, for each 5250 write a
twinax display takes, where it came from and what it did:

```sh
solstice debug mymachine screen-trace start --station 0.0 --rows 1..3 --command wtd,clear
solstice debug mymachine continue --wait --timeout 60
solstice debug mymachine screen-trace history --row 2 --station 0.0
solstice debug mymachine screen-trace records --since 0 --limit 16
solstice debug mymachine screen-trace get 7
solstice debug mymachine screen-trace stop
```

In GDB or LLDB: `monitor screen-trace on station=0.0 rows=1..3 command=wtd,clear`, `monitor
screen-trace off`, `status`, `show ID`, `history ROW [P.S]`, and `monitor provenance display ROW
[P.S]`, a row's traced writes, oldest first.

The native equivalent of `monitor provenance display ROW [P.S]` (and of `monitor screen-trace
history`) is `screen-trace.history`: the same request, answered as JSON rather than as lines --
`solstice debug mymachine screen-trace history --row ROW [--station P.S] --limit 32` gives what
the monitor prints (it shows the newest 32; the request's default is 64).  The native
`provenance` request is a different thing: the writers of a tracked real range (see Mappings and
provenance), which the monitor answers as `provenance REAL`.

| request | what it does |
|---|---|
| `screen-trace start` | start the trace, with filters (each optional): `station` (`P.S`, a list), `rows` (`R`, `R..R`), `steps` (`N..M`), `object` (the source object, a list), `command` (`wtd`, `clear`, `restore`, `save`, `wsf`, ... or a command byte, a list) |
| `screen-trace stop`, `status` | stop it; how many writes it saw, recorded and found replaced, its filter and file |
| `screen-trace history` | the writes that addressed or changed a row (`row`, `station`, `limit` 64) |
| `screen-trace records` | the kept records after record `since` (`limit` 16) |
| `screen-trace get` | one record, whole (`record`; its number also in the answer's `record`) |

A record (`id`, `step`, `station`) holds:

* **submit** -- the instruction that rang the command's doorbell: its PC, real address, object
  and offset, label, instruction and disassembly, the registers, SRR0 (a submission made under
  a system call names its caller there), the stack from r1, the back chain (each frame's stack
  pointer and saved return address, with its object, and why the walk ended) and the return
  addresses found on the stack whatever its layout;
* **source** -- where the bus gathered the command's data: each descriptor's real address, the
  effective addresses that map it now, the bytes, the bytes just past the transmitted length,
  and where the datastream sits in them;
* **datastream** -- the TH, RH and 5250 bytes the display took, decoded: each command and order
  with its row, column, attribute and text;
* **diff** -- the rows that differ between the screen before the write and after it;
* **replaced** -- whether a later write replaced the text (a Clear Unit, a Restore Screen, a
  write that paints every row, or one that overwrote the rows), and by which record;
* **bus** -- the command's request id, its completion and the response the controller sent for
  it.

The trace is off unless started, and costs nothing then.  While it runs, every display write is
looked at (one the filters leave out can still replace one they kept) and the selected ones are
recorded: all of them in the session's `screen-trace.jsonl`, the newest 2048 in memory for
`history`, `records` and `get`.  Its limits:

* **"before" is the trace's last view of the screen**: the screen as the trace last saw it, read
  from the displays when it starts and again after a checkpoint is restored, not a record of
  what the operator saw.
* **Only display writes are matched**: the trace follows the 5250 data a display takes; text a
  printer, a TN5250 client or the panel shows is not traced.
* **The back chain stops at a hypervisor-call frame**: a submission made under a system call is
  followed through SRR0 and the stack's return addresses, not through the caller's frames.

## Running a routine without an IPL

To try a hand-written routine on the processor alone -- no bus, no devices, no image -- use the
snippet harness ([snippet.md](snippet.md)).
