# A 5250 display session: behavioural specification (v0.11)

This specification describes, as behaviour only, what a 5250 display station and its
controller do together between a TN5250 host and an operator: how host records change the
screen, how keys change it, and what records go back.  It was written so that a 5250 display
session can be implemented by someone who has never seen any IBM program code, and it is
published for anyone who writes or tests a TN5250 client or a 5250 display model.

It is a working document, kept in the order it grew: sections 1-12 are the first edition, and
each later section is a batch of observations that **rules over the sections before it** where
they differ (the batch says so).  A reader after one rule should search the later sections for
it first.

## 0. How to read it

1. **Sources.**  This document; the conformance vectors beside it
   ([5250-vectors/](5250-vectors/README.md)); IBM's public manuals *IBM 5250 Information Display System
   Functions Reference Manual*, SA21-9247-6, and (from section 21) *5494 Remote Control Unit:
   Functions Reference*, SC30-3533-04; RFC 1205, RFC 2877 and RFC 4777.  Nothing of the books
   is reproduced here; they are cited by topic.
2. Every statement carries a grade:
   - **BOOK**: stated by SA21-9247 or an RFC.  Where this document is silent, the book rules.
   - **OBSERVED**: seen from outside on the reference (item 6): a controller's program and a
     display station driven as a black box (bytes in, keys in, screen and bytes out).  The
     vectors are these observations, verbatim.  Where the book and an observation differ, the
     observation rules and the difference is noted.  OBSERVED always means **OBSERVED on the
     2661** of item 6: a property of that controller level, not of 5250 as such.
   - **CHOSEN**: a decision of this specification (interfaces, file formats).
3. No code, listing, address, table or internal name of any IBM program appears here, and
   none may be added.
4. The text speaks to an implementer ("your list") and answers numbered questions (Q1,
   Question 29 ...): it was written in rounds, an implementer asking and an analyst answering
   with new observations.  The question list itself is not part of this document; each answer
   states what was asked and the rule that answers it.
5. Five vectors the text names are not published, because they replay screens of real
   systems: `r01`-`r04` and `b47`.  What the text says was observed in them stands.
6. **The reference.**  Every observation was made on IBM's 2661 twinaxial workstation
   controller running its own licensed internal code (the load OS/400 V3R2 sends it), in
   solstice's model of the 2661 card, with solstice's model of a display station behind it:
   a 3179-2, and a 3180-2 for the wide vectors and c05.  The Query reply (p17) gives
   controller class `0001`, level `03 01 00`.  "The reference display" and "the reference
   controller" in the text both mean this pair.
   - The keyboard, type-ahead and refusal rules (sections 6-8, 13-15, 19, 22 and 23.2) are the
     2661's.  A later controller may differ, and the 5494 does where 22.7 lists it.  A client
     that follows SC30-3533 where the 2661 differs is following another controller level, not
     breaking 5250.
   - What a message line or a byte below `40` looks like on the screen (16.1, 23.2.12-13, 24)
     is the station model's, which follows the books.

## 1. What is modelled

One display session with a 24 x 80 presentation space.  (27 x 132, double-byte characters,
printers and the enhanced user-interface structured fields are out of scope for v0.1.)

### 1.1 State (CHOSEN names, BOOK content)

- **Screen:** 24 rows x 80 columns, one byte a position.  `00` is a null.  `20`-`3F` is an
  attribute byte: it occupies its position, shows as a blank, and governs how the positions
  after it are shown (BOOK, display attributes).  Any other value is an EBCDIC graphic.
- **Cursor:** row 1-24, column 1-80.
- **Format table:** the input fields defined by the host, each with its start position (the
  position after its leading attribute), length, field format word (FFW, 2 bytes) and any
  field control words; plus the Start of Header data (BOOK, Start of Header order).
- **Keyboard state:** one of
  - *unlocked*: keys are processed;
  - *locked*: the host has not unlocked the keyboard, or an AID key was sent; "input
    inhibited" shows.  Keys are held, not acted on (type-ahead, section 6.7);
  - *operator error*: a 4-digit code shows on the error line, "input inhibited" shows, and
    only Reset (and Help) act (BOOK; OBSERVED p03, p12);
  - *system request*: the system request line is open (section 8).
- **Insert mode:** on or off, with its own indicator (OBSERVED p13).
- **Pending read:** none, or the read command the host's last record ended with.
- **Error line:** row 24 unless the Start of Header names another row (BOOK).

### 1.2 What can be seen (CHOSEN; this is what vectors check)

`cursor`, `inhibited` (section 6.9), `insert`, every screen row, and each record sent to the
host.

At power-on, before any host record: the screen is nulls except the attribute `20` at (1,1);
the cursor is at (1,2); the keyboard is locked but `inhibited` reads 0 (OBSERVED p17).

## 2. The TN5250 side (BOOK: RFC 1205)

- Telnet options BINARY, END-OF-RECORD and TERMINAL-TYPE are negotiated; the terminal type is
  `IBM-<type>-<model>` (for this engine `IBM-3179-2`; see section 9 for what the Query Reply
  says).
- Each record is `LLLL 12A0 0000 04 FFFF OO` + data, then IAC EOR; `LLLL` counts the header
  and the data; a data byte FF is doubled on the wire.
- Host opcodes: 01 Invite, 02 Output only, 03 Put/Get, 04 Save screen, 05 Restore screen,
  06 Read immediate, 08 Read screen, 0A Cancel invite, 0B message light on, 0C message light
  off.  The data of 02/03/04/05/06/08 is a 5250 data stream as in section 3; the commands in
  the data, not the opcode, decide what happens.
