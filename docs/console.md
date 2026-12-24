# The console and the front panel

## The display

The system's console is a twinax 5250 display station at port 0, switch setting 0 of the 266C
workstation controller, any station of the display catalog (a 3477 model FC in the examples).
A machine may declare more displays beside it, each at its own port and on its own TN5250
listener ([The twinax stations](configuration.md#the-twinax-stations)); everything below holds for
each of them, and the run-watching parts -- the logo panel, the console's read, the front panel --
are the console's alone.  The
controller (`crates/solstice-iop`, the 2746 workstation IOA) takes every 5250 write the system
sends, and the display (`crates/solstice-devices`, `Display5250`) decodes it into its screen:
24 x 80, or the station's alternate presentation space, 27 x 132, after a Clear Unit Alternate.
The display is one generic 5250 driver.  What differs between stations is data, the station's
row of the catalog: the device type and model it reports, and whether it has the 27 x 132
space; nothing in the driver or the controller tests a station by name.  The display answers
the commands a terminal answers itself -- the Write Structured Field query (with its own device
type and model), Read Screen, Save Screen and Restore Screen -- from its own screen and
regeneration buffer.

A 24 x 80 station has no alternate presentation space.  SA21-9247-06 (2-10) has a station
reject Clear Unit Alternate with a negative response: sense 10030101 when the station does not
support the alternate display mode, 10030105 when the command's parameter byte is neither 00 nor
40.  A rejected command changes nothing and the rest of its write is not applied (the commands
before it stand).  The controller carries the display's rejection to the system as the SNA
negative response, built as below, in place of the +RSP a definite-response write would
otherwise get: one request, one response.  The write is not sent to the TN5250 client; the
client is repainted with the display's screen, and the operator log says which station
rejected what, with the sense code.

### Text Assist

OfficeVision/400's editor writes in the 5250 text data stream, "WP mode": Write Structured Field
class `d9`, types `30` to `3b` (IBM 5494 Remote Control Unit Functions Reference, SC30-3533-04,
"Text Support Data Streams").  The document is sent as line records, not as a format table, and
the CONTROLLER edits it locally -- insert, word spill, tabs to the scale line's stops, the text
keys -- until an aid key answers `d9 32` Read Text Screen with the lines the operator changed.
In this machine the editing is the TN5250 client's (a client sends records, never keystrokes, so
only it can), and a station takes the text data stream only when its declaration says its client
does Text Assist (`text_assist = true`, [the twinax stations](configuration.md#the-twinax-stations)).

**A station with Text Assist** keeps what the controller answers for the client from:

* the definitions as the system sent them -- the text screen format (`d9 34`, which puts the
  station in WP mode), the scale lines, the special characters, the pending operations, the Fake
  DP keys -- and the last line record written to each row, painted on its row;
* the controller's four tables, the audit window, the command keys, the operator error messages
  and the pitch table (`d9 30`, `31`, `39`, `3a`), each in its primary- and secondary-language
  copy and with SC30-3533-04's ID rule (an ID matching the table held is discarded, `ff` empties
  both).  The system sends them before any text screen exists.

`d9 32` Read Text Screen is an operator read: the controller holds the client's answer for it,
as for Read MDT Fields, and passes it to the system as it is -- the cursor, the aid and the
response's `d9 32` structured field.  The lines the answer carries become the rows' own, so a
Save Screen or a repaint shows what the operator typed.  A Save Screen in WP mode is answered with
a Clear Unit and one Write Structured Field that rebuilds the text screen, definitions and lines,
which the Restore Screen replays; a client that attaches mid-edit is sent the tables, the text
screen and the Read Text Screen, and is in the edit with the system.  The system request line and
a message on the error line are drawn over the text screen, which stays.

A Read Text Screen arms the read wherever its `d9 32` sits in the last Write Structured Field of
the write, whatever its flag bytes.  A line record for a row off the screen is neither painted nor
kept.  A Save Screen in WP mode whose image would not fit the system's Save buffer (6,142 bytes)
is rejected with sense 10050110, a value no reference gives for it, and saves nothing.  A snapshot
keeps the text screen and the tables (the bus state from version 4); whether a station does Text
Assist is its declaration's, read again when a run resumes, so a station declared without it
resumes in DP mode, and so does every station of a state saved before version 4.

The DP/WP rules are the IBM twinax workstation IOP's (its WP-mode command table and its two
structured-field dispatch tables): in WP mode Write To Display, the field reads, Roll, Read
Immediate, Copy-to-Printer and Write Error Code to Window are rejected with sense 1005011B; in DP
mode `d9 32`, `33`, `35`, `36`, `37` and `3b` are rejected with 1005011C (the four tables and
`d9 34` are valid in both); `d9 38` Pending Data, which only a station sends, is 10050111.  Clear
Unit, Clear Unit Alternate and Clear Format Table end WP mode.  A Write Structured Field carries
one or more structured fields back to back, and the editor's first screen is one such command:
a field is taken by its length while the bytes after it read as another field of class `d9`
whose length fits (a Write Text Screen of `x'046E'` bytes opens with the `04` of an escape).

**A station without Text Assist** rejects `d9 32` with sense 10050121, the code IBM Host On Demand
sends when it refuses the field, and takes the other text fields as before.  The system takes
that negative response and ends the editor with "Internal error occurred."; the editor's menu
sends `d9 30` with a definite response, and a negative response to that one ends the program in a
function check (CPF24BC, unmonitored by QOERT), so it is not rejected.  The rejection does not
depend on the client: tn5250 answers the text fields with a Query Reply (which is never
forwarded, below), and Host On Demand's refusal of a definite-response one comes after its +RSP.
`CHGOFCENR WRDPROC(*ADAPTED)` gives such a user OfficeVision/400's editor for ordinary displays.

The TN5250 client is a mirror of that display.  Each write the display takes is sent to every
attached client (RFC 1205 framing); a client that attaches later is sent the display's current
screen, built by the display, so it never starts from a fragment.  Status screens (writes that
owe a definite response and hand the station no send direction: the "Running IPL Step" screens
of a manual IPL, the install's progress messages) go to the client as they come, every one, as a
real station shows each.  Their read is not sent: the write gave the station no send direction,
so it cannot answer (SA21-9247-06 2-7), and a TN5250 client that is sent a read unlocks its
keyboard whatever the read's control character says.  The keyboard stays locked until the system
writes a panel that unlocks it, as IBM's controller code keeps it.  The screen a client attaches
to, or is sent at a BIND, leaves the keyboard locked while it is locked.

A client can refuse a write the display took: a command it does not implement, which Host On
Demand answers with sense 10050121.  It says so with a record whose GDS header carries the ERR flag (RFC 1205), and that
record is never a keystroke.  The controller carries it to the system as the SNA negative
response a real station's rejection would be -- the write's own TH, RH `87 90 00` for a
normal-flow write, the sense code, then the first three bytes of the write -- and the system
decides what follows.  The rejection names no write, so the console names the last of the
system's writes it relayed to that client, by step, and the controller answers that write -- not
one the system made since, which the client may never have been sent.  Only an
exception-response write can be rejected: one that asked for a definite response has had its
+RSP already, and a second response to one request is not sent.  Only the first rejection counts
(a second attached client refusing the same write sends nothing more), and one that names a write
the controller no longer holds (it keeps a station's last eight, and forgets a session's writes
when the session ends) is logged and goes nowhere.  Nor does a rejection of a frame the console
built itself -- the screen image a client is sent when it attaches or for a repaint, the prompt
below, a Restore Screen's stand-in: the console records it as a finding, naming the last system
write that client was sent, and the system is never told its write failed when the client never
refused it.  A rejection that crossed one of those frames on the wire is the one case this
cannot tell apart: the finding says so.

With `SOLSTICE_DEBUG_CLIENT_QUERY` set, the console also sends each attaching client a Query of
its own and logs the client's Query Reply, as evidence for the display's own.  A Query Reply from
a client is never forwarded, asked for or not.

Save Screen and Restore Screen are the display's.  The display answers a Save Screen with its
own image of the screen, which the system keeps and sends back in the Restore Screen that
follows (F1 help, F19 messages and other screens opened over the current one use the pair).  A
client is not sent the Save Screen -- it would answer with an image in its own format that no one
asked for -- and in place of the Restore Screen it is sent the display's screen, since the
restored image is the display's, which the client never produced.

### System not available

A 5250 station keeps a "system available" indicator that its controller sets: on while the
station is up and an LU-LU session is bound on it -- while the host can write it -- and off
otherwise.  The display keeps the state and the controller sets it (a DACTLU ends the LU-LU
session with the SS-LU one, SA21-9247-06 2-31).  While it is off the station draws its cursor in
the upper-right corner, row 1 of its last column, as real 5250 stations do when no controller
has contacted them -- an observation of the stations, not something the functions reference
describes; once it is on, the cursor is where the system last put it.  The operator log records
each change of the indicator.

A TN5250 client draws its own status line, and the 5250 datastream cannot set the client's
"system available" symbol, so the console renders the state instead.  While no controller serves
the station -- from power-on to the first BIND, and while the system is powered off -- a client
is shown one line on the bottom row of a blank 24 x 80 screen, from the
left edge: a turning spinner in column 1, then "System not available" in reverse image and the
reason after a dash (`- starting`, `- varied off`, `- deactivated`, `- station down`; no dash
when there is none), with the cursor at row 1, column 80.
The keyboard is locked, the one indicator the datastream drives, which the client shows as
input inhibited.  It is the console's picture for the client, never the display's: the system
does not see it.

A session that ends while the system runs -- an UNBIND, a DACTLU, a station down -- clears the
station, as IBM's controller code clears its station: the display's screen is blanked and its
keyboard locked, and the client is sent the same (a Clear Unit and a Write To Display with control
bytes `20 00`), with no prompt.  The system's next write lands on the blank screen: OS/400 V1R1
ends the console's session before "Installing data base files in library QSYS." and writes that
status line alone on the cleared screen; a manual IPL's hand-over from the licensed internal code
to the operating system shows a blank screen until Sign On.  A session that ends while nothing of
the system's has been written shows the prompt as before.

The BIND that turns the indicator on retires the prompt, and the client is sent the display's
screen as it is -- blank until the system writes it -- with its cursor where the display has it.
A write while a session is bound is ordinary output, a write that blanks the screen included.
A resumed run shows each client what the state says of its session: a station whose session was
bound is sent the display's screen at once, one whose session was not is shown the prompt with no
reason (the state keeps none), and one whose session the run had not yet reported shows
`- starting`.
The prompt follows the session state exactly, with no delay, so a system that deactivates the
console and binds it again while it configures its devices during an IPL (a DACTLU and a BIND
under a second apart) shows it briefly every time.  A write that arrives while nothing is bound
would be hidden by the prompt: it is shown instead, and the run's log records it as a FINDING.
Keys pressed while the prompt shows go where they always go: the controller holds or refuses
them.

### The client's terminal type

The display station's variant forces the client's.  When a TN5250 client connects, the machine
asks it for its terminal types (RFC 1091's TERMINAL-TYPE option, walking the client's list) and
serves it only if it announces the station's own, `IBM-<type>-<model>` as RFC 1205 spells it:
`IBM-3477-FC` for a 3477 model FC, `IBM-3179-2` for a 3179 model 2 (the station's `device`;
configuration.md, [The twinax stations](configuration.md#the-twinax-stations)).  Upper and lower
case are the same name.  Nothing else is accepted, not even a type that could show the same screen: a
27 x 132 client of a 24 x 80 station is refused too, so every client mirrors the station as it
is.

A client of another type, one that declines the terminal-type option and one that announces
nothing are shown a 24 x 80 panel with the keyboard locked, naming the station's terminal type
and what the client announced, for as long as they stay connected: the link never closes them,
so the panel stays up until the client disconnects.  What such a client sends is discarded, and
each record it sends is answered with the panel again.  A refused connection is never counted as
a client and is sent no panel of the system's; the operator log records it, naming what the
client announced, and records when it leaves.  Each client negotiates for itself.

Every TN5250 client has a setting for the terminal type (or display type) it announces; set it
to the station's, `IBM-3477-FC` for a 3477-FC.  A 3476-EA station's type, `IBM-3476-EA`, is not one RFC 1205
lists, so a client offers it only when told to (tn5250: `env.TERM=IBM-3476-EA`).

## The keys

A keystroke is the client's 5250 inbound record: the cursor row and column, the AID (Enter,
F1-F24, Page Up/Down, Clear, Help, Print, PA1-PA3) and every modified field.  The controller
delivers it to the system when the system has a read queued for the station.  With no read
queued the controller holds the aid pending, as a 5250 station does, until a read arrives
(SA21-9247-06 2-119).
A Read Input Fields (`04 42`) is answered by the display, not by the client's record as it
comes: the client's keying goes into the display's screen, and the answer is every input field
in the format table, in order, hidden and bypass fields included (SA21-9247-06 2-6).  A client
reports only the fields it sends, and the system reads the answer by its own field widths.
When the system takes a read away (a retract, the station going down, an UNBIND) any keystroke
still waiting for it is discarded, and the operator log says so.

Two keys carry no aid record and are honoured with the keyboard locked:

* **Sys Req** opens the system request line on row 24; type a message (or nothing) and press
  Enter to send it on the SS-LU flow (SA21-9247-06 2-127).  This is the way out of a job that
  holds the display (the System Request menu).
* **Attn** sends the host a Signal (request to send, SA21-9247-06 2-33).

The operator log names every keystroke (OPERATOR events) and what the controller did with it.

## What the operator log says about a panel

Each panel the system draws is a CONSOLE event: the title from row 1 (after the eight-character
panel id), a percentage or an elapsed time the panel shows, the target disk on the disk
selection panels, and whether the panel arms a read (it is waiting for the operator).  The AS/400
logo panel -- the language feature panel that follows the licensed internal code's IPL from the
install disc -- is named as such; it is recognised by its panel id.  The STOP block names the
last panel.

## The front panel

The service processor drives the front panel: the system hands it a system reference code
(SRC) -- nine words, function 11 first -- and the panel shows it.  Every SRC that changes the
panel is an SRC event in the operator log: its kind names who posted the code, and its text is
the code itself, then each later word that is not zero, raw, in the function that shows it:

```
SRC LIC  C6004031  [front panel]
SRC OS   C9002810  fn12 00000060  [front panel]
SRC      XXXXXXXX  fn13 XXXXXXXX  [front panel]
SRC      cleared  [front panel]
```

Who posted it is read from the code's first two characters: a status, intervention or error
code (first character A to D) whose second character is 5, 6 or 8 is the licensed internal
code's, 9 the operating system's; any other code is a plain `SRC`.  `cleared` is the system
clearing the panel, logged every time: the panel is blank until the next code.  The front
panel's wire (`PANEL|`) carries every word, zeros included.  The machine does not otherwise
interpret a code; the system's own service documentation says what each
one means.

The service processor also keeps the battery clock the system reads at IPL (it advances with
the machine's time of day and keeps what the system sets), and performs the power-off the system
requests (PWRDWNSYS): the run then stops with the class GUEST.  It performs the IPL the system
requests as well (a power-down with a restart, the IPL that ends a licensed internal code
install): it keeps the IPL type the system writes to it, cycles the processor's power and starts
the IPL in the same run (running.md, [`solstice boot`](running.md#solstice-boot)).

### The panel's window

A 9401's control panel is a keylock, the function buttons and a display: function 01 shows the
IPL type and the mode the keylock selects, function 11 the SRC, functions 12-19 its other
words; the processor and the storage units have activity lights beside it.  The machine serves
the same on its control port (a TCP port on each `[listen]` address, named in `control.port` in
its session; [control.md](control.md)), and `solstice boot` opens a window on it whenever
a display is reachable (`--no-panel`: none; `solstice panel DIR --window` opens one on a
machine already running, `solstice panel DIR` draws the panel in the terminal, `--raw`
prints what the control port says instead; running.md, [The front panel](running.md#the-front-panel)).
On a host that uses no window toolkit -- AIX and IBM i -- the panel is the terminal's
alone and `--window` is refused, saying so.  The keylock
and the IPL type are the service processor's: `boot` sets them from its command line (the run's
configuration banner says so), and `plugin` and `pluginpanel` begin with what its store kept.
In the terminal (`solstice pluginpanel DIR`, `solstice panel DIR`) the panel's keys work the
control panel: `p` the power button (on from standby; off asks first), `k` the keylock to its
other position, `i` the IPL type to the next (A, B, C, D), `3` function 03 (asks first), `f` a
function by its number (two digits, Enter: the CISC machine's install asks for 24); `l` and
`e` load and eject a disc, `t` and `u` a tape cartridge, `s` stops the run, and `q` quits the
panel (under `pluginpanel`, whose panel the run is, it stops the machine).

* **The readout**: function 11 on a 7-segment VFD row, the instruction count it was posted at,
  and functions 12-19 when the system sent them.
* **The activity meters**: ten-lamp bars for the processor (instructions retired per second),
  the DASD and the optical unit (bytes served per second), the LAN port when the chassis declares
  one (LAN IN and LAN OUT, frames taken from and put on its wire per second), the printer when
  one is declared (print data taken per second, the jobs and pages printed beside it) and the
  bus (op-ends), each with a
  lamp that blinks per operation and a peak-hold; cells for the interrupts, the faults and the
  console's traffic (bytes, panels, keystrokes, and whether a read is waiting for the operator).
* **The chassis**: the machine's directory, the run's state and instruction count, the console
  -- the declared display station (`3477-FC`, its `device`), the TN5250 address and port and
  the clients attached -- the disk units (`6606-050`, the type the declaration names), one row
  for the units whose images share a directory, with an activity lamp for each unit that lights
  as it reads and writes (`6718-050 x8`, LOCKED; the directory too unless it is the machine's;
  a unit elsewhere with its own image), the disc in the
  drive (with LOAD and EJECT, the same request `solstice media` makes; the tape unit's cartridge
  with LOAD, SCRATCH and UNLOAD), each printer (its twinax address, device and output folder;
  lit while a writer holds it), the LAN port
  (its TAP interface, MAC address and link: up, DOWN, the adapter FAILED, the wire ENDED), the
  service processor's serial and model, and the guest's clock (CLOCK: the service processor's
  battery clock, the host's clock plus the offset the operator set, if any).  When the two differ
  by a second or more, the host's clock is the row below it (HOST), with the guest's offset.

The window's title is `<machine> - 5250 console <address>:<port>` (the console's port, on
each `[listen]` address); the run's window closes when the run ends (one
killed outright leaves it up, showing ENDED).  The wire is one line per event -- `PANEL|` a display (`PANEL| step N clear` when the system
clears it: the code goes blank), `ACT| M` a meter's
declaration and `ACT| S` a cumulative sample, `MACHINE|` a chassis fact -- and a viewer that
attaches late is sent the meters' declarations, the facts and the code on the panel first.  No
viewer can slow the machine: one that falls behind loses lines, and the machine does not notice
one arriving or leaving.
