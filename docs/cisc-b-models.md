# The AS/400 B models

The first AS/400s, announced in June 1988, were nine B models: the 9404 B10 and B20, deskside
units with their devices built in, and the 9406 B30 to B70, rack systems with every device behind
a feature card. solstice declares one of them, the 9404 B10 (`init --model B10`), the machine
OS/400 V1R1 installs and runs on ([OS/400 V1](impi.md#os400-v1)). This page says what the B
models were, what IBM's licensed internal code (LIC) knows of them, and what tells one from
another. Its sources are listed at the end and in [references.md](references.md).

## The models

| Model | Announced | Processor feature | RAMP-C, 1988 / later | Main storage MB, standard / maximum | Store slots | System I/O buses | Card slots, base / maximum | Disk maximum | Lines | Workstation controllers |
|---|---|---|---|---|---|---|---|---|---|---|
| 9404 B10 | 1988 | 2508 | 1.0 / 1.0 | 4 / 8 (later 16) | - | 1 | 4 / 4 | 945 MB (later 2.4 GB) | 8 | 1 twinax and 2 ASCII |
| 9404 B20 | 1988 | 2509 | 1.3 / 1.7 | 4 / 16 (later 28) | - | 1 (later 1-2) | 4 / 4 (later 9) | 945 MB (later 4.8 GB) | 8 (later 14) | 1 and 2 (later 2 and 4) |
| 9406 B30 | 1988 | - | 1.5 / 1.4 | 4 / 36 | 2 | 1 | 5 / 14 | 6.8 GB | 16 | 3 |
| 9406 B35 | later | 2512 | - / 1.6 | 8 / 40 | 2 | 1 | 5 / 14 | 13.7 GB | 16 | 4 |
| 9406 B40 | 1988 | - | 2.3 / 2.0 | 8 / 40 | 2 | 1 | 5 / 24 | 6.8 GB | 32 | 5 |
| 9406 B45 | later | 2513 | - / 2.3 | 8 / 40 | 2 | 1 | 5 / 24 | 13.7 GB | 32 | 6 |
| 9406 B50 | 1988 | 2502 | 3.5 / 3.2 | 16 / 48 | 2 | 2 | 10 / 39 | 13.6 GB | 32 | 8 |
| 9406 B60 | 1988 | 2503 | 5.5 / 5.2 | 32 / 96 | 4 | 3 | 13 / 71 | 27.3 GB | 32 | 12 |
| 9406 B70 | later | 2518 | - / 7.0 | 32 / 192 | 4-5 | 3 | 13 / 71 | 54.8 GB | 48 | 20 |

The 1988 figures are the announcement letters' (ENUS188-088 for the 9404, ENUS188-089 for the
9406); "later" figures are the *AS/400 CISC System Builder*'s, which describes the machines as
they ended up, with later disk and storage features and the B20's #7100 expansion unit. RAMP-C is
IBM's relative performance, the B10 with 16 MB and 945 MB of disk being 1.0. The processor
features are the ones the LIC's model table gives (below); the B30 and B40 have none there.
The B35, B45 and B70 came after OS/400 V1R1, whose model table does not list them.

**Every B model has its own model-unique LIC**, shipped on tape with the system unit and with a
model upgrade (ENUS188-088, ENUS188-089): 76.0 MB of LIC on a 9404 and 94.0 MB on a 9406
(ENUS288-287). The tape's file is named `QFILEMCD.<processor feature>.<model>`; the B10's is
`QFILEMCD.2508.B10`. OS/400's processor-based software groups follow the models: B10 D5, B20 E5,
B30 F5, B40 G5, B50 H5, B60 J5 (B35 F5, B45 G5, B70 K5).

## The 9404 B10 and B20

The 9404 system unit (ENUS188-088) holds the processor with 4 MB of main storage, one system I/O
bus with four card slots, two 315 MB disk units (a third needs the #5133 feature power supply), a
120 MB quarter-inch cartridge tape, and the **multifunction I/O processor** (MFIOP, card type
2507) that drives the disks, the diskette, the tape and two communication lines. Line 1 is for
electronic customer support. One workstation controller is a specify: the #9140 twinax
controller (card type 6140) or the #9141 ASCII controller. The B20 is the B10 with processor
feature 2509, more main storage, and in its later form the #7100 expansion unit (four more disk
units, a tape, a diskette and five card slots).

| Feature | What | Card slots | Maximum |
|---|---|---|---|
| #1101 | Battery power unit (at least 5 minutes) | 0 | 1 |
| #4104 | 4 MB main storage card | 1 | 1 |
| #4114 | 4 MB storage expansion, onto a #4104 (B20 only in 1988) | 0 | 2 |
| #5133 | Feature power supply (for a third disk unit) | 0 | 1 |
| #6100 | 315 MB 5.25-inch disk unit (two standard) | 0 | 1 more |
| #6131 / #6132 | 5.25-inch / 8-inch diskette unit | 0 | 1 of either |
| #6140 / #9140 | Twinax workstation controller: two 4-port attachments, 40 devices | 1 | 1 |
| #6141 / #9141 | ASCII workstation controller: 6 ports, 18 devices | 1 | 2 |
| #6142 | ASCII 12-port attachment, onto a #6141 | 0 | 1 a #6141 |
| #6150 | Three-line communication controller (TLCC), 192 Kbps in all | 1 | 2 |
| #6151 / #6152 / #6153 | X.21 / EIA 232 / V.35 line adapter (on a TLCC; #6151 and #6152 also on the MFIOP) | 0 | - |
| #6160 | 4 Mbps Token-Ring adapter | 0 | 1 |

The #6100 as ENUS188-088 gives it: 512-byte sectors, 504 sectors (258,048 bytes) a cylinder,
1,223 cylinders, 315,592,704 bytes, 3,283 rpm, 21.5 ms average access, 1.25 MB/s. solstice's
6100-015 is that size (0x967C8 sectors); it does not model the timings.

The System Builder's tables of B and C model features have their column headings shifted by one
after the main storage table: the first column of each later table is the B10's, though headed
B20.

### What the LIC knows of a B10

**Its model.** The LIC's model list is an IML load, `8070011E`: in V1R1 it lists the A10 to A40
and the B10 to B60, and from V2R1 it adds the B70, B35, B45 and the C and D models. A second
table, `807002F1` (V2R1 to V3R2), has a row per model with its RAMP-C rating times ten, its
system I/O bus count and its processor feature; the bus counts are the System Builder's, and the
ratings V3R2's (V2R1 gives the B45, B60 and B70 one or two more).

**Its main storage cards.** V1R1's `8070011E` also lists storage card types: 88 = #4104,
89 = #4104 and #4114, 99 = #4104 and two #4114s. That these are one card with none, one and
two expansions is a reading of the names. solstice presents a B10's main storage as one entry
of the main storage VPD, not as cards; V1R1 takes main storage's extent from that entry.

**Its disk units.** V1R1 accepts five disk units (a table at `#ITLSCON`+0x670, the same in
every disk module):

| Unit | Class | Second byte | What |
|---|---|---|---|
| 9332-200 | 1 | 1 | 9406, migration only |
| 9332-400 | 1 | 2 | 9406 |
| 9335-B01 | 2 | 2 | 9406, behind a 9335-A01 |
| 6100-015 | 3 | 1 | 9404, 315 MB |
| 0671-015 | 3 | 1 | the 6100's own drive, below |

The second byte matches the units' actuators (one on a 9332-200, two on a 9332-400 and a
9335-B01), which is probably what it is. V1R1's disk controllers are the 2507-001 (the B10's
MFIOP), the 2600-001 and the 6110-001.

