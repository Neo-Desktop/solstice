# System/38 models

The System/38 was sold as fifteen models of two system units, the 5381 and the 5382, in three
hardware generations. The `s38` machine ([s38.md](s38.md)) runs IBM's code for any of them the same
way: the vertical microcode (VMC) on the disk is model-independent, and solstice does not run the
parts that are not (the horizontal microcode and the SCA's own microcode). What a model changes is
what IBM's configuration tools accept and what Link Load puts on the disk. This page says what the
models were and where the model shows. Its sources are listed at the end and in
[references.md](references.md).

The Service Library diskettes `qa/media/s38-media.sh` fetches are a 5381 Model 200's: their machine
configuration record (MCR) names model code `MOD2`, 8,192 K of main storage, a 48 K control store,
one 62PC and a 9332 model 400.

## The models

The MCR names the model by a code, `MOD1` to `MODF`; IBM's order sheets name it by its model number.
The codes fall into three families. Kodiak is IBM's development name for the second: it is spelled
out in the titles of its family's SCA modules (`KODSCA10` "SCA AND IOC1 IMPL TEST KODIAK", `KODSCA15`
"MS TEST - KODIAK"). The third family's modules carry only the prefix GEM (`GEMSCA*`). The expansion
"Gemini" is based on anecdotal accounts, and is not confirmed by the code or documents; this page uses
it for want of a better name. No name for the first generation is known, and this page calls it
**Original**.

| Family | MCR code | Model | System unit | Main storage cycle (ns) | Fastest microcycle (ns) | Control store (K words) |
|---|---|---|---|---|---|---|
| Original | `MOD3` | 3 | 5381 | 1100 | 400 | 8 |
| Original | `MOD4` | 4 | 5381 | 1100 | 200 | 8 |
| Original | `MOD5` | 5 | 5381 | 600 | 200 | 8 |
| Kodiak | `MOD6` | 6 | 5381 | 400 | 133 | 8 |
| Kodiak | `MOD7` | 7 | 5381 | 400 | 133 | 12 |
| Kodiak | `MOD8` | 8 | 5381 | 400 | 133 | 12 |
| Kodiak | `MOD1` | 100 | 5381 | 400 | 133 | 8 |
| Kodiak | `MOD2` | 200 | 5381 | 400 | 133 | 12 |
| Gemini | `MOD9` | 18 | 5382 | 400 | 133 | 12 |
| Gemini | `MODA` | 20 | 5382 | 400 | 67 | 12 |
| Gemini | `MODB` | 400 | 5382 | 400 | 67 | 12 |
| Gemini | `MODC` | 40 | 5382 | 333 | 67 | 12 |
| Gemini | `MODD` | 600 | 5382 | 333 | 67 | 12 |
| Gemini | `MODE` | 700 | 5382 | 267 | 67 | 12 |
| Gemini | `MODF` | 300 | 5382 | 400 | 133 | 12 |

The sales manual's Table A gives two cycle times a model: a "nominal internal cycle per 4-byte
access", which is the main storage fetch cycle, and a "minimum control storage instruction cycle",
the fastest microinstruction cycle. (The papers on the first models in *IBM System/38 Technical
Developments* give 1100 and 600 ns main storage fetch and microcycles of 400-500 and 200-300 ns for
the Models 3 and 5, Table A's figures.)
A control store word is 4 bytes: the MCR's Control Store Size is 32 K or 48 K bytes.

Which system unit each model is follows from SC21-9037-03: its fourth edition was revised "to
include the 5382 Model 9 System Unit". There is no Model 9 in the table: the 9 matches the MCR
code `MOD9`, which the sales manual sells as the Model 18, so this page reads the manual's Model 9 as
the Model 18. The manual gives the 5382 (all models) a 32 MB V=R window where
the 5381's Models 3-8 have 2 MB or 16 MB. The Original and Kodiak codes are 5381s (the Models 100 and
200 by their family: the manual predates them).

Relative internal performance, from the sales manual (Model 4 = 1.00): 3 0.74; 5 1.29; 100 1.29; 6
1.61; 200 1.94; 7, 8 and 300 2.58; 18 2.84; 20 and 400 3.35; 40 and 600 4.39; 700 4.90. solstice
runs every model at the host's speed.

### Main storage, as sold

| Model | Main storage offered |
|---|---|
| 3 | 768 K to 1,536 K in 256 K steps |
| 4, 5 | 768 K to 2,048 K in 256 K steps |
| 6 | 2, 3, 4, 6 MB |
| 7 | 2, 3, 4 MB |
| 8 | 2 to 8 MB in 1 MB steps |
| 100 | 2, 4 MB |
| 200 | 4, 6 MB |
| 18, 20 | 4, 6, 8 MB |
| 300, 400 | 6, 8 MB |
| 40, 600 | 8, 12, 16 MB |
| 700 | 16, 24, 32 MB |

These are the catalogue's sizes. The configuration tools do not check them (below): the Service
Library above is a Model 200's with 8 MB.

### Disk, as sold

Integrated disk is one to six 62PC drives of 64.5 MB each (exactly one on the Model 100, which needs
9332 or 9335 DASD; more than one on the Model 3). External DASD is attached in strings:

| Model | 3370 strings | 9332/9335 strings | Strings in all |
|---|---|---|---|
| 3 | - | - | - |
| 4, 5, 6, 7 | 1 | - | 1 |
| 8, 18, 20, 40 | 2 | - | 2 |
| 100 | - | 1 | 1 |
| 200, 300 | 1 | 2 | 2 |
| 400, 600, 700 | 2 | 4 | 4 |