- OBSERVED on real hosts (an OS/400 V3R2 TELNET server and a later release's):
  - writes that end with a read command arrive as opcode 03; writes with no read as 02;
  - the host sends the 5250 Query (section 9) only after the user has signed on, as opcode 03,
    and follows the reply with further structured fields as opcode 02;
  - 0C (message light off) arrives with no data right after sign-on.
- Records to the host: flags `0000` opcode 00 for an operator's record; flags `4000` with no
  data for the Attn key; flags `0400` for the system request line's text (section 8); flags
  `8000` with a 4-byte code for a host record that was refused (section 10).
- A host record that arrives while a read is pending and the operator has not answered
  cancels that read first; the record is then processed normally.  No record goes to the host
  for the cancelled read (OBSERVED: every vector that sends two `host` steps in a row).

## 3. Host data: commands (BOOK unless marked)

A record's data is a sequence of commands, each introduced by ESC (`04`).

| code | command | notes |
|---|---|---|
| `40` | Clear Unit | screen to nulls, format table cleared, keyboard locked, cursor to row 1 column 1 per BOOK (*superseded by 13.3: the cursor goes to (1,2)*).  OBSERVED: afterwards position (1,1) holds the attribute `20`, and every later screen keeps it unless overwritten (all vectors: row 1 starts `20`) |
| `50` | Clear Format Table | fields forgotten, screen kept |
| `11` | Write To Display | two control bytes, then orders and data (section 4) |
| `21` | Write Error Code | section 7.3 |
| `52` | Read MDT Fields | two control bytes; section 6 |
| `82` | Read MDT Alternate | as `52`; BOOK says how nulls inside a field differ |
| `42` | Read Input Fields | two control bytes; section 6.2 |
| `72` | Read Immediate | section 6.3 |
| `62` | Read Screen | section 6.4 |
| `02` | Save Screen | section 6.5 |
| `12` | Restore Screen | section 6.5 |
| `23` | Roll | BOOK; no vector yet |
| `F3` | Write Structured Field | section 9 (Query); others are answered as section 10 |

### 3.1 Write To Display control bytes (BOOK; OBSERVED where a vector is named)

- First byte, bits 0-2: what to do to the fields before writing (reset MDT flags, null
  fields: the eight combinations in BOOK).  OBSERVED p26: `40` resets every field's MDT, so a
  following Enter sends no field.
- Second byte: BOOK names each bit (cursor not moved, reset blinking cursor, set blinking
  cursor, unlock keyboard `08`, sound alarm, message waiting off/on).
  OBSERVED p25: with second byte `00` and no read the keyboard stays locked (`inhibited 1`);
  a later Write To Display with `08` unlocks it (`inhibited 0`).
- A read command (`52`, `82`, `42`) unlocks the keyboard too (BOOK; every vector).
  *Superseded by 13.14: a bare read command does not unlock it.*
- At the end of a Write To Display that held no Insert Cursor order, the cursor is at the
  first position of the first input field that is not bypass, whether or not the keyboard is
  unlocked (OBSERVED p01: (3,11); p24: the bypass field at row 12 is skipped, cursor (14,31);
  p25: locked, cursor (3,11); the real Sign On, r01: (6,53)).  With no such field it is at
  (1,1) (OBSERVED r02).

## 4. Orders inside Write To Display (BOOK unless marked)

| code | order | bytes after it |
|---|---|---|
| `01` | Start of Header | length, then that many bytes: BOOK (flag, resequence, error line row, command key switches) |
| `02` | Repeat to Address | row, column, character: fill from the current address through that address |
| `03` | Erase to Address | row, column, attribute-type list length and list |
| `11` | Set Buffer Address | row, column |
| `13` | Insert Cursor | row, column |
| `14` | Move Cursor | row, column |
| `1D` | Start of Field | FFW (2 bytes, first byte's top bits `01`), optional field control words (2 bytes each, top bit `1`), the leading attribute (`20`-`3F`), length (2 bytes) |

- Data bytes go to the current address, which then advances; after row 24 column 80 it wraps
  to row 1 column 1 (BOOK).
- Start of Field writes the attribute at the current address; the field begins at the next
  position.  A field may run past the end of a row onto the next (OBSERVED p28: a 10-position
  field from (3,77) continues at (4,1)).
- A Start of Field whose position already starts a field of the format table redefines that
  field (BOOK).
- An order the display cannot carry out ends the record there: what was written before it
  stays, the keyboard is left inhibited, and the host is sent the negative response of
  section 10 (OBSERVED p23: a malformed sequence after a Start of Header gave code
  `10 05 01 10` with rows 2 and 4 already written).

## 5. Field format words (BOOK; each line OBSERVED in the vector named)

First FFW byte: `40` base; `20` bypass (no entry, skipped by field advance: p24); `10` Dup
enabled; `08` MDT set by the host (p26: such a field is sent on the next read though nobody
typed); low three bits the shift/edit type:

| type | meaning | observed |
|---|---|---|
| 0 | alphabetic shift | any character (p01) |
| 3 | numeric only | a letter: error 0009 (p03) |
| 5 | digits only | a letter or `-`: error 0024 (p10, p04) |
| 7 | signed numeric | digits; the last position is the sign position and takes no key.  Field- right-adjusts the digits, shows `-` in the sign position and exits; Field+ / Field Exit leave it blank (p04).  Sent to the host WITHOUT the sign position: a negative value has the zone of its last digit changed to `D` (`f1 f2 d3` for 123-), preceded by blanks (`40`) for the leading fill |
| 1, 2, 4, 6 | BOOK | no vector yet |

Second FFW byte: `80` auto enter (filling the last position sends the Enter record at once:
p07); `40` field exit required (a data key after the last position: error 0018; the field is
left with Field Exit: p05); `20` monocase (letters shown and sent as capitals: p09); `08`
mandatory enter (BOOK); low three bits: `5` right adjust, zero fill (Field Exit after "12" in
5 positions gives `00012`: p08; Field Exit on an untouched one leaves it empty and sends it
empty), `6` right adjust, blank fill (BOOK), `7` mandatory fill (leaving a partly filled field
by Tab, or pressing Enter with one partly filled: error 0014, and for Enter the cursor is put
at that field's start: p05, p06).

## 6. Keys

Key names used by the vectors (CHOSEN): `enter`, `F1`..`F24`, `tab` (field advance),
`backtab` (field backspace), `field-exit`, `field-plus`, `field-minus`, `reset`, `home`,
`up`, `down`, `left`, `right`, `backspace`, `insert`, `delete`, `erase-input`, `clear`,
`help`, `print`, `page-up`, `page-down`, `attn`, `sys-req`; `type TEXT` presses the
character keys of TEXT in order (an empty TEXT presses nothing).

### 6.1 Data keys (OBSERVED p01, p12, p13, p28)

- In an input field: the character is stored at the cursor, the field's MDT is set, the
  cursor moves to the next position of the field; from the last position it moves to the
  first position of the next non-bypass field (wrapping from the last field to the first),
  unless the field is "field exit required" (then it stays on the last position: p05) or
  "auto enter" (section 5).
- Outside every field, or in a bypass field: error 0005.
- Insert mode on: the characters from the cursor to the field's end shift right by one,
  provided the field's last position is a null; otherwise error 0012 and insert mode goes off
  (p13).
- Characters are EBCDIC code page 37; lower case is kept unless the field is monocase.

### 6.2 Movement (OBSERVED p11)

- `left`, `right`, `up`, `down` move one position and wrap at the screen's edges; they move
  freely over protected positions.
- `tab`: to the first position of the next non-bypass field after the cursor, wrapping.
  `backtab`: to the first position of the field the cursor is in if it is not already there,
  otherwise of the previous field, wrapping.
- `backspace`: one position back within the field; from a field's first position, to the
  LAST position of the previous field (p11: from (3,11) to (19,13)).
- `home`: to the home position: the first position of the first non-bypass field (OBSERVED
  p11, p15); BOOK says an Insert Cursor order's position is the home position when one was
  given (no vector yet).  If the cursor is already there, Home is an AID key instead: the record `row column F8` is sent and the keyboard
  locks (p14, p16).

### 6.3 Field exit keys (OBSERVED p01, p04, p08, p16)

- `field-exit`: nulls from the cursor to the end of the field (the character under the cursor
  included), sets MDT, applies right adjust if the FFW asks, moves to the next field.
- `field-plus`: as Field Exit; in a signed numeric field the sign position is left blank.
- `field-minus`: only in a signed numeric field (section 5); elsewhere BOOK names the error.
- `erase-input`: BOOK for the real Erase Input.  In vector p15 the key of that name did
  nothing at all (it is probably not the Erase Input key of the reference keyboard): for the
  vectors, treat `erase-input` as a key with no effect, and implement Erase Input from BOOK
  under the name `erase-input-book` until this is settled.  *Superseded by 19.1 and 22.3: the
  key p15 pressed is Erase to End of Field (`erase-eof`); the real Erase Input is z08's.*
- `delete`: removes the character under the cursor, shifting the rest of the field left and
  putting a null at its end (p13); `insert` toggles insert mode.

### 6.4 AID keys and the record they send (BOOK; codes OBSERVED p14)

| key | AID | key | AID |
|---|---|---|---|
| Enter | `F1` | F1-F12 | `31`-`3C` |
| Help | `F3` | F13-F24 | `B1`-`BC` |
| Page Up (Roll Down) | `F4` | Clear | `BD` |
| Page Down (Roll Up) | `F5` | Print | `F6` |
| Home at the home position | `F8` | | |

An AID key is honoured only while a read is pending and the keyboard is unlocked.  It sends
the record of the pending read and locks the keyboard ("inhibited 1") until the host unlocks
it.  Insert mode goes off.

**Read MDT Fields (`52`):** `row column AID`, then for each field whose MDT is set, in screen
order: `11 row column` (the field's first position) and the field's bytes with trailing nulls
removed (p01: `05 0d f1 | 11 03 0b 81 82 83 | 11 05 0b f1 f2`).  A field whose MDT is set but
which is all nulls sends just its `11 row column` (p08).  The row and column are the cursor's
at the moment of the key.  Clear, Help, Print and the Roll keys send no field data (BOOK);
F1-F24 and Enter do (p29).  *Superseded by 13.6: the Roll keys do send the fields.*

**Read Input Fields (`42`):** `row column AID`, then every input field's bytes in screen
order with no address between them, every null sent as a blank `40` (p19).

**Read Immediate (`72`):** answered at once without a key: `row column 00`, then as Read
Input Fields (p20).  The keyboard state does not change.

**Read Screen (`62`):** answered at once with the 1920 screen bytes as they stand, nothing
before them (p22).

**Save Screen (`02`):** answered at once with a record that begins `04 12` (a Restore Screen
command) followed by whatever the engine needs to restore its screen, format table, cursor
and keyboard state exactly when the host later sends that record back (p21 checks only the
`04 12` prefix: the rest is the engine's own, CHOSEN).

### 6.5 Mandatory checks at an AID key (OBSERVED p05, p06)

Before the record is sent, a mandatory-fill field that is partly filled stops the key:
error 0014, cursor to that field's start, nothing sent.

### 6.6 Reset

Leaves the operator-error state: the error line gets back what it showed before, "input
inhibited" goes off, the cursor stays (p03).  It does NOT unlock a keyboard the host has
locked (p25, p16), but it empties the held keys (6.7).  BOOK: it also ends insert mode and
closes the system request line (no vector yet).

### 6.7 Type-ahead

*Superseded in part by 13.5 and 13.9 (when keys act, and when they are held) and 19.7 (held
keys survive a Clear Unit).*

OBSERVED, partly characterised (p16, p25):

- Keys pressed while the keyboard is locked (by the host, or after an AID key) are held in
  order.  They are acted on when a read is next pending and the keyboard unlocked, as if
  typed then; if one of them is an AID key, the keys after it stay held for the next time.
- Reset pressed while locked empties the held keys (p25: of `a`, Reset, `a`, Enter, `b` typed
  while locked, the record sent when the read came was Enter with the single `a`).
- p25 also shows keys still being held after a write unlocked the keyboard with no read
  pending: keys are held until a read is pending.
- In the operator-error state keys other than Reset are discarded, not held (p12).
- How many keys can be held is not known; allow at least 32.

### 6.8 Operator error codes seen so far (OBSERVED; BOOK lists them all)

| code | when |
|---|---|
| 0005 | data key outside an input field or in a bypass field |
| 0009 | a letter in a numeric-only field |
| 0012 | insert with no null at the field's end |
| 0014 | leaving or entering with a mandatory-fill field partly filled |
| 0018 | data key past the end of a field-exit-required field |
| 0024 | a non-digit (a letter, `-`) in a digits-only field |

### 6.9 The error line and "inhibited" (OBSERVED p03, p12)

An operator error writes six bytes at the error line's columns 1-6: an attribute, the four
EBCDIC digits, an attribute (the vectors give the exact attribute values), saving what was
there; Reset writes the saved bytes back.  `inhibited` is 1 while the keyboard is locked by a
host record or after an AID key, and in the operator-error state; it is 0 at power-on and
while the system request line is open (p17, p30).

## 7. Host-set errors and messages

### 7.3 Write Error Code (`21`) (BOOK; OBSERVED p18)

Its data (which may begin with an Insert Cursor order) is shown on the error line from column
1, the cursor goes where the Insert Cursor says, and the keyboard enters the operator-error
state; Reset restores the line.  Typed keys before Reset are discarded.

## 8. Attn and Sys Req (OBSERVED p30)

- `attn`: a record with flags `4000` and no data goes to the host; nothing on the screen
  changes and the keyboard state stays.
- `sys-req`: the error line becomes the system request line: an attribute at column 1, an
  entry area in columns 2-79, an attribute at column 80, cursor at column 2; what the line
  showed is saved.  Keys type into the entry area.  Enter sends a record with flags `0400`
  whose data is the typed text with trailing nulls removed (possibly empty), restores the
  line and the cursor, and leaves the keyboard state as it was before Sys Req.  Reset closes
  the line without sending.

## 9. Write Structured Field: the Query (BOOK; OBSERVED p17)

`04 F3 0005 D9 70 00` is answered at once, with no key, by a record `00 00 88` + the Query
Reply structured field (`LLLL D9 70 80` ...).  The reference display declared as a 3179-2
answered the 71 bytes in vector p17: length `0044`, controller class and level
`00 01 03 01 00`, 16 zero bytes, `01`, device type `5292` and model `001` in EBCDIC, keyboard
`82`, then the capability bytes exactly as the vector shows.  Use those bytes for
`IBM-3179-2`.  (A reference display declared 3196 A1 answered the same record with type
`3196`, model `0A1` and capability bytes `7f 10 90 08 01 30`.)  The keyboard and the cursor
are not changed by a Query.

## 10. Refused host records (BOOK: negative responses; OBSERVED p23)

A record the engine cannot carry out is answered with flags `8000` and four bytes of code.
BOOK lists the codes (`10 05 01 xx` for data stream errors).  The record's effects up to the
error stay, and the keyboard is left inhibited.  Only one case is recorded so far (p23,
`10 05 01 10`); for the rest follow BOOK.

## 11. Conformance vectors (CHOSEN format)

Each `5250-vectors/NAME.vec` is one session from power-on:

    model 3179-2
    step host OP HEX        a host record: opcode (hex), then its data
    step key NAME           one key
    step type TEXT          character keys
      cursor ROW COLUMN     the state after the step has settled:
      inhibited 0|1
      insert 0|1
      row N HEX             every row that is not all nulls, 80 bytes; other rows are nulls
      send FLAGS HEX        each record sent to the host during the step, in order
                            (a HEX ending in `*` matches any continuation)

An implementation passes a vector when, after every step, all of these match exactly and no
other record was sent.  `p*` vectors are probes of single rules; `r*` vectors replay screens
a real OS/400 V3R2 sent (its Sign On, Main Menu and Display System Value panels).

Added in later batches (see [5250-vectors/README.md](5250-vectors/README.md) for the whole
list): `model` 3180-2 (27 x 132, rows of 132 bytes, and its message line written as
`row 28`, or `row 25` at 24 x 80), 3196-A1 and 5251-11 (the Query replies of 16.2); `#`
comment lines, which a runner ignores; and the key names of sections 19 and 23. A comment
`# negative response from the card: HEX` gives the SNA response the 2661 (section 0, item 6)
sent the host for a refused record, from which that step's `send` was made: TH, RH and the
four sense bytes.  It is a note, not something to match.

Known oddities in the recorded set, to be reproduced as recorded:

- p06, p16: the probe scripts wander (an AID key locks the keyboard half way and later keys
  are discarded); they are still what the reference display did.
- p27: `type` with an empty text.

## 12. What the implementation must provide (CHOSEN)

1. A library with no I/O: host records in, keys in, records out, the state of 1.2 readable.
2. A vector runner that runs every `5250-vectors/*.vec` and reports each mismatch (vector, step,
   what differed).
3. A TN5250 client program around the library (telnet negotiation of section 2, a terminal
   user interface), once the vectors pass.

Rust, no dependencies outside the standard library for 1 and 2.

## 13. Second batch of observations (v0.2, 2026-11-20): answers to QUESTIONS 1-14

New vectors `q*` (17).  They were recorded after the first implementation existed and run
against it unseen: 9 of 17 passed.  Where a statement here differs from sections 1-12, this
section rules.  All OBSERVED unless marked.

1. **(Q1) Field exit required, field full.**  The implementer's reading is right: after the
   last position is filled the cursor shows on the last position and Field Exit removes
   nothing (p05).  A full signed numeric field refuses a further digit with 0018 (q10; item 10).
2. **(Q2) The ending attribute of Start of Field.**  q02: a field defined over existing text
   leaves the text inside the field in place and writes the ending `20`; when the host's own
   data follows the field directly, that data stands where it was written (see q02's rows).
3. **(Q3) Clear Unit.**  The cursor goes to (1,2) and `inhibited` is 1 (q03).  A following
   Write To Display with no input field puts it at (1,1) (q03, r02).  Section 3's "(1,1)" for
   Clear Unit is wrong.
4. **(Q4) Refusal codes.**  One more: q20, a Repeat to Address whose target (row 23, column
   40) lies BEFORE the current address (after text that wrapped past the end of the screen):
   is refused with `10 05 01 2A` before anything shows: the screen holds only the Clear Unit's
   result and the cursor is at (1,2).  So data written earlier in a refused record is NOT
   always kept (contrast p23); see 14.8 for the rule that fits both.
5. **(Q5, Q6) Keys when no read is pending.**  q05: after a write that unlocked the keyboard
   with no read pending, `inhibited` is 0 but data keys and Enter are held (nothing shows,
   cursor does not move, `inhibited` stays 0).  When a read arrives the held keys play: `a`,
   then Enter sends the record and locks; `b` (typed after Enter) stays held and plays at the
   next read.  A write that unlocks the keyboard does not empty the held keys.  So: keys act
   only while a read is pending.  See item 9 for the rule that also covers p18.
6. **(Q7) Roll keys.**  q07: Page Down (`F5`) and Page Up (`F4`) send the fields; Help
   (`F3`), Clear (`BD`) and Print (`F6`) send only `row column AID`.  Section 6.4's sentence
   about the Roll keys is wrong; the book is right.
7. **(Q8) Save Screen and the pending read.**  q08: after Save Screen is answered, keys still
   type into the fields, but Enter then showed `inhibited 1` and sent NOTHING.  So Save Screen
   leaves the screen and fields usable but the read is no longer pending (the Enter is held).
8. **(Q9) A write during an operator error.**  q09: refused with `08 2D 01 00`, nothing
   written, the error stays; after Reset the operator continues, but Enter then gives
   `inhibited 1` and no record: the refused write cancelled the pending read.  (This matches section 2: a host record cancels the
   read, even when the record itself is refused.)
9. **Write Error Code and the read.**  p18: after Write Error Code and Reset, data keys act
   (the `c`), so the fields are usable; Enter then gave `inhibited 1` and no record.  Same
   picture as items 7 and 8: keys type, but with no read pending Enter is held.
   Rule that fits p18, q05, q08, q09: **data and editing keys act whenever the keyboard is
   unlocked and no key is being held; an AID key acts only if a read is pending, otherwise it
   is held, shows `inhibited 1`, and every later key is held behind it** -- EXCEPT q05, where
   after a write-only unlock (no read since the Clear Unit) even the data key was held.  The
   difference between q05 and p18/q08/q09: in q05 no read command has been received since the
   format table was made.  Implement: keys act only after the first read command following a
   Clear Unit; from then on as the bold rule.
10. **(Q10) More operator error codes** (q10):

    | code | when |
    |---|---|
    | 0008 | a digit in an alphabetic-only field (type 1) |
    | 0016 | Field- in a field that is not signed numeric |
    | 0010 | a letter in a signed numeric field |
    | 0018 | a further digit when a signed numeric field's digit positions are full (cursor shows on the last digit position) |
    | 0007 | Enter while a mandatory-enter field (second FFW byte `08`) has had nothing entered; the cursor goes to that field's start |

11. **(Q11) Signed numeric, positive.**  q11: Field+ and Field Exit both right-adjust the
    digits with blank fill and leave the sign position a null; the field is sent as the
    blanks and digits without the sign position (`40 40 f1 f2`).
12. **(Q12) Nulls inside a field.**  q12: Read MDT Fields sends an embedded null as a blank
    (`81 40 82`); Read MDT Alternate sends it as `00` (`81 00 82`); Read Input Fields sends
    every null as a blank.  Trailing nulls are removed in both MDT reads.
13. **(Q13) Field Exit, Field+, Field- outside a field:** error 0005 (q13).  While in the
    operator-error state the cursor keys do nothing.
14. **(Q14) Read control bytes.**  q14: after an Enter, a record holding only `04 52 40 00`
    (no Write To Display) left `inhibited 1` and the next Enter sent nothing; the same with
    `04 52 00 00`.  A bare read command after an AID key does not unlock the keyboard; the
    unlocking came from the Write To Display in the other vectors.  (This contradicts
    section 3.1's "a read command unlocks the keyboard": in p01 the Clear Unit + Write To
    Display + read sequence unlocked it; in q14 the bare read did not.)
15. **Insert Cursor and Home** (q15): with an Insert Cursor order the cursor starts there
    and Home returns there; Home pressed there is the AID `F8`.
16. **Reset** ends insert mode (q16) and closes the system request line without sending,
    putting the cursor back (q17).
17. **Help in the operator-error state** (q16): superseded by 14.1.  The record's flags
    were recorded wrongly in the first q16 (`4000`); the vector is corrected.
18. **System request with nothing typed** sends flags `0400` and no data (q17).

## 14. Third batch of observations (v0.3, 2026-11-21): answers to QUESTIONS 15-18

New vectors `s*` (35), `r03`, `r04`.  They were recorded before the round-2 implementation saw
them and run against it unseen: 19 of 37 passed.  Where a statement here differs from sections
1-13, this section rules.  All OBSERVED unless marked.

**Correction of a recording error.**  q16 as first issued showed Help in the operator-error
state sending flags `4000` and no data.  That was the recorder's fault, not the display's.  The
record is flags `0800` (*superseded by 20: `0100`*) with two data bytes, the operator error's code in binary (`00 05` for
0005).  q16 is re-issued; RFC 1205 names this flag HLP.

1. **(Q15) Help in the operator-error state** (s01, s02, q16).  Help sends flags `0800`
   (*superseded by 20: `0100`*) and
   the error's code.  The display then waits for the host: Reset and data keys do nothing,
   Attn still sends flags `4000`.  A Write To Display in that state is refused with
   `08 2D 01 00` (s02).  A Write Error Code is accepted: its text replaces the error line
   (first position as written, no `22`/`20` framing added) and the state becomes the ordinary
   host-set error state, which Reset clears (s01).
2. **(Q16) What a refused record keeps: more cases.**
   - s28: Start of Field at the address of an existing field replaces that field's format
     words (alphabetic became numeric-only: `c` then gives 0009) and keeps its contents.
   - s36: Start of Field at an address INSIDE an existing field is refused, `10 05 01 26`;
     so is a Start of Field whose address is lower than an existing field's (s32: fields
     must be defined in rising address order).  After either refusal `inhibited` is 1.  In
     s32 the first field's attribute and ending attribute were already on the screen: so
     orders before the refused order are kept (as p23), and only a run of data that would
     pass the end of the screen is checked whole (q20).
   - s36, second half: redefining a field at its own address with a SHORTER length is
     accepted.  The new format words replace the old ones whole, the MDT bit included: the
     `c` typed before the redefinition is not sent.
   - Roll with a count larger than the area (s21): `10 05 01 2C`, nothing moved, and unlike
     the other refusals `inhibited` stays 0.  The pending read is still cancelled: the next
     `a` types, Enter sends nothing.
   - Clear Unit Alternate on this 24 x 80 model (s23): `10 03 01 01`, state unchanged.
   - Write Error Code with no data at all (s34): `10 05 01 21`.
3. **(Q17) The armed rule holds**, with one addition from s22: Clear Format Table sets
   `inhibited 1`, removes the fields (not the characters on the screen), and keys typed
   after it are held; s22's held Enter played at the next read.
4. **(Q18) Outbound opcode.**  A live OS/400 TELNET server and a live console both accepted
   opcode `00` on every operator record.
5. **Write To Display control byte 1** (s03, s04; fields with preset MDT, one of them bypass):

   | byte | effect seen |
   |---|---|
   | `40` | MDT off in the non-bypass fields |
   | `60` | MDT off in all fields |
   | `80` | non-bypass fields whose MDT is on are nulled; MDT flags stay |
   | `A0` | MDT off in non-bypass fields, and ALL non-bypass fields nulled |
   | `C0` | MDT off in non-bypass fields; those that had MDT on are nulled |
   | `E0` | MDT off in all fields; all non-bypass fields nulled |
   | `20` | no change to fields or MDT |

   The byte acts before the record's own data.
6. **Start of Header** (s05, s06).  Byte 4 of the header is the error line's row: operator
   errors show there, and Reset puts the row's earlier contents back (s05).  s07 shows the
   same saving and restoring for row 24, and for the text of a Write Error Code.  Bytes 5-7
   are one bit for each of F24..F1 (F24 the first byte's top bit, F1 the last byte's bottom
   bit): a key whose bit is 1 sends `row column AID` only, without the fields (s06).
7. **Bypass fields and Tab** (s08, s09).  Tab and Backtab skip bypass fields and wrap from
   the last field to the first and back.  Backtab inside a field goes to that field's first
   position; at a first position, to the previous field.  Tab from outside any field goes to
   the next non-bypass field after the cursor; Backtab from outside goes to the start of the
   one before it.  A data key or Field Exit in a bypass field:
   0005.
8. **A screen with no field** (s10).  Tab and Backtab do not move.  Field Exit, a data key,
   Insert: 0005.  Backspace: nothing.  Home at (1,1): AID `F8`.
9. **Cursor keys wrap** (s11): left of (1,1) is (24,80); up from row 1 is row 24 of the same
   column; and the reverse.
10. **Signed numeric, more** (s12).  A digit typed with the cursor on the sign position:
    0011.  Field- on an EMPTY signed field writes blanks and `-` (shown `60`) in the sign
    position, sent as `40 d0`.  Field Exit at the first position of a signed field writes
    blanks in the digit positions and leaves the sign null.  Field- in a numeric-only field
    (first byte `43`) is accepted: `12` then Field- in a 5-position field shows
    `f1 f2 00 00 d0` and is sent as `f1 f2 40 40 d0`.
11. **Right adjust** (s13).  `06` fills with blanks, `05` with zeros.  When a right-adjust
    field's last position is filled the cursor stays on it, and a further character gives
    0018.  Tab out of a right-adjust field leaves it unadjusted.  In s13 Enter was then
    pressed with the cursor in a second right-adjust field holding a typed character: 0020.
    Which of the two fields caused it is not separated.  After Reset, Field Exit adjusts.
12. **Mandatory enter** (s14).  Enter with NOTHING modified on the screen is sent as usual;
    the check (0007, cursor to the field) is made only when some field has been modified.
    F3 is not checked.  *Superseded by 15.4: F3, F5 and Page Down are checked.*
13. **Mandatory fill** (s15).  Field Exit at the field's first position clears and leaves it.
    Enter with the field part filled: 0014 with the cursor at the field's start; F3 the same.
14. **Auto enter** (s16).  Field Exit in an auto-enter field sends as Enter does.  In a field
    that is both auto-enter and field-exit-required, filling the last position does not
    send; Field Exit does.  Field+ in an empty auto-enter field nulls it and sends.
15. **Insert mode** (s17, s18).  0012 ends insert mode.  Insert mode lasts across Field Exit
    and ends at an AID key.  Pressing Insert twice ends it.  Insert and Delete
    shift across a field's line wrap.
16. **Reads** (s19, s20).  A new read command replaces the pending one: the reply has the
    newer command's form.  Read Immediate Alternate (`83`, opcode 6) answers like Read
    Immediate with AID `00`, sends only the modified fields and keeps embedded nulls; Read
    Immediate (`72`) sends every field in full with nulls as blanks.
17. **Roll** (s21).  `04 23 dd tt bb`: `dd`'s top bit set rolls down, its low five bits are
    the line count; rows `tt`..`bb` move, vacated rows are NOT cleared by the first roll in
    s21 (read the rows as recorded), the cursor does not move.
18. **Erase to Address, Transparent Data, Move Cursor** (s24, s25, s26).  `03 rr cc ll
    types..` nulls from the current address to (rr,cc) inclusive and continues after it.
    `10 llll bytes` puts the bytes on the screen as they are, order codes included.  `14 rr
    cc` places the cursor without making it the Home position; an Insert Cursor in the same
    record does not override it (s26's second write).
19. **Attributes** (s27).  All of `20`..`3F` stand on the screen as written.  A field whose
    attribute is `27` (non-display) holds what is typed like any other; Read Screen
    (`04 62`, opcode 8) returns the 1920 screen positions as they stand.
20. **Writing over a field's attribute** (s29) changes only the screen; the field remains.
21. **Type-ahead after an AID key** (s30).  Keys typed while `inhibited` is 1 after Enter
    play when the next record unlocks and a read is pending.  Reset pressed in between
    empties the held keys typed before it.
22. **A write while the operator types** (s31).  Write To Display with no Insert Cursor and
    the keyboard already unlocked does not move the cursor (contrast the first write after
    Clear Unit).
23. **Field kinds** (s33).  First byte `42` (numeric shift) and `44` accept letters and
    digits; `46`: a data key gives 0004; `41` (alphabetic only) accepts `.` and `,` besides
    letters.
24. **Write Error Code with an Insert Cursor** (s34) moves the cursor there; while the
    message shows, keys other than Reset do nothing; Reset restores the line and the
    operator continues from the new cursor position.

Left out, not understood: a header's resequencing byte with field control words `80 nn`.
The display answered Enter with a status the TN5250 record form cannot carry.  Not required.

## 15. Fourth batch of observations (v0.4, 2026-11-21): answers to QUESTIONS 19-26

New vectors: `t*` (22; recorded before round 3 was finished and run against it unseen: 20 of 22
passed), `u*` (9, the probes for these answers), `w01`-`w03` and `x-query-*` (section 16).
Where a statement here differs from sections 1-14, this section rules.  All OBSERVED.

1. **(Q19) Refusals and the keyboard** (u01).  A Write Structured Field that is not the
   Query (`D9 71`) is refused `10 03 01 01` and changes nothing: the operator goes on
   typing.  A Restore Screen with bad data is refused `10 05 01 27` AFTER the screen and the
   format table have been cleared: every row is nulls, the cursor is at (1,2), `inhibited`
   is 1 and Reset does not clear it; the next Write To Display that unlocks does.
2. **(Q20) Cursor after a refused write** (u02).  With an Insert Cursor address set by an
   earlier record, a refused write that found the keyboard unlocked put the cursor on that
   address: the home is the one in force before the record.  Data written by orders before
   the refused one stays (`KEPT`).
3. **(Q21) confirmed** (u03): control byte 1 = `20` in a write to an unlocked screen moves the
   cursor home.  A Start of Header order removes the fields defined before it (the cursor
   then goes to (1,1) and a data key gives 0005).
4. **(Q22) Mandatory enter** (u04, t05).  F3, F5 and Page Down ARE checked (0007) when some
   field has been modified; 14.12's "F3 is not checked" is wrong.  Help, Print, Clear and Home
   are not checked.
5. **(Q22) Mandatory fill** (u05, t14).  Tab out of a part-filled mandatory-fill field is
   refused at once with 0014 (the cursor goes to the field's start); so are Print and Home
   with the cursor in it.  Sys Req in the operator-error state does nothing.
6. **(Q22) Right adjust** (t02, t03).  Enter with the cursor inside a right-adjust field
   that holds typed data not yet adjusted: 0020.  After Tab out of it, Enter from another
   field sends the record with the field unadjusted (`f1` alone).
7. **(Q23) Help while a Write Error Code message shows** (u06).  Flags
   `0800` (*superseded by 20: `0100`*) and columns 2-5 of the line packed (`A123 Bad thing` gives `12 30`); column 1
   becomes `22`.  A Write Error Code received in that state overwrites the line from column
   1 for the length of its text and does NOT clear the rest (`More Bad thing`).
8. **(Q24) Field- in a numeric-only field** is never refused (u07): on an empty field it
   gives `00 00 00 d0`, sent as `40 40 40 d0`.
9. **(Q25) Between fields** (u08).  Insert: 0005.  Backspace with the cursor outside a field
   moves it to the LAST position of the input field before it.  Delete on a null inside a
   field does nothing.
10. **(Q26) confirmed** (u09): the whole error line is cleared for an error code or a
    message, and the whole saved line comes back at Reset.
11. **Roll** (t06): the whole screen may be the area; a count equal to or larger than the
    area's height, or an area of one row, is refused `10 05 01 2C`; a count of 0 does nothing.
12. **Erase to Address backwards** (t08) is refused `10 05 01 23`.

## 16. Screen sizes and models

### 16.1 The 27 x 132 screen (OBSERVED w01-w03; reference display declared 3180-2)

- Clear Unit Alternate, `04 20 00`, clears and selects 27 rows of 132 columns.  Clear Unit
  (`04 40`) selects 24 x 80 again.  On a model with one size the command is refused
  (`10 03 01 01`, s23).
- Addresses are still one byte a row, one byte a column, rows 1-27, columns 1-132, in host
  data and in the records sent.  The cursor keys wrap at row 27 and column 132 (w02).
- The error line is NOT one of the 27 rows.  The wide screen has a separate message line
  under them; operator error codes and Write Error Code text show there, and Reset blanks
  it.  Vectors show it as `row 28`.
- In vectors a wide screen's `row` lines are 132 bytes.
- Read Screen returns all 27 x 132 positions; Save Screen's reply remains opaque.

### 16.2 Query replies by model (OBSERVED `x-query-*`, p17)

Use the recorded bytes for IBM-3179-2, IBM-3180-2, IBM-3196-A1 and IBM-5251-11.  CHOSEN for
IBM-3477-FC and IBM-3477-FG (no recording): the 3180-2's reply with device type `3477` and
model `0FC` / `0FG`; FC behaves as a colour display, FG as monochrome; both have the wide
screen.  CHOSEN for IBM-5292-2: the 3179-2's reply as recorded.

## 17. Showing the screen (BOOK; nothing here is checked by vectors)

Each attribute byte governs the positions after it up to the next attribute byte.  Bits of
`20`-`3F` on a monochrome display (BOOK, display attributes): `01` reverse image, `02` high
intensity, `04` underscore, `08` blink, `10` column separators; `x7` and `xF` are
non-display.  On a colour display (3179-2, 5292, 3477-FC) the same bytes select colours
(BOOK, colour attribute figure): `20` green, `22` white, `28` red (`2A` red blinking), `30`
turquoise with column separators, `32` yellow with column separators, `38` pink, `3A` blue;
`+1` reverse image, `+4` underscore, as the book's figure lists for each of the 32 values.
Take the full table from the book.

## 18. The client program (CHOSEN, from RFC 1205, RFC 2877/4777 and the book; no vectors)

The aim is the feature set a user expects of a general TN5250 terminal client.  None of this
changes the engine's behaviour as specified above.

1. **Transport.**  Plain TCP (default port 23) and TLS (`--tls`, default port 992), with the
   server's certificate verified against the system's roots by default and an explicit
   `--insecure` to skip verification.  A TLS library crate may be used for this.
2. **Negotiation.**  RFC 1205 terminal type, binary, end-of-record; RFC 4777 NEW-ENVIRON:
   answer the server's SEND with `DEVNAME` (`--device`), `KBDTYPE`, `CODEPAGE`, `CHARSET`,
   and `USER` when given (`--user`); answer `IBMRSEED` with an empty client seed.  Do NOT
   implement password substitution or take a password on the command line.
3. **Terminal types**: `--type` one of IBM-3179-2 (default), IBM-3180-2, IBM-3196-A1,
   IBM-5251-11, IBM-5292-2, IBM-3477-FC, IBM-3477-FG; the type selects the Query reply
   (16.2), whether the wide screen exists, and colour or monochrome rendering.
4. **Records from the host** (RFC 1205 opcodes): `0B` turns the message-waiting indicator on,
   `0C` off; the Write To Display control byte 2 bits (BOOK): message light on / off, sound
   alarm (terminal bell), cursor blink.  The engine exposes these as indicators; they are
   not in vectors.
5. **Display.**  Colours and attributes as section 17 with ANSI sequences; non-display
   fields never shown; column separators may be shown as underscore.  Below the screen an
   operator information line: system available, input inhibited (`X`) with the error code
   when there is one, insert mode, message waiting, the cursor's row/column.  For the wide
   screen the message line (row 28) is drawn above the operator information line.  If the
   terminal window is too small, say so in place of a broken picture, and redraw on resize.
6. **Keyboard.**  Defaults: F1-F12, Shift-F1..F12 = F13-F24, also `Esc` then a digit row key
   for F1-F12 and `Esc` `Shift`-digit for F13-F24; arrows, Home, Insert, Delete, Backspace,
   Tab, Back Tab; Page Up / Page Down = Roll Down / Roll Up; Enter; keypad or Ctrl keys for
   Field Exit, Field+, Field-, Reset, Attn, Sys Req, Help, Print, Clear, Erase Input, Erase
   to end of field, Dup, Field Mark, New Line, End (to the position after the last character
   of the field).  A key-map file (`--keymap FILE`, and a default path under the user's
   config directory) can rebind every function; `--keys` prints the map in force.  The keys
   new to the engine here (Erase to end of field, Field Mark, New Line, End) follow the BOOK;
   they are not yet observed.
7. **Characters.**  `--codepage` with at least CCSIDs 37, 500, 273, 277, 278, 280, 284,
   285, 297, 871 and the euro variants 1140-1149; UTF-8 on the terminal side.
8. **Conveniences.**  Bracketed paste typed as keys; `--dump FILE` (and a local key) writes
   the screen as text; a host Print key is still sent to the host; named profiles in a
   config file (`tn5250 NAME`) holding host, port, TLS, type, device, code page, key map;
   `--wire` logs records; `--script` remains.
9. **Out of scope for this version** (say so in `--help`): printer sessions, the enhanced
   user-interface structured fields (windows, selection fields, scroll bars), double-byte
   characters, mouse, macros.

## 19. Fifth batch (v0.5, 2026-11-21): keys found on the reference keyboard; answers to 27-37

New vectors: `v*` (14) and `w04`-`w06`, recorded before round 4a was finished and run against
it unseen (15 of 17 passed); `y01`-`y03`.  This section rules over earlier ones.  OBSERVED.

1. **A naming error corrected.**  The key the first vectors called `erase-input` is the
   reference keyboard's ERASE TO END OF FIELD key.  It "did nothing" in p15 only because
   there was nothing after the cursor.  p15 is re-issued with the name `erase-eof`; section
   6.3's instruction to treat `erase-input` as a key with no effect is withdrawn.  No vector
   presses the real Erase Input; keep it from the BOOK.
2. **Erase to end of field** (`erase-eof`, y01): nulls from the cursor to the end of the
   field, sets the field's MDT, the cursor stays.  Outside a field: 0005.
3. **Dup** (`dup`, y02): in a field with Dup enabled (first FFW byte `10` bit) fills from the
   cursor to the end of the field with `1C` and moves to the next field; the `1C` bytes are
   sent as they are, by Read MDT Fields and its alternate alike.  In a field without it: 0019.
4. **Fast cursor** (`fast-left`, `fast-right`, y03): three positions at a time, in or out of
   fields.
5. **(Q27) The byte at (28,132).**  The recordings showed `20` there after a write into row
   27.  It is not explained and is not required: the wide vectors are re-issued with that
   position as a null.
6. **(Q28, Q29) The message line and Clear Unit Alternate** (BOOK, kept: no vector
   contradicts it).
   - Reset nulls the whole message line instead of restoring what it held before the error
     (on a 24 x 80 screen with no message line, row 24 is restored as 6.6 says).
   - An operator error shown on the message line clears the line before its code is written.
     Whether a Write Error Code shown there is cleared the same way is not recorded; treat it
     the same (CHOSEN).
   - Clear Unit Alternate sets 27 x 132, clears the screen and the format table, and makes the
     message line the default error line.  The cursor goes to (1,1) (BOOK; not recorded
     separately from the write after it).  Its parameter: 23.2.1.
   - On the 3179-2 the vectors show no message line in 24 x 80.  On the 3180-2 there is one
     (23.2.12).
7. **(Q30-Q36)**, BOOK where no vector is named:
   - **Q30** (t20 step 6, q20): before a Write To Display acts, its orders are checked for a
     row or column outside the screen in any order (`10 05 01 22`) and for data running past
     the end of the screen (`10 05 01 2A`).  Either refuses the record with no effect at all:
     the keyboard and the cursor are left as they were.  Every other fault is found while
     acting, and what the record wrote before the fault stays (p23, s32, s36; 14.8).  Whether
     Repeat to Address or Erase to Address backwards (`23`) is checked before acting is not
     recorded; check it while acting (CHOSEN).
   - **Q31** (t20 step 9): a Start of Field's address is checked before the rest of the order
     is read, so a Start of Field cut short at a bad address gives `26`, not `21`.  A Start
     of Field at an existing field's first position redefines that field and is no fault.
   - **Q32** (t19 step 12): a right-adjust field emptied by Delete or Backspace, its MDT on
     before the key, is filled by Field Exit (zero fill: `f0` in every position).  A field
     never touched stays empty (p08).  Blank fill behaves the same (CHOSEN).
   - **Q33** (u04): Attn pressed while the keyboard is locked behind an AID key is held with
     the other keys and signals when they play (23.2.8 for a lock the host holds).  In the
     operator-error states (s01, s02, u05) and while unlocked (p30) it is sent at once.
   - **Q34** (u05): an AID key makes its field checks first (0014 in a part-filled
     mandatory-fill field, 0007 for mandatory enter), and only then sends or waits for a read.
     Home that moves the cursor out of a part-filled mandatory-fill field also gives 0014.
   - **Q35** (u03): a Start of Header removes the fields defined before it, and the Insert
     Cursor address with them, as Clear Format Table does.  The second half is not separated
     by a vector (CHOSEN).
   - **Q36**: the message light records (`0B`, `0C`) set the indicator only.  Unlike every
     other host record they do not cancel a pending read (section 2: `0C` comes right after
     sign-on).  No vector shows either (CHOSEN).

   The two unseen failures add:
   - v06: an arrow key that would take the cursor out of a part-filled mandatory-fill field
     is refused with 0014, the cursor going to the field's start, exactly as Tab is (15.5).
   - v14: keys typed after an AID key are held ACROSS a record that begins with Clear Unit:
     when that record's read arrives they play into the new screen (`ab` typed during the
     wait appear in the new first field).  Only Reset empties the held keys.
8. **(Q37)** Field Mark, New Line and End are not observed (for Field Mark, 23: no such key
   was found on the reference keyboard), so they stay CHOSEN:
   - Field Mark is a data key that stores `1E`, with no shift check;
   - New Line goes to the first input field that starts on a later row, wrapping to the
     first field (with no field: column 1 of the next row), and gives 0014 when it would
     leave a part-filled mandatory-fill field (SA21-9247 figure 2-9);
   - End goes after the field's last non-null character (to its last position when the field
     is full; outside a field it does nothing).

## 20. Correction (v0.6, 2026-11-22): the Help flag is `0100`

Sections 14 and 15 give the flags of the Help-in-error record as `0800`.  That was the
analyst's error in labelling the recordings, not the display's behaviour.  RFC 1205 section 3
numbers the 16 flag bits from the most significant: ERR 0, ATN 1, SRQ 5, TRQ 6, HLP 7, so the
masks are `8000`, `4000`, `0400`, `0200`, `0100`.  Read `0100` wherever `0800` stands; the
vectors are re-issued so.  The data bytes (the packed code) are unchanged.

## 21. A second book (v0.7, 2026-11-22)

The implementer may now also read *5494 Remote Control Unit: Functions Reference*,
SC30-3533-04 (fifth edition, August 1995).  It is a public customer manual.  It describes the CONTROLLER's side of a 5250 display session: topic 15 the display
data stream command by command, topic 16 the keyboard states and every key, topic 17 the
mouse, topic 18 printer data streams, appendix A double-byte characters.

Grade statements taken from it **BOOK-5494**.  Order of authority:

1. a vector (OBSERVED) rules over both books;
2. where no vector speaks, SC30-3533 rules over SA21-9247 for what the controller does
   (commands, control characters, negative responses, keyboard states, key rules), and
   SA21-9247 rules for what the display shows (attributes, the error line's look);
3. the 5494 is a later controller than the reference one and supports things the reference
   display refused or was never asked (windows, partial save, extended attributes, mouse,
   image/fax).  A feature the book describes and no vector shows is implemented from the
   book only when this document asks for it.

Where the book and a vector disagree, keep the vector.  Known from the book already: Clear Unit Alternate's parameter is `00`
(27 x 132) or `80` (keep the size; image/fax); any other value is refused `10 03 01 05`
(topic 15.4).  *Superseded by 23.2.1: on the reference only `00` is accepted.*

## 22. Sixth batch (v0.8, 2026-11-22): the book against the reference display

New vectors `z01`-`z14`, recorded before round 5 was finished and run unseen: the engine
before the book audit passed 7 of 14, after it 9 of 14.  OBSERVED; this section rules.

1. **Confirmed from the book:** control byte 2 bit `40` keeps the cursor where it is when the
   keyboard unlocks (z01); truncated orders are refused `10 05 01 21` (z02); a field of
   length 0 is `25`, a bad field attribute `30`, a field running past the screen `28` (z03);
   a Start of Header of length 0 or more than 7 is `2B` (z04); Insert Cursor, Move Cursor
   and Write Error Code's Insert Cursor outside the screen are `22` (z05); a read command
   without its two control bytes is `21` (z07).
2. **Start of Header of length 1** is accepted and the fields after it are defined as usual
   (z04 step 4: the cursor is on the first field's first position).  An error row of 25 in
   the header is accepted and errors then show on row 24.
3. **Erase Input** (z08; the reference keyboard's real key).  It nulls EVERY non-bypass
   field, modified or not; the fields that had MDT on keep it and are sent empty; the cursor
   goes to the Insert Cursor address in force (the home), not to the first field.  In insert
   mode it works and insert mode stays on: no 0013.  This overrides the book.
4. **The system request line** (z12): characters, Backspace and cursor left work in it;
   Insert turns insert mode on; cursor up does nothing; Tab goes to the line's first
   position; Help gives operator error 0006 on the line, the cursor returns to where it was
   before Sys Req, and the keyboard is inhibited.
5. **Roll and fields** (z13): Roll during an operator error is refused `08 2D 01 00`.  Roll
   moves what is on the screen, attribute bytes included, but NOT the format table: the
   field stays at its defined address (Tab goes there, typing shows there).
6. **A held AID key and the next Clear Unit** (z07 steps 4-5): an Enter pressed with no read
   pending was sent when the next record arrived, before that record's fields existed: the
   record carries the cursor (1,2) and no field.  Reproduce as recorded.
7. **The twelve places where SC30-3533 and the vectors disagree.**  In each the vector
   rules.  They are differences between the 5494 and the 2661 (section 0, item 6), or places
   where the books disagree with each other.
   1. **Clear Unit, the cursor** (book 15.3: (1,1), which becomes the Insert Cursor address):
      (1,2) (q03, p23, s32 step 1).
   2. **Clear Unit, the attribute** (book 15.3: an attribute at row 1 column 2): `20` at
      (1,1), nothing at (1,2) (every vector, e.g. q03 step 1).
   3. **Held keys and Clear Unit** (book 15.3 and 15.6.12: Clear Unit, and a Start of Field
      with an FFW, clear any AID request not yet serviced): keys typed behind an Enter
      survive a Clear Unit + Start of Field record and play into the new screen (v14 steps
      3-4; 19.7).  Whether a held AID key survives is not shown.
   4. **The unlock bit and held keys** (book 15.6.1 Table 44 note 3e: it clears all
      unserviced AID requests): a held Enter survives `04 11 00 08` and is sent at the next
      read (p25 steps 6-8).
   5. **Type-ahead's default** (book 16.3.1: off, keys pressed while locked are lost): on.
      Keys are kept (p25, q05, s30, t15, v14).  Hex + K and the keystroke-buffering
      structured field turn it off (b20, b40; 23.2.3).
   6. **Insert Cursor after Move Cursor** (book 15.6.6: the last of the two decides, and an
      Insert Cursor negates an earlier Move Cursor): the cursor is at the Move Cursor address
      (s26 step 6: `14 03 02 13 06 0b` leaves it at (3,2), not (6,11)).
   7. **Read Screen, Read Immediate and the queued read** (book 15.13, 15.19: they do not
      clear a queued read command): they end it.  After a Read Immediate, Enter gives
      `inhibited 1` and no record (s20 steps 7-8); likewise after Save Screen (q08 step 5).
   8. **An unsupported structured field** (book Table 40: `10 05 01 11`, class or type not
      valid): `10 03 01 01` (u01 step 3, `D9 71` sent by Write Structured Field).
   9. **Numeric only** (book Table 48: 0-9, `+`, `,`, `.` and blank; anything else an operator
      error): `-` is accepted too (t18 step 2).
   10. **Right adjust's two fills** (the book disagrees with itself: Table 47 has `101` zero
       fill and `110` blank fill, Table 48 the reverse): Table 47 is right (s13, p08).
   11. **Insert mode and leaving the field** (book 16.2.3.7, SA21-9247 figure 2-9: insert mode
       must be reset before leaving the field; 0013 for cursor keys out of it, Field Exit and
       command keys): Tab, Backtab, Down out of the field, F2 and Field Exit all act in insert
       mode (t12 steps 4, 6, 9, 12; s17 step 9; s18 step 15).  23.2.6: insert mode forbids
       nothing at all.
   12. **Help after Help** (the books disagree with themselves, 16.1.6 and SA21 figure 2-12
       against 16.2.2.2): 23.2.7 settles it.  A second Help does nothing (b34).


## 23. Seventh batch (v0.9, 2026-11-22): your round-5 probe list, recorded

New vectors `b01`-`b44` (your list (b), same numbers; `b01w` is b01 on the 3180-2) and
`c01`-`c11` (your list (c) and three open items).  OBSERVED; this section rules over both
books and over section 21's last paragraph.  New key names in vectors: `hex`, `pa1`, `pa2`,
`pa3`, `cursor-select`.  New in the vector format: on a display with a separate message line
(the 3180-2) at 24 x 80, the message line is written as `row 25` (c05).

Not recorded: b29 (no Field Mark key was found on the reference keyboard), b33 (z08 covers
it), b43 (Test Request: the recorder cannot tell what a TN5250 host would be sent; keep the
RFC's `0200` flag as CHOSEN), c2, c3, c7 and c8 of your list (c).

### 23.1 The book confirmed

b02, b03, b04, b05 (contention `08 2D 01 00` for Clear Format Table, Roll and the three
screen reads in the operator-error and system-request states), b08, b09 (data before a bad order stays: of `04 11 00 08 | 11 07 01 c1 | 02 03 01 c2`, the `c1` is
written at (7,1) and the Repeat to Address backwards is refused `10 05 01 23`; with control
byte 1 `00` the keyboard stays unlocked and the cursor where it was, (3,12)), b12, b13 (Erase to Address: types
`01`, `02`, `03`, `05` are `10 05 01 2D`; `00` and `ff` erase), b14, b15, b16, b17 (256
fields work, the 257th is `29`), b18, b19 (Query Station State: `04 F3 0006 D972 0001`
is answered `0000 88 000C D972 8000 030107 030200`, `... 0000` is answered
`0000 88 0009 D972 8000 030107`, and `... 8000` is refused `10 05 01 12`), b20, b24, b26, b27, b28, b35, b37, b38, b40 (`1111` / `9999`, and
Hex + K does turn type-ahead off), b41, b44.  b10: `1e 0e 0f 1c 3f` are stored as data.

### 23.2 Where the reference display differs from the book

1. **Clear Unit Alternate `80`** (b01, b01w) is refused `10 03 01 05`, like every parameter
   but `00`, at either size.  Section 21's "or `80`" is withdrawn.
2. **`ff` in Write To Display data** (b11) is stored as data; there is no `10 05 01 42`.
3. **Write Single Structured Field** (`04 F4`, b21-b23).  Only keystroke buffering acts:
   - `D9 70` by this command is `10 05 01 12`; a length that does not match is `21`; a
     minor structure other than `03` is `10`;
   - the System/36 mode bit does nothing (b21: an empty field is not sent as blanks);
   - the enhanced-field-exit bit does nothing (b22);
   - a keystroke-buffering structure of length `03` with flag `05 00` is accepted (b23).
4. **Read MDT Fields and the forward edge trigger** (b25, c09): the AID `50` record DOES
   carry the modified fields (`03 0c 50 11 03 0b 81 82`); with Read Input Fields likewise.
   Held for want of a read, it is sent as `50` when the read comes, not as Enter.
5. **Operator error codes** where you had to infer: Field Exit, Field+ or Field- in an
   empty mandatory-enter field is **0021** (b30); Field- with the cursor on a non-digit in a
   numeric-only field is **0026** (b31); a bad hexadecimal digit (first or second), or Hex
   pressed twice, is **0023** (b39); Hex and a code in a numeric-only field is the field's
   own 0009 after the second digit.
6. **Insert mode forbids nothing** (b32, c06).  Roll keys, Print, Clear and Help are sent
   (insert mode then goes off, as for any AID); Erase Input works and insert stays on; Home
   moves the cursor and insert stays on, inside the field or out of it; Dup works; Sys Req
   opens its line with the insert indicator off and Reset brings insert mode back with the
   cursor.  There is no 0013 anywhere.  A Write To Display that defines a field ends insert
   mode; one that only writes data does not (b16).
7. **Help after Help** (b34) does nothing: no second record.  Reset in the post-help state
   changes nothing either (the keyboard stays inhibited until the host answers).
8. **Attn while the host holds the keyboard locked** (b36) is held, and a later unlock by
   control byte alone does not send it.  With a read at the unlock it is sent (b35).
9. **Cursor Select** (b42) is 0037 in a field and 0005 outside one.
10. **Read Screen, Read Immediate or Save Screen followed by another command** (c01) is
    `10 05 01 21`, nothing done.
11. **The system request state's keys** (c04): a command key, Help, a Roll key, Dup, Field-,
    Print, Attn and Clear each give operator error **0006**: the code shows at the start of
    the line (the line's last attribute stays), the cursor returns to where it was, the
    keyboard is inhibited; Reset then clears the line.  Home, Field Exit, Erase Input and
    Delete do nothing there.
12. **A separate message line at 24 x 80** (c05): the 3180-2 shows operator errors on a
    25th line when the screen is 24 x 80; row 24 is not touched.  Question 29 is answered:
    yes.
13. **Writes in the error state on such a display** (b06, b07): a Write To Display is
    accepted while an operator error shows (the keyboard stays inhibited; at Reset the
    cursor is where the write left it).  One that carries a Start of Header is refused
    `08 2D 01 00`, and the keyboard is then still inhibited after Reset: the command had
    already locked it.
14. **Fast cursor keys** (c10, Question 40): leaving a mandatory-fill field that is partly
    filled is 0014, a self-check field that fails is 0015, in either direction.
15. **A bare Read MDT Fields after a Roll or after a write** (c11) arms the read as usual.
    z13's cut-off steps stay unexplained and unreleased.
16. b14: after the refused header the keyboard is inhibited (the command had locked it).

Diacritic keys exist on the reference keyboard (a dead key, then a letter; 0029 when the
pair does not combine) but depend on the keyboard's country; leave them out.

## 24. Eighth batch (v0.10, 2026-11-25): bytes below `40` in Write To Display data

A fault seen with a real host: the engine refused a Write To Display whose text held `1f`
bytes (`10 05 01 10`), and the host's screen was lost.  Two vectors record what the reference
display does.

1. **Every byte below `40` that is not an order of section 4 is data** (OBSERVED b46: `00`,
   `05`-`0f`, `16`-`1c`, `1e`, `1f`, and `20`-`3f`, each written between two letters).  It is
   stored in the position as it is, the address moves on by one, nothing is refused and the
   keyboard state does not change.  `20`-`3f` so stored are attribute bytes as before.  How a
   stored byte below `20` is *shown* is the window's business (a blank is the CHOSEN picture
   until someone records a real tube); the engine keeps the byte.
   The orders remain exactly: `01 02 03 04 10 11 12 13 14 15 1d`.
2. **A whole screen** (OBSERVED b47): one record with a header, repeated Set Buffer Address
   orders, many fields, all of them bypass, ten `1f` bytes in a line of text, and no Insert
   Cursor.  All of it is carried out; the cursor is at row 1, column 1 afterwards (section 4:
   no field that is not bypass); the keyboard is as the vector shows.