**The 0671.** The 6100 is an IBM 0671 SCSI drive under another name. The MFIOP's disk code
(IML load `81740702`, 68000 code) compares a drive's SCSI inquiry data with vendor `IBM ` and
product `0671`, and on a match records the unit as type 6100, with the model, level and serial
from the inquiry data. The service tools' unit type tables give the 0671 and the 6100 the same
name, `LEE`. So a B10's operator saw 6100s, and solstice declares the B10's units as 6100-015;
it does not offer 0671-015.

**Its model-unique tape.** What makes the install ask for the model-unique tape is the
load-source IOP's card type, not the model. With a 2507 MFIOP, Restore LIC (function 24 of the
stand-alone utility, V1R1 and V2R1) asks for `QFILEMCD.<feature>.<model>` (SRC A6xx6051),
naming the processor feature and the model from the processor's entry of the system VPD. Once
it has read the tape it requires the tape's control-store load to be the one the VPD names,
and stops with B6006168 otherwise (words 14 and 15 the tape's and the VPD's). With another
load-source card type nothing is asked or checked. The control-store load is the processor's:
the service processor reads it from the processor's bus control unit, and no LIC table maps
models to loads. The B10's is `81740110`, the load on its model-unique tape, and solstice's B10
declares it.

Of the tape, Restore LIC reads little. It finds the file by its name. From the file's first
block of 512 bytes it takes the length of the body at +4 (which sizes the control store's place
on the load source), the mark `VPD` at +0x19 and the control-store load at +0x1C. It copies the
body, the processor's control store, to the load source without looking at it. solstice does not
run from a control store, so `init --model B10` composes a stand-in tape,
`storage/model-unique-lic.tap`: that one file under its name, the first block with those fields
and a body of zeros. Load it when Restore LIC asks (`solstice media DIR --tape load
DIR/storage/model-unique-lic.tap`); it is write-protected. A disk installed with it carries a
control store of zeros, which a real B10 could not run from. The tape that came with a B10
serves as well.

