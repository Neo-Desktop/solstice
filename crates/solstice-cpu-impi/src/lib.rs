//! The IMPI processor of the CISC AS/400.
//!
//! IMPI is the instruction set of the CISC AS/400: the System/38's instructions plus the AS/400's
//! additions. The licensed internal code is written in it, and the programs a user compiles are
//! translated into it. This crate is the processor that runs them: the decoder, the disassembler
//! and the system processor. It depends on `solstice-processor` alone. The machine around the
//! processor, with the service processor and the I/O processor on its bus, is
//! `solstice-machine-impi`, described in `docs/impi.md` at the repository's root.
//!
//! ```sh
//! cargo test -p solstice-cpu-impi
//! ```
//!
//! The tests need no outside data.
//!
//! | module | what it holds |
//! |---|---|
//! | [`decode`](mod@decode) | the opcode table, with a [`Status`] for every form, and the decoded [`Instruction`](decode::Instruction) |
//! | [`disasm`] | the text of one instruction, in the [`Named`](disasm::Style::Named) or the [`Architected`](disasm::Style::Architected) style |
//! | [`system`] | [`SysImpi`](system::SysImpi), the processor, which implements `solstice_processor::Processor`; [`Bus`](system::Bus), the trait the machine's bus implements; [`Observer`](system::observe::Observer), the hook an instrument attaches through |
//! | [`address`] | the address types: real, virtual, frame, page, TDE |
//! | [`decimal`] | packed and zoned decimal arithmetic |
//!
//! # The processor
//!
//! The IMPI processor is the system processor of the CISC AS/400 as solstice runs it. On the real
//! machine the system processor was a microcoded engine. Its horizontal microcode gave the
//! licensed internal code the task dispatcher, the queues, the supervisor linkage, the timers and
//! address translation beside the instruction set itself. This crate is both layers in one.
//!
//! Four terms recur below.
//!
//! | term | meaning |
//! |---|---|
//! | TDE | Task dispatching element, the 256-byte record that holds a task's registers and state. The processor runs the first TDE on the prime task dispatching queue (TDQ). |
//! | CAT | Control address table, the fixed table in low main store where the processor and the licensed internal code keep the addresses they share. |
//! | SVL | Supervisor linkage, a call through the table in the CAT. A program exception is SVL 0. |
//! | step | One IMPI instruction fetched and executed. |
//!
//! ## What it does for the guest
//!
//! The processor runs the vertical licensed internal code of whichever release the machine
//! provides. It also runs the programs that code translates for the user. It starts from main
//! store as the IML hand-over leaves it, and runs the first task on the prime TDQ.
//!
//! | the processor | what it does |
//! |---|---|
//! | dispatching | It dispatches tasks by priority. It preempts a running task when a higher one becomes ready. |
//! | waits | A receive that finds nothing moves the task to the object's wait list. The task re-executes the receive when a send wakes it. |
//! | queues | Tasks exchange messages over send/receive queues and counters. |
//! | supervisor linkage | An SVL calls through the table in the CAT. It saves the caller in a call/return element (CRE). |
//! | exceptions | A program exception is SVL 0, with the faulting address in B1. |
//! | timers | The processor keeps the time of day, the clock comparator, interval timer 2 and the task interval timer. |
//! | translation | A V=R address names real storage directly. Every other address goes through the hash table to the page directory. |
//! | page faults | A page not in main store raises a page fault, which the licensed internal code serves itself. The faulting instruction is nullified and runs again. |
//! | bus I/O | Bus operations go to the machine's bus. The completions and messages the units send come back into main store. |
//!
//! ## Registers and tags
//!
//! * sixteen 6-byte base registers, B0-BF
//! * the halfword registers R0-RF, the low two bytes of each base register
//! * the byte registers r0-rF, the bytes of R8-RF
//! * the word registers W0-WF, the low four bytes of each base register
//! * sixteen floating-point registers
//! * the instruction address and the condition code
//!
//! Main store carries one tag bit per 16-byte quadword. The pointer stores set it, and every other
//! store resets it.
//!
//! ## The decoder
//!
//! The decoder turns the bytes at the instruction address into one typed form. The processor
//! executes that form, and the disassembler prints it. The length comes from the first byte alone
//! (SC21-9037-03 p. 2-14). Opcodes `00-3F` are two bytes long, `40-9F` four and `A0-FF` six.
//! Eighteen first bytes are extended opcodes, whose meaning an extender nibble in the second byte
//! completes: `0D 0E 51 5A 6D 71 78 79 80 83 91 9F A1 AE BE CE EC ED` (`9F` on the AS/400; on
//! the System/38 it is ALHBL whatever byte 1 holds).
//!
//! Every first byte has a definition with a [`Status`]. The status says what the form is to the
//! processor.
//!
//! | status | meaning |
//! |---|---|
//! | [`Documented`](Status::Documented) | Assigned by SC21-9037-03 and executed as the manual gives it. |
//! | [`Undocumented`](Status::Undocumented) | An AS/400 addition the manual does not describe, executed as the licensed internal code uses it. |
//! | [`Undefined`](Status::Undefined) | No meaning. Executing it stops the run as unimplemented. |
//! | [`NotInstruction`](Status::NotInstruction) | Reserved bytes, met as zero fill, trap halfwords or data: `00`, `40` and `FF`. |
//!
//! An extender nothing names decodes to `UNKNOWN(bytes)`. The bytes are kept, and executing them
//! stops the run. The decoder never guesses an operand layout.
//!
//! ## The disassembler
//!
//! The disassembler prints one decoded instruction as text, in one of two styles.
//!
//! | style | what it prints |
//! |---|---|
//! | [`Named`](disasm::Style::Named) | The extenders resolved and the AS/400 additions by name, `STTOD`, `MVWI`, `LSGB`. An unassigned form prints as `UNKNOWN(bytes)`. |
//! | [`Architected`](disasm::Style::Architected) | The compact listing: this crate's mnemonic, the extender and the operands as the formats give them, one text per form. |
//!
//! `solstice dis --impi` prints the named style, and `--architected` the compact one. The stop
//! dump's ring of last instructions uses the compact one.
//!
//! ## How you use it
//!
//! | where | what you see |
//! |---|---|
//! | declaration | `--main-store` sets main store in MB. `[clock] source` chooses the time source, `"host"` or `"instructions"` with `rate`. |
//! | commands | `solstice dis --impi` disassembles IMPI, with `--architected` for the compact form. `boot --log-level verbose` writes the processor's trace. |
//! | log | `IMPI\|` lines in the trace. An `UNIMPLEMENTED` stop names the instruction, its address and its task. |
//! | files | None of its own. The processor's state and main store are part of the machine's snapshot. |
//!
//! ## What it does not do yet
//!
//! * The address compare set by `4B` SACM compares the stores of the IOPs into main store, but not
//!   their fetches. The address compare is not kept in a snapshot, so a resumed run starts with it
//!   reset.
//! * No I/O unit puts back a task that `69` SENDMW took off the TDQ. The message SENDMW sends
//!   (an SRM) has a TDE field at +0x7A. That field is the I/O unit's to use, and the AS/400's
//!   buses have none.
//! * `A9` SCANR stops the run when its second operand is not zero.
//! * AP, SP and CP read their digits unchecked.
//! * The floating-point registers are not saved across a task switch.
//! * `78 e7` LXSF of a short not-a-number, and `78 eF` STRF of a value with no finite normal
//!   short form (an infinity, a not-a-number, a magnitude below the smallest normal short or
//!   rounding past the largest), stop the run. So do `0E e3` TSFR and `0E e8` LXSFR of a
//!   register value no short float holds, LXSFR of a not-a-number, and the float register forms
//!   `0E e7` SPSFR and `0E eB` SETTM.
//! * An AS/400 addition met in an operand shape the processor does not know stops the run and
//!   names the form.
//! * Program-event monitoring is not modelled. `6D eD` SETPEM is a no-op.
//! * One processor. `6D eA` STWST reports 0 for any processor other than the first.
//!
//! ## Where the code lives
//!
//! [`decode`](mod@decode) holds the opcode table and [`Instruction`](decode::Instruction),
//! [`disasm`] the text, and [`system::SysImpi`] the processor, which implements
//! `solstice_processor::Processor`. The machine's bus implements [`system::Bus`]. An instrument
//! attaches through [`system::observe::Observer`].
//!
//! # The instruction families
//!
//! Each table below is one family as the code groups it: one module under `decode/` and its
//! executor under `system/`. A row is a form, or a group of forms that behave alike, and the
//! right-hand cell says what the form does. "As the manual" means SC21-9037-03. An AS/400 addition
//! carries this crate's name, and the semantics the licensed internal code's use
//! of it fixes.
//!
//! One form the opcode table assigns is implemented only in part: `A9` SCANR, for a zero second
//! operand. Met otherwise in a run, SCANR stops the run and names the instruction. The census test
//! in `system/fragments.rs` holds the list.
//!
//! ## Binary
//!
//! | form | what it does |
//! |---|---|
//! | the S/38 shifts, byte, halfword and base-register forms: register, immediate and storage (`SLL`..`SRA`, `ALBR`..`CLHR`, `CLBRI`..`CLHRI`, `LB`..`STM`, `ALH`, `CLH`, `71`, `79 e0-e2`, `80 e0-e5`, `91 e0`, `NBI`..`TMBI`, `AHI`..`CLHI`, `MVBIP`, `MHS`, `DHS`, `EC e0` MWS, `ED e0` DWS) | as the manual |
//! | `EC e1` MLWS, `ED e1` DLWS | MWS and DWS on unsigned operands: the doubleword gets the word at the first operand + 4 times the word at the second; the doubleword divided by the word, the remainder in its first word and the quotient in its second; CC unchanged |
//! | `CLAR` | CC 3 when the two addresses are in different segment groups |
//! | `5A e1` SETIND | the byte gets F1 when the CC is in the mask, else F0 |
//! | `72` TRIM | R15 the length less the trailing bytes equal to the second operand |
//! | `BE e8` SSCA | stores and sets the computational attributes: the TDE's exception mask, occurrence bits and rounding mode |
//! | `61` SLHCT | shifts the halfword left until a 1 leaves it, counting |
//! | `51 e2` SLLW, `51 e3` SRLW | W shifted by (immediate >> 8) + 1 |
//! | `A1 00` MVWI | the word gets the immediate, sign-extended |
//! | `51 e1` TWI | tests byte (immediate >> 8) of W under the immediate's low byte |
//! | `51 e4` AWI, `51 e5` CWI | add and compare logical, the immediate zero-extended |
//! | `51 e6` LWI | loads the immediate sign-extended |
//! | `51 e7` NWI | adds the immediate sign-extended, CC from the result's sign |
//! | `51 e8` CWI2 | signed compare, the immediate sign-extended |
//! | `51 e9` LWIH | subtracts the immediate; CC as SLHR: 1 borrow, 2 zero, 3 nonzero |
//! | `51 eA` SLLWR, `51 eB` SRLWR | W shifted logically by R(immediate >> 12) |
//! | `51 eC` SLWR, `51 eD` | W shifted arithmetically by R(immediate >> 12) |
//! | `51 eF` | W plus the immediate in pages |
//! | `5A e2`, `5A e3` | B plus the signed word, the signed halfword, at the operand |
//! | `5A e4` | B plus the signed W the B2 field names; a nonzero displacement stops the run |
//! | `5A e5` SCANZ | scans r + 1 bytes for a zero byte: its offset in r and CC 0, else CC 1 |
//! | `5A e6` SETB04I | takes a byte interlock: ORs X'04' into the byte, registers and CC unchanged; the interlock already held, or a nonzero high nibble, stops the run |
//! | `05`, `07`, `06` | W plus and minus W, CC by the sign; a signed compare of two Ws |
//! | `16` MWR, `17` DWR, `27` | W times W; W divided by the word register W(r2), the quotient; W times W, CC unchanged |
//! | `1D` OWR, `2C` NWR, `2D` XWR | OR, AND, XOR of two Ws, CC as a test under mask |
//! | `26` ADDRW | B plus W |
//! | `33` AWR, `34` SWR, `35` CWR | add, subtract, compare of two Ws, logical |
//! | `0E eC` CSBBH, `0E eD` SXW | the low byte, the low halfword, sign-extended |
//! | `0E eE` CSBHB, `0E eF` | halfword to byte, word to halfword: no-ops |
//! | `88` LW3, `89` STW3 | W from, and to, a 3-byte field |
//! | `91 e2-e4` NW, OW, XW | AND, OR, XOR the word at the operand into W |
//! | `91 e5` LHW | loads the halfword sign-extended |
//! | `91 e6` MW, `91 e8` LW, `91 e9` STW, `91 eA` CW, `91 eB` CW2 | multiply, load, store, compare logical and signed, the word at the operand |
//! | `91 eC` AW, `91 eE` SW; `91 eD` AWN, `91 eF` SWN | add and subtract, logical and signed |
//! | `91 e7` | divides W by the word, signed, the quotient |
//! | `79 e6`, `79 e7` | W times the word at the operand; W divided by W, the quotient |
//! | `A1 01` AWIS, `A1 02` CWIS | add to and compare the word at the operand, the immediate sign-extended |
//! | `A1 03` MVZ, `A1 04` CNT | move and compare up to 256 bytes through a zero byte; CNT's CC 0 equal, 1 low, 2 high, 3 no zero byte |
//! | `A1 r5` MVCATR | MVCAT of r + 1 bytes |
//! | `A1 06` CPTR | compares bytes 8-F of two pointers, unsigned: CC 0 equal, 1 low, 2 high |
//! | `A1 rD` IXW, `A1 rF` LWI32 | B plus (word - 1) times the immediate, a signed 1-based index (0 = the entry before the first); W gets the 32-bit immediate |
//! | `80 e6` LMFC, `80 e7` STMFC | load and store machine facility control: no-ops |
//! | `80 e8` SETCA, `80 e9` LCA | set, and OR-load, the selected bytes of the computational-attributes word |
//! | `80 eA` LCCB | byte register r gets the CC as one bit of four (CC 0 = 8 ... CC 3 = 1); the operand is not read |
//! | `7D` CSH | as the manual |
//! | `BE e9`, `BE eA`, `BE eB`, `BE eC` | compare and swap 1, 2, 4 and 8 bytes; `eC`'s 8 bytes hold a 6-byte address right-aligned |
//!
//! ## Character
//!
//! | form | what it does |
//! |---|---|
//! | `AC`, `SC`, `CC`, `ZAC`, `ALC`, `SLC`, `CLC`, `NC`, `OC`, `XC`, `MVC`, `MVNN`, `MVNZ`, `TR`, `TRT`, `TRR`, `MVCR` | as the manual |
//! | `BC` MVZN, `BD` MVZZ | as the manual |
//! | `CF` SCAN | as the manual |
//! | `EA` CLCL, `EB` MVCL | a zero-length operand is not fetched |
//! | `BE e7` CVTSC | SNA to character: decompression, record separators, transparency; the cases the manual leaves undefined stop the run |
//! | `E9` CLCR | leaves the registers at the first difference |
//! | `A9` SCANR | scans r(high) + 1 bytes for the byte in r(low): its offset and CC 0, else CC 1; a nonzero second operand is not implemented |
//! | `AA` FILLR | fills the operand with a register's byte for a register's length + 1 |
//! | `A7` | moves L + 1 bytes |
//! | `BE eE` | CC 0 |
//!
//! ## Decimal
//!
//! | form | what it does |
//! |---|---|
//! | `AP`, `SP`, `CP`, `MP`, `DP`, `CVPB`, `CVBP`, `MVPS`, `MVPSZ`, `CVZPB`, `CVPZC`, `CVZPC` | as the manual, with its exception codes |
//! | `F6` CVZP | moves the digit nibbles unchecked, with no reduction through a decimal value |
//! | `F5` CVPZ | copies the digit nibbles unchecked |
//! | `63` EDPD | the address of the first significant character goes to BF; B1 is untouched |
//! | `D2` CVZPX, `D3` SRPX, `D4` ZAPX | zoned to packed, packed shifted by r(F), packed zero-extended |
//! | the packed operands of `AP`, `SP`, `CP` | each digit read modulo 10, signs B and D negative, no data exception |
//!
//! ## Floating point
//!
//! | form | what it does |
//! |---|---|
//! | `AE e1-e4` ASF, SSF, MSF, DSF; `AE e8` CVSFB; `AE e9` CVBSF | IEEE single precision, round to nearest; DSF with two or three operands by B3 |
//! | `AE e8` CVSFB, `CE e8` CVLFB | to a binary integer by the task's rounding mode (TDE +A0 bits 1-2, set by SSCA: toward positive infinity, toward negative infinity, toward zero, to nearest), or by decimal round when the options ask it; CVSFPD/CVLFPD and CVSFDF/CVLFDF round the same way; the arithmetic and the conversions to a float (CVLSF, CVBSF/CVBLF, CVPDSF/CVPDLF, CVDFSF/CVDFLF) round to nearest whatever the mode |
//! | `AE e6` CVSFBT | short float to binary, truncated toward zero, as CVLFBT |
//! | `AE eA` CVSFPD | short float to packed, its exact decimal value rounded to the fraction digits by the task's rounding mode or, when the options ask it, decimal round; preferred signs F and D |
//! | `AE eC` CVSFDF, `CE eC` CVLFDF | float to decimal form (a packed exponent and significand, the digit counts in R(F), the float at B(E)); options bit 8 decimal round, else the task's rounding mode |
//! | `AE eD` CVDFSF, `CE eD` CVDFLF | decimal form to float, rounded once to the nearest; overflow (`28`) and, for a nonzero value below the smallest normal, underflow (`2A`), each suppressing the operation when the TDE's mask allows |
//! | `AE e7` CVSLF, `AE eB` CVPDSF, `AE e0` CSF, `AE eE` and `eF` CSFMF1/2 | as the manual; CSFMF as CLFMF; a bad packed operand is the data exception `1E` |
//! | the `CE` long-float group: CLF, ALF, SLF, MLF, DLF, CVLSF, CVLFB, CVBLF, CVLFPD, CVPDLF | IEEE double precision |
//! | `CE` CVLFBT | long float to binary, truncated |
//! | `CE eE` CLFMF1, `CE eF` CLFMF2 | sine, cosine, tangent, arctangent, exponential, logarithm and square root by a halfword register; power; every other function code (CSFMF too) is the implicit SVL with index = the opcode, as the manual's implicit SVL instructions, B1/B2 the operands, r(E) the I-byte |
//! | the floating-point exceptions | zero divide (`2E`), overflow (`28`) and invalid (`42`), each only when the TDE's mask allows; masked, the IEEE result is stored; an infinite operand gives infinity without overflow; CSFMF2's power has specification (`18`) cases of its own, whatever the mask |
//! | the packed-decimal conversions CVSFPD, CVPDSF, CVLFPD, CVPDLF and the MF2 forms CSFMF2, CLFMF2, routed (`SysImpi::route_implicit_svl`, the chassis's `[debug] implicit_svl`) | the implicit SVL with index = the opcode in place of the operation, before any operand is read: B1/B2 the operands, r(E) the I-byte; the processor computes them unless told, the chassis's default routes CVSFPD, CVLFPD, CSFMF2 and CLFMF2 |
//! | `08-0C` CSFR..DSFR, `1C` LFR, `38-3C` CLFR..DLFR | register to register, short results rounded to single |
//! | `0E e0` SQRLFR, `0E e1` SQRSFR, `0E e4` CPLFR, `0E e5` CPSFR | square root, negate; the square root of a negative or of an unmasked not-a-number is the invalid operand exception `42`, or the masked not-a-number when the TDE masks it |
//! | `0E e2` TLFR | the CC from F(n) against zero: 0 zero, 1 negative, 2 positive, 3 not a number; F(n) unchanged |
//! | `0E e3` TSFR | TLFR on the short value in F(n) |
//! | `0E e6` SPLFR | F(n) <- its magnitude (the sign bit cleared); CC unchanged |
//! | `0E e8` LXSFR | F(n) <- the short value in F(n) extended to long, so unchanged; CC unchanged |
//! | `78` CSFRS..DSFRS, LSF, STSF, CLFRS..DLFRS, LLF, STLF | the long-float registers F0-FF against storage |
//! | `78 e7` LXSF, `78 eF` STRF | F(n) <- a short float extended exactly; a short float <- F(n) rounded to the nearest, a tie to the even; CC unchanged |
//!
//! ## Branch
//!
//! | form | what it does |
//! |---|---|
//! | `BI`, `BR`, `BRL`, `JC`, `BAL`, `JBN`, `JBF`, `BC`, `BU`, `EX`, `BCNX`, `BCT`, `BALL`, `BCN`, `ALHBL` (the System/38's, every `9F`), `CBIBE`, `CBIBN`, `TMBIBZ`, `TMBIBO` | as the manual |
//! | `9F e1` BTF | a branch B0-relative, as BU's, while the task's trace mode (TDE control mode `X'20'` or `X'10'`, latched at dispatch) is off; with it on, or byte 1's high nibble not zero, the run stops |
//! | `9F e0` BALTN | BAL's operands; with the task's trace mode off nothing (no link, no branch); with it on the run stops |
//! | `9F e2`-`eF` | the System/38's ALHBL; on the AS/400 the run stops |
//! | `EF` CALLI | as the manual, its displacement in bytes 4 and 5 |
//!
//! ## Linkage and exceptions
//!
//! | form or rule | what it does |
//! |---|---|
//! | `STACK`, `UNSTK`, `SVLM`, `SVX`, `SVL0`, `SVLM1`, `SVL1`, `SVL2`; `E8` PPR (perform paging request), `MPL`, `DPL` as implicit SVLs | as the manual |
//! | `A8` FNC2 | a call through the function table at CAT + A2: 10-byte entries on the System/38 and where the system declares them, else 8-byte |
//! | `6B` SVL0C | SVL0 to the index when the CC is in the mask |
//! | `6D e9`, `6D eB` | no-ops; the second a processor mode set or reset |
//! | `6D eD` SETPEM | a no-op: program-event monitoring is not modelled |
//! | on the System/38, a binary overflow (`AH`, `AHI`, `AHR`, `AHRI`, `SH`, `SHR`, `SLA`, `AC`, `SC`, `ZAC`, `CVPB`) | the exception `20`, the instruction completed, when the TDE's mask allows (byte +14, 0x80); masked, the occurrence recorded at TDE+1C. `AHI`'s CC, as `AH`'s, is the sign the sum would have had, on both machines. The AS/400 raises none |
//! | on the System/38, an operation code its processor does not implement: an unassigned byte, an extender Fig. B-2 leaves blank, an AS/400 addition, and the forms Fig. B-2 marks as implicit SVLs (`BE e8` SSCA, `AE` and `CE` e7, eA-eF) | the implicit SVL with the operation code as its index: r(E) byte 1, and by the length B1, or B1 and B2, the operand addresses (p.6-7, 6-8) |
//! | on the System/38, `00`, `40` and `FF` | the operation exception `30`, suppressed |
//! | `EE` | trace hooks: no-ops in the shapes the processor knows; any other shape stops the run |
//! | a suppressed exception | the CRE's IAR past the instruction, ILC 4, B1 untouched |
//! | a translation fault | ILC zero in the CRE |
//! | a translation fault's R12 | the pages of the whole access past the faulting page, loaded after the CRE is saved |
//! | an instruction-fetch fault | nullified, SVL 0, B1 the address, no step retired |
//! | an instruction across a page of a pageable segment | its second page fetched through its own translation |
//! | the S/38 operand alignment rules | dropped for CAL and CALH, CSA, the CSACH and CSAC index and MVCAT (the pointer table below) |
//!
//! ## Pointers and addresses
//!
//! | form or rule | what it does |
//! |---|---|
//! | `LA`, `CALHI`, `LSOP`, `STSOP`, `MVAST`, `EXTAG`, `INTAG`, `STST` | as the manual |
//! | `64` LVT | as the manual; the type mask's order is system 8, instruction 4, space 2, data 1 |
//! | `BE e0` AHSPOI, `BE e1` AHSPO, `BE e2` AFSPO | as the manual: the space pointer is verified as LVT verifies it, its offset moved, B(r1) and the pointer get the new address |
//! | the pointer tags | one bit per real quadword; STST, MVAST and MVCAT set it, every other store resets it |
//! | `4C` CAL, `4D` CALH | the displacement read on any halfword boundary, with no fullword rule |
//! | `AD` CSA | no alignment check |
//! | `AF` CSACH, `BF` CSAC | an index operand off its boundary is read; the limit is still checked |
//! | `B5` MVCAT | carries whole-quadword tags; operands that are not comparably aligned move untagged, with no exception |
//! | `0D eD` LSGB | the segment-group base; in a group whose third address byte ends in hex 0, the 64 KB segment's base |
//! | the space locator (CAL, CALH, CALWR, LSOP, STSOP) | read at the same base: a small segment's own header |
//! | the SID extender (STST, LVT, LVTNU) | a small 64 KB segment is its own header, else the 16 MB group's base |
//! | `45` STSTS | stores an invocation token: byte 0 `A0` OR the instruction's nibble, bytes 1-7 zero, the extender and address, tagged |
//! | `73` LVTS | LVT's checks, taking only the token form |
//! | `7C` LVTNU | LVT, but an untagged quadword loads the null address 0000F6FFFFFF with CC 1; an extender mismatch stops the run |
//! | `70` CALWR | B(r1) gets B(r3) plus the signed W |
//! | `82` CAA | compares the quadword alignment of two addresses: CC 0 aligned, 1 the same offset, 3 different |
//! | `8A` CALX, `8B` CALXW | B plus (R or W - 1) times the immediate |
//! | `8D` CALHIL | B(r1) gets B(r2) plus the immediate, signed |
//! | `B1` CALWI | B(r) gets B(s) plus a 32-bit immediate |
//! | `79 e8` | stores the MI translator's save set: B1, B2, B4, B5, B6, R14 and BF |
//! | `79 eB`, `79 eC` | a page's pointer tags into its sector header before a write, back out after a read |
//! | `79 eD` TPTAG | CC 0 untagged, CC 1 tagged |
//! | `83 e7` | B gets the V=R address of the real address in the word |
//! | `83 e8` | B gets the V=R address of the frame the frame word names (HWA's word 2) |
//! | `83 eB` | an 8-byte pointer of the PD entry's halfword and B |
//! | `83 eC` | stores B's offset from its LSGB base |
//!
//! ## Queues and dispatching
//!
//! | form or rule | what it does |
//! |---|---|
//! | `ETD`, `DTD`, `TI`, `SENDC`, `RECC`, `SENDM`, `EQM`, `DQTDE`, `DTDQ`, `RECM`, `DQM` | as the manual |
//! | `6D e0` EQTDE, `0D e9` | keep the TDE's address as given: virtual for the licensed internal code's own tasks |
//! | `SENDMW` | as the manual: SENDM's enqueue, every waiter moved, the SRM's and the sender's descriptor bit 6 set, the sender off the TDQ until its TDE is put back |
//! | exception `0A`, a monitored SRQ | raised, the access suspended, on SENDM, EQM, RECM and DQM when the SRQ is monitored and the TDE's mask allows |
//! | exception `0C`, a monitored SRM | raised after the dequeue |
//! | exception `0E`, a monitored TDE | raised on a RECM that would wait |
//! | the SRQ busy protocol | a suspended access marks the queue busy with its owner and pins its page; another task's access gets exception `04`, nullified; the owner's next access resumes and unpins |
//! | a queue's last element | the RECM or DQM completes, then exception `0C` |
//! | the RECM and DQM walk | up to the SRM taken, which is unlinked from its neighbour |
//! | the enqueue's links | each element named by the link that reached it; a link the operation does not change is never rewritten |
//! | the processor's own queue, counter and chain stores | through the address the licensed internal code named the object by, so a pageable frame is marked changed |
//! | `67` RECC with immediate `20` | records the lock holder's TDE on success |
//! | `6D eF` TRYLK | receives an available counter as RECC does, CC 0, and with function 2 records the current TDE as a lock's holder as RECC with immediate `20` does; an unavailable one is left alone, CC 1, and the task does not wait; functions 0 and 2 only |
//! | an SVL onto an empty CRE list | the CRE takes the TDE's first-CRE field as its link |
//! | the task interval timer | a timed task's quantum loaded at dispatch, counted with the time of day, stopped under DTD, the residue stored at the switch |
//! | `0D eA`, `6D e8` | no-ops |
//! | `0D eE` EIAS, `0D eF` DIAS, `6D eC` INJMCK, `BE eD` SETEH | named, their effect not established (SETEH takes the path of an undefined extender, the implicit SVL with index BE, which is not taken): each stops the run as not implemented before it uses an operand |
//! | `6D e7` DIAG, the AS/400's EMSMC | not modelled: stops the run as not implemented before it uses its operand (on the System/38, SC21-9037-03 p.10-167 defines it: it turns off an I/O RAR's valid bit and samples the power status) |
//! | `55` | the byte of a bit map holding a bit, and the bit's mask |
//! | `6D eE` | exchanges W with the TDE's priority |
//! | `79 eE` STTDH | the task's state halfword at TDE + 92 (`0080` system state, `0001` user state): an operand whose low byte is zero tests it, CC 1 in system state and CC 0 in user state, and stores nothing; any other operand is stored, the CC left. SVX does not restore it |
//! | `B6`, `B3` | dequeue (B6) or find (B3) the SRM whose key matches a described key |
//!
//! ## Hold records
//!
//! | form or rule | what it does |
//! |---|---|
//! | `46` GHRF, `56` GHR, `47` FHRF, `57` FHR, `36` SCB, `0D e6` RCB, `0D e5` RAHR | the manual's semantics: a new record per grant, secondary chains, the matching rules of a free, exception `46` on the cumulative test, exception `36` on a conflict, the TDE checkpoint written |
//! | the hold-record layout | two layouts of the request block, the record, the hash table entry and the task's hold count: the System/38's for V2R1 and V2R3, and V3R2's; the processor takes the one the available chain's first record shows |
//!
//! ## Timers and the time of day
//!
//! | form or rule | what it does |
//! |---|---|
//! | `6A` SETIT, `8C` STIT, `6D e2` SETCC, `6D e3` STCC, `6D e5` STTOD | as the manual |
//! | `6D e4` SETTOD | moves interval timer 2's deadline with the time of day; the clock comparator stays absolute |
//! | the time-of-day units | 4096 a microsecond |
//! | `6D eA` STWST | with R = 0 the time spent with no task to run; any other R, 0 (one processor) |
//!
//! ## Translation and frames
//!
//! | form or rule | what it does |
//! |---|---|
//! | `25` LPDEAR, `83 e1` LPDEA, `83 e2` LHTEA | as the manual |
//! | the PD entry | 32 bytes: the licensed internal code's software byte at +0 and its change copy, the pin count at +4, the address at +8, the status byte at +0D (valid `80`, reference `40`, change `20`), the page's sector at +15 |
//! | translation | an entry with neither valid nor change raises the translation exception |
//! | `D8` HWA | an entry found with valid off gives CC 1; immediate bits `08` and `0C` raise and lower the pin count; word 2 unchanged on CC 2 |
//! | HWA's word 2, its I/O form | the byte's real address, written only with immediate bit `01`; the I/O form by immediate and `81` |
//! | `83 e3` EPDE | valid is on the hash chain and the valid bit; an entry that is not valid is never removed; a referenced frame has its reference bit and purge mark reset, CC 0; a nonzero pin count, or status bits 75-79, pins |
//! | EPDE's purge mark, its removal | a store to the entry's byte 0 resets the mark; a removal rewrites +5..+0D to the free form |
//! | `83 e4` RPDE | unchains the entry into the same free form |
//! | `83 e5` IPDE | a nonzero pin count: CC 1; else CC 0 and an address compare in the frame is purged; the entry untouched |
//! | `4B` SACM, `0D e3` RACM | as the manual: one compare address (instruction fetch, processor data, I/O stores, any store, a character stored), the exception before a fetched instruction or after the instruction that touched the fullword |
//! | the change bit | a store through a virtual address sets the software change copy and the lookaside change bit; RRCRR, IPDE and EPDE merge the lookaside bit in as they purge; a V=R store into a mapped frame sets it too |
//! | `83 e0` RRCRR | the change bit as EPDE tests it; the CC is the change bit alone |
//! | `7A` NPDESI, `7B` OPDESI | AND and OR the status byte, CC unchanged; NPDESI merges the lookaside first |
//! | an IOP fill of a frame | sets no reference bit (the processor records reference as it translates); a whole-frame fill leaves it clean |
//! | a DMA other than a disk read into a pageable frame | does not set the change bit |
//! | `83 e6` | moves a frame in the PD frame list |
//! | `83 eA` | marks the CAT, then exception `4C` |
//! | `0D eB` | the state of the page B addresses: CC 0 in main storage, CC 2 in main storage and pinned, CC 3 not in main storage; a V=R address CC 0 |
//! | `0D eC` | the register as a real address |
//! | the hash | the processor's own: the licensed internal code never computes it |
//!
//! ## Bus I/O
//!
//! | form | what it does |
//! |---|---|
//! | `0D e8` | hands the 64-byte bus operation block to the bus and waits for its completion in the block's status byte; the waiting task stays on the prime TDQ, passed over by the dispatcher, and at the end runs where the licensed internal code left it: on the TDQ, or off it if a DQTDE took it off meanwhile |
//! | `0D e7` | the same operation, asynchronous: its end arrives later on the queue the block names |
//!
//! What the bus carries and how the units answer is described in `docs/impi.md`, under "The bus".

pub mod address;
pub mod decimal;
pub mod decode;
pub mod disasm;
pub mod system;

pub use decode::{decode, ilen, opdef, Format, Insn, Name, OpDef, Status};
pub use disasm::{text, Style};