The 9332/9335 attachment is integrated on the 100-700. The third and fourth strings need the
expansion enclosure and Processor Unit Expansion features #6304-#6306. A string holds one device
type.

The 62PC itself: 512 bytes a sector, 180,224 bytes a cylinder, 64,520,192 bytes; seeks of 9, 27 and
46 ms (track to track, average, maximum), 9.6 ms average rotational delay, 3,125 rpm, 1.031 MB/s.
solstice does not model these timings.

### Other limits, as sold

Local work station devices: 128 on the Model 100, 212 on Models 3, 5 and 7, 256 on the others. Up to
12 SNA/SDLC or BSC lines (4 on the Model 100), and two X.25 ports. The 3430 tape is not on the Model
3, the 3422 not on Models 3-5.

## Where the model shows in the microcode

**The MCR.** The base entry holds the model code at +8 (4 EBCDIC characters; +B is the model digit),
the control store size in K at +22 and the main storage size in K at +26. MCR Update (`#MUMCR`)
shows them on its BASE MCR PROMPT and accepts the fifteen codes. For each family it adapts the SCA's
resident RAM2 data module to the record by a rule table: `IOCSCA08` for the Original family,
`KODSCA08` for Kodiak, `GEMSCA08` for Gemini. A Service Library carries only its own family's
module, so changing the model to another family's code gets "MODULE NOT FOUND" for that module at
the copy to SLV1B.

**What MCR Update checks.** At the copy to SLV1B it checks the DASD in the record against the
model's strings (the table above): a 3370 on a Model 200's second string, or a 9335 on its third, is
refused with "The Base MCR Model 2 does not support the attached DASD". It does not check the main
storage size against the model.

**Which modules Link Load takes.** Each module on the Service Library carries an applicability code
at header +5A; the link loader (`#SMLKLD`) keeps a module whose code names the machine's model (0
names every model). Nearly every module, the whole VMC among them, has code 0. The rest are the
model's or the family's:

* the horizontal microcode, an image a model (`CPURES02` and its overlay `CPUOVL02` are the Model
  200's alone: 12K words, the size of its control store; the loader has codes for each model alone,
  but for Models 7 and 8 only together);
* the SCA's RAM2 data and the SCA-run tests of the processor, control store, main storage and
  channel (`KODSCA*`, for the Kodiak family), and the processor's LSSD test patterns (`CPUPAT07`,
  `CPUPAT08`);
* the IMPL load and the main store maps and dump (`DHIMPL12`, "IMPL 12K LOAD", for the 12K control
  store Kodiaks 200, 7 and 8; `DHMAPS01`, `DHMSSD01`).

solstice runs none of these: its IMPL loads the VMC nucleus from the disk ([s38.md](s38.md)), and
its SCA answers the VMC's requests without running the SCA microcode. So a model's own microcode is
needed only for what the configuration tools check.

## Main storage in solstice

`[machine] main_store` is the machine's main store in MB, 1 to 32. The VMC does not read it: it
takes the number of frames from the control address table (CAT) Link Load writes into the nucleus on
the disk, the sizes of the primary directory (PD) and hash table (HT) there, which Link Load
computes from the MCR's main storage size. Declare the MCR's size: a CAT that names more frames than
`main_store` names frames the machine does not have.

**32 MB is the System/38's limit**, not only the catalogue's. A frame is 512 bytes, and a frame's PD
index is 16 bits everywhere: in the hash table's entries, the PD's chain links, and the operands of
LPDEA, LPDEAR, IPDE, RPDE, EPDE and RRCRR (SC21-9037-03, chapters 8 and 10). 65,536 frames are 32
MB, the 5382's V=R window (SIDs 0100-02FF). Link Load follows: it counts frames in 16 bits, so it
wraps above 32 MB (an MCR of 48 MB gets a 16 MB directory). The MCR itself sets no 32 MB limit: it
keeps main storage in K in a halfword, which holds up to 65,535 K, just under 64 MB (65,536 K is saved as 0 without
complaint). solstice refuses a `main_store` above 32.

**Models 3, 4 and 5** ignore the high-order 4 bits of a PD index and bit 0 of an HT index
(SC21-9037-03, chapter 8), so a PD of at most 4,096 frames (2 MB). solstice applies that when the
CAT's PD has 4,096 entries or fewer.

## Sources

* IBM Canada Ltd. Sales Manual, *5381 System Unit* (M 5381.1-5381.21, June 1987): Tables A, B and C
  (model, main storage, integrated disk), the relative performance figures, the DASD string table,
  the 62PC figures, the special features and their limits.
* *IBM System/38 Internal Microprogramming Instructions, Formats, and Functions* (SC21-9037-03): the
  V=R windows and the PD and HT sizes by system unit and model, and the index widths.
* *IBM System/38 Technical Developments* (G580-0237-1): R. L. Hoffman and F. G. Soltis, "Hardware
  organization of the System/38"; N. C. Berglund, "Processor development in the LSI environment"; M.
  N. Donofrio, B. Flur and R. T. Schnadt, "Memory design/technology for System/38" -- the Models 3
  and 5.
* The Service Library itself: MCR Update (`#MUMCR`), its rule tables and its messages; the link
  loader's applicability codes (`#SMLKLD`); the module headers. What MCR Update accepts and refuses
  was measured by running it in solstice.