V2R1, V2R3 and V3R2 install on solstice's B10 the same way: from the release's distribution
tape, with the B10's model-unique tape or the stand-in loaded when Restore LIC asks for it, to
an IPL of the operating system, its install from the same tape and sign-on.

**Its disk space.** OS/400 Release 1 needs 110.0 MB plus 12 % of the installed licensed
programs, the LIC, and disk equal to main storage for the main storage dump (ENUS288-287).

## The 9406 B30 to B70

The 9406 is rack-mounted, in 9309 racks, and nothing in it is built in: every device is behind a
feature card on a system I/O bus (ENUS188-089). The smallest system is the system unit, one
#6040 twinax workstation controller (the console must be on it), 400 MB of 9332 or 9335 disk,
one tape unit (2440, 9346 or 9347), and the Base Communications Subsystem (two lines, line 1 for
electronic customer support).

| Feature | What | Card slots | Maximum, B30 / B40 / B50 / B60 |
|---|---|---|---|
| #3054 / #3055 / #3060 | 4 / 8 / 16 MB main storage (B60: #3060 only) | a storage slot | 2 / 2 / 2 / 4 slots |
| #5030 | I/O card unit, extends one bus | 1 a bus | 1 / 2 / 3 / 6 |
| #6110 | Magnetic storage device controller (IPI-3): 9332-200 (migration only), 9332-400, 9335-A01 and B01, 9347, 9331-001 and 002 | 1 | 1 standard, and 2 / 2 / 5 / 8 more |
| #6040 | Twinax workstation controller, an external 8-port box, 40 devices | 1 | 3 / 5 / 8 / 12 |
| #2601 | 9346 quarter-inch tape controller | 1 | 1 |
| #2602 | 2440-A12 half-inch reel tape attachment | 1 | 2 / 2 / 4 / 4 |
| Base Communications Subsystem, #6220-#6224 | 2 lines, 4 or 8 when built | 1-3 | 1 |
| #6230-#6239 | 2-, 4- and 8-line communications subsystems (EIA 232, X.21, V.35) | 2-5 | by slots and lines |
| #6240 | 4 Mbps Token-Ring subsystem | 2 | 2 |

The #2601, #2602 and #6110 cannot go in a #5030. Standard main storage plus 16 MB a storage
slot is each model's maximum (the B60's 32 + 4 x 16 = 96), so V1R1's storage card type 3030 is
probably the B60's base storage; the other 9406 types are 3054, 3055 and 3060, and V2R1 adds
3061 and 3110.

The disks are the 9332-200 (200.3 MB, one actuator), the 9332-400 (400.6 MB, two) and the
9335-A01 controller with up to four 9335-B01s (855.8 MB, two actuators each). System/36 and
System/38 9332s and 9335s could move to a 9406. The System Builder names #2602 "Processor
Expansion", which it was not in 1988; the 9336 and 9337 disks and the 3422 and 3430 tapes are
later.

## What solstice models

solstice's `B10` is a 9404 B10 as V1R1 needs it: the 2507 MFIOP as the load-source IOP,
processor feature 2508, the model in the processor's VPD entry, control-store load `81740110`,
a 6140 twinax workstation controller, a 6100-015 disk unit (`--disk-unit 2=6100` declares the
second a B10 shipped with), and a 5225 printer. It differs from a B10 in what V1R1 does not
check ([OS/400 V1](impi.md#os400-v1)): its tape unit is the D02's 6341, it takes main storage
beyond a B10's 16 MB, up to 255 MB, and the machine type stays 9402.

The other B models are not declared. The B20 is the B10's hardware with processor feature 2509,
and its install would ask for `QFILEMCD.2509.B20`, a tape solstice's media do not include. The
9406 models need what a 9404 has built into its MFIOP as separate IOPs: a 6110 with 9332 and
9335 units, a 6040, a 2601 and the Base Communications Subsystem, and the B50 to B70 need more
than one system I/O bus.

## Sources

* *AS/400 CISC System Builder* (IBM, 2000), chapter 5 (the 9404 B models and their features),
  chapter 6 (the 9406 models), chapter 10 (features and card types): the models as they ended up.
* IBM announcement letters ENUS188-087 (the AS/400, 21 June 1988), ENUS188-088 (the 9404 System
  Unit) and ENUS188-089 (the 9406 System Unit): the models, features and limits as announced,
  the 6100's figures, the model-unique LIC.
* IBM announcement letter ENUS288-287 (OS/400 Release 1): the LIC's size and OS/400's disk space.
* The licensed internal code itself: the model and storage card tables (IML load `8070011E`),
  the model ratings and bus counts (`807002F1`), the disk unit table (`#ITLSCON`), the MFIOP's
  disk code (`81740702`) and the service tools' type tables (`#IDEBLDM`, `#IDESAVR`). What
  Restore LIC asks and checks was measured by running it in solstice.
