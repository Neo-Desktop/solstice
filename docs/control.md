# The control port

A running machine has one control port: the socket its front panel is served on and its
operator's requests are taken on.  The terminal panel (`solstice panel`, `pluginpanel`), the
window, and the `panel`, `media`, `snapshot` and `panic` commands are its clients, and any program
can be one: a script, a manager of many machines, or a panel of its own
(`solstice-as400-panel`, the 9404's control panel, is one: all it shows and all it asks goes
through this port).  This page is the protocol, version 1.

## Where it is

The port is `[listen] control_port` on each `[listen]` address of the machine's declaration
([The listen addresses](configuration.md#the-listen-addresses)): `127.0.0.1` and a port the host
chooses, unless the declaration names others.  While the machine runs, its session names the
port in `control.port`, a line per address:

```text
DIR/sessions/current/control.port
127.0.0.1:40123
```

(`sessions/current` is a link on Linux, macOS and AIX; on Windows it is a file naming the
session, and the port is in `DIR\sessions\<that name>\control.port` -- the client below finds
it either way.)

The file goes when the run ends.  A run killed outright leaves it behind, and the port may since
be another program's: connect only while a run holds the machine's lock, as
`solstice info DIR --json` reports it (`run` is not `null`).  An address of every interface
(`0.0.0.0`, `::`) is reached on the loopback address.

The port asks for no password.  Whoever reaches it can operate the machine: bind it beyond
`127.0.0.1` only on a network you trust, or reach it through an SSH tunnel.  A run whose control
port is bound beyond the loopback address says so in its operator log.

## The lines

Both ways, one JSON object per line, UTF-8, `\n` at the end.  The machine speaks first:

```json
{"hello": "solstice-control", "protocol": 1, "version": "solstice 0.4.0 ...", "machine": "mymachine", "dir": "/home/me/mymachine", "session": "2026-10-11T13-57-13"}
```

A client that does not speak the `protocol` named closes the connection.  Then the machine sends,
as they happen:

* **events**: `{"event": "wire", "line": LINE}`, a line of the front panel's wire, beginning with
  the panel as it stands (the meters' declarations, the latest of each chassis fact, the display);
* **answers** to the client's requests, below.

A client sends requests, each with an `id` of its choosing that the machine's lines about it carry:

```json
{"id": 1, "request": "keylock", "position": "normal"}
```

A request the machine performs is queued for it.  When it takes one, it says so; when it has
performed it, it answers:

```json
{"id": 1, "taken": true}
{"id": 1, "ok": true, "said": ["keylock turned to normal (was manual); the system sees it at its next read of the panel"]}
```

`said` is what the machine said of the request in its operator log.  A request refused, or one
that failed, is answered so, with the reason:

```json
{"id": 2, "ok": false, "error": "control panel power off is not enabled: the keylock is in normal, not manual"}
```

A line that is not JSON, or names no request the machine performs, is answered with `ok: false` at
once (its `id`, or `null`).  Several clients may be connected at once; each gets every event, and
the answers to its own requests.  A client that reads too slowly loses events, whole, never an
answer.

The port has limits, each far past what a client needs:

* a request line is 64 KiB at most.  A longer one is answered with `ok: false` (`id` `null`) and
  the connection closed;
* a client that leaves more than 8 MiB unread and is owed another answer is disconnected;
* 64 connections are served at once.  One more is sent, in place of the hello,
  `{"id": null, "ok": false, "error": "too many connections (64 are served at once)"}` and closed.

## The requests

| `request` | with | what the machine does, and answers |
|---|---|---|
| `status` | | answers at once, `{"id": N, "ok": true, "said": [], "status": {...}}`: the machine's state as data -- `machine`, `dir`, `state` (`booting`, `running`, `standby`, `stopped`, or `paused` while a debugger holds the machine), `step`, `wall`, `keylock`, `ipl_type`, `src` (function 11, or `null` while the panel is dark), `functions` (11 to 19 as posted), `panel_display` (a B10's 2507 on its own code: the sixteen characters its control panel shows), `console` (`port`, `clients`, `station`, `addresses`), `disks`, `optical` (a machine with an optical drive), `tape`, `diskettes` (a System/38's: `location`, `position`, `volume`, `file` of each diskette its drive holds), `printers`, `lan`, `service_processor`, `clock_offset_seconds` (the guest's clock less the host's: 0 unless the operator set the time), `notice`, `version`, and with a debugger enabled `debug` ([Paused by the debugger](#paused-by-the-debugger)). |
| `keylock` | `position`: `manual` or `normal` | turns the keylock; the system sees it at its next read of the panel. |
| `ipl-type` | `type`: `A`, `B`, `C` or `D` | selects the type the next IPL takes (function 02). |
| `cpfunction` | `function`: a decimal string from `0` to `255`, not `2` or `3` | queues one physical service-function notification through SPD; functions 02 and 03 are refused (they are `ipl-type` and `ipl`).  Requires manual keylock, a running physical processor and experimental `panel_services` enabled before IPL. The guest decides whether to handle it; a queued notification is not proof of guest acceptance. |
| `key` | `key`: `select-up`, `select-down`, `enter` or `delayed-off` | one key of the control panel pressed once (about a tenth of a second), after any presses already asked for.  Only a 9404 B10 whose 2507 runs its own code has keys; every other machine refuses.  The answer names what the panel showed when the press was asked for; what the panel does with the key is its own affair, and `status` shows the display that follows (`panel_display`).  Refused in standby (the power switch up is `power` `on`). |
| `ipl` | `type`, `position` (each optional) | function 03, start an IPL: selects the type and turns the keylock first when named; with the keylock in manual the processor stops where it stands (no shutdown) and an IPL of the panel's type starts in the same run.  Refused in any other position, and in standby. |
| `power` | `state`: `on`, `off` or `emergency-off` | the power button.  `on` in standby starts an IPL of the panel's type; `off`, with the keylock in manual, removes the processor's power where it stands (no shutdown).  `emergency-off` is the Unit Emergency switch thrown to Off: the power removed the same way, whatever the keylock's position. |
| `load` | `drive`: `optical` (unless named) or `tape`; `media`: an image's absolute path on the machine's host, or a URL | the medium into the drive (a `load` naming neither is a System/38's Load switch).  The machine fetches a URL and decompresses a compressed disc first, into its cache, as `--cdrom` does: `taken` comes when it starts. |
| `eject` | `drive` | the drive's medium out (a System/38's diskettes: [below](#on-a-system38)). |
| `snapshot` | `reason` (optional), `stop` (`true`: the machine stops once it is taken) | a snapshot between two instructions; answered when its package is written, `"package": PATH`.  Refused in standby: the processor has no state to save. |
| `panic` | `reason` (optional) | the machine stops and writes its problem package; answered once the run has ended and written it, `"package": PATH`. |
| `stop` | | the machine stops cleanly, as SIGINT stops it: `OPERATOR: stop asked on the control port -- stopped cleanly`. |
| `link` | `state`: `down` or `up` | the LAN port's cable pulled out of its wire, or plugged back in: while it is out the link is down, as when the host's interface goes down -- what the port sends is refused and what arrives is lost -- and the port reports it as it reports the interface's own link loss.  Plugged back in, the interface's own link state holds again.  Refused when the port has no wire. |

### On a System/38

A System/38's operator/service panel has no keylock, no IPL type selector and no control panel
functions: `keylock`, `ipl-type`, `ipl` and `cpfunction` are refused, the answer naming its
controls.  Its own requests:

| `request` | with | what the machine does, and answers |
|---|---|---|
| `switches` | `left`, `right`: one hex digit each; `maintenance`: `true` or `false` (each optional, one at least) | sets the two rotary switches and the maintenance mode switch.  Setting them does nothing by itself, but for ending the Lamp Test or Present Fault/Search when a rotary switch moves to another position, which the answer says (`; the lamp test ends`, `; the fault search ends`); the system reads them at its next read of the panel, and Load and Power On act on them. |
| `load` | (no `media`, no `drive`) | the Load switch, with the system's power on: the left switch's function.  6 CPU Stop: processing stops (Manual on, Run off) until 7 CPU Start and Load; 1 Alt IMPL Abbr, 2 Alt IMPL, 4 IMPL Abbr, 5 IMPL: the processor stops where it stands (no shutdown) and that IMPL starts in the same run, asking for the address regeneration when the right switch is at C; 8 Save/Restore with the right switch at 0 Normal: Eject Diskette, the system reset where it stands (no shutdown, main storage cleared) until Load at an IMPL position, the diskette in the drive station returned to its place ([s38.md](s38.md#eject-diskette)); 3 Enable with the right switch at 4 Force Pwr Off: the system's power removed where it stands, as `power` `off`.  3 Enable with the right switch at B Lamp Test: the panel shows every light lit until a rotary switch is moved, with the power on or off.  3 Enable with the right switch at 8 Present Fault/Search: no power fault is recorded, so condition indicators 10-15 come on (every fault shown) until a rotary switch is moved, with the power on or off.  9 Dump MS with the right switch at C, the rotary switch shutdown: refused: the microcode on an installed disk does not start the task that acts on it (likely a function of the 5382 system unit).  Ignored with both switches at 0 Normal; any other setting is refused (not modelled).  But for the Lamp Test and Present Fault/Search, refused with the power off. |
| `power` | `state`: `on`, `off` or `fail` | `on`: Power On in standby, the IMPL the rotary switches select (both at 0 Normal: the IMPL and the normal IPL from the disk).  `off`: the system's power removed where it stands (no shutdown); a run `plugin` began stands by, one `boot` began ends.  `fail`: the utility power interrupted and back: the power goes where it stands as at `off`, and with the Auto-IMPL switch on and the machine's Auto-IMPL function enabled the system IMPLs by itself in the same run, as the Auto-IMPL ([s38.md](s38.md#the-auto-impl)); otherwise as `off`. |
| `auto-impl` | `state`: `on` or `off` | the Auto-IMPL switch.  Turned off, the machine's Auto-IMPL function is disabled with it. |
| `load` | `drive`: `diskette`; `location`: `M1`, `M2` (the magazines), `M1.1`-`M2.10` (a magazine's slot), `S1`, `S2` or `S3` (the I/O slots); `media`: an absolute path on the machine's host | the place's diskettes changed: everything it held out, and in its place, for a magazine, the ImageDisk files (`.imd`) of the directory `media` names (in name order, or by the slot each name begins with) or the one file it names, alone in slot 1; for a slot, the one file `media` names.  The system writes to those files.  The change is kept in `storage/diskettes.json` for the next boot.  The system is not told; its next operation finds the drive ready ([s38.md](s38.md#changing-diskettes)).  Refused, changing nothing, when a file is not an ImageDisk file or cannot be read, when another run has a writable file in its drive (its lock is held) or this drive has it in another place, or when a writable file's directory takes no new file. |
| `eject` | `drive`: `diskette`; `location` | the place's diskettes out: a magazine, a magazine's slot or an I/O slot. |

The diskettes the drive holds are in the session's `media.current`, as `solstice media DIR
status` shows them.  The control port is the running machine's: with none running, `solstice
media DIR --diskette load` and `eject` change `storage/diskettes/` itself, for the next boot.  `status` adds `s38_panel`: `left` and `right` (one hex digit each) with `left_name` and
`right_name` (the positions' names, as the Operator's Guide SC21-7735-03 names them),
`maintenance`, and `lights`: `control_supply`, `checks` (those of `power`, `thermal`, `sca`,
`machine` lit), `indicator` (the sixteen condition indicators as four hex digits), `run`, `io`,
`manual` ([s38.md](s38.md#the-operatorservice-panel)).  The front panel's wire carries the same
as its `MACHINE| s38` line.

## Paused by the debugger

A run whose `[debug]` table names a debugger endpoint ([debugger.md](debugger.md)) adds `debug` to `status`:

```json
"debug": {"state": "paused", "client": "gdb", "access": "checkpoint", "reason": "breakpoint", "step": 2500000, "pc": "8000000000400200"}
```

`state` is `running` or `paused`; `reason`, `step` and `pc` are the pause's, as its stop record
gives them ([Stop records](debugger.md#stop-records)), and only while paused; `client` is the
controlling client's name, `null` with none attached.  While the debugger holds the machine,
the machine's own `state` is `paused`: no instruction runs and the instruction clock stands, but
the port, the panel and the console's listeners still answer, a snapshot is taken where the
pause stands, and `stop` and `panic` end the pause and the run as they end a running one.

## A client in a few lines

```python
import json, os, socket

machine = "mymachine"
current = os.path.join(machine, "sessions", "current")
# a link to the session (Linux, macOS, AIX), or a file naming it (Windows)
session = current if os.path.isdir(current) else os.path.join(machine, "sessions", open(current).read().strip())
host, port = open(os.path.join(session, "control.port")).readline().strip().rsplit(":", 1)
f = socket.create_connection((host.strip("[]"), int(port))).makefile("rw")
hello = json.loads(f.readline())
f.write(json.dumps({"id": 1, "request": "status"}) + "\n")
f.flush()
for line in f:
    message = json.loads(line)
    if message.get("id") == 1 and "ok" in message:
        print(message["status"]["state"], message["status"]["src"])
        break
```

`solstice panel DIR --raw` prints what the port says, line for line.
