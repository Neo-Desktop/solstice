# References

The machine follows these descriptions.  A change to the machine names the reference it follows
(contributing.md).  They are cited by title and, for IBM publications, by form number; none is
reproduced here.

## The processor

* **The PowerPC AS architecture** -- the registers and the instruction set, and what tags
  active mode adds to them (the tagged quadword loads and stores, `settag`, the tag-dependent
  select and trap forms); storage ordering, cache management and the time base; the machine
  state register, the interrupts and the MSR each is entered with, address translation and the
  hashed page table, the decrementer and the privileged instructions.
  Book III, Figure 23 and section 7.5.5 specify tags-active page protection and the distinct
  instruction-storage status for page permission and no-execute/guarded refusals.
  CTRL follows *PowerPC AS Operating Environment Architecture*, Book III, version 2.00
  (February 24, 1999), section 3.3.4, Figures 11-12 and Appendix A, Table 3 (pages 16,
  19-20 and 94): its width, RUN bit, transfer encodings and access privilege.
  Loader recognition of object-field readers follows the signed displacement and zero-base
  semantics of `addi`, `addis`, `ld` and `lwz` in *PowerPC AS User Instruction Set Architecture*,
  Book I, version 2.00 (February 24, 1999), sections 3.3.2 and 3.3.8.
* **IBM System/38 Internal Microprogramming Instructions, Formats, and Functions** (SC21-9037-03)
  -- the IMPI processor of the CISC machine: its instruction formats and instructions, the
  control address table, the task dispatcher and its queues, the supervisor linkage and its
  exceptions, the hold instructions and their conflicts, address translation and the page
  directory instructions, the interval timers, the clock comparator and the time of day.  The
  code and [impi.md](impi.md) cite it as "SC21 p.x" or by its number; what the
  AS/400 adds to it is marked in the code as an AS/400 addition, its semantics from the licensed
  internal code's use, or from its microcode handler where that shows them.
* **The functional microcode of the V3R2 system processor** -- unit `80840400` of QFILEIML, the
  IML file of the OS/400 V3R2 install tape: which IMPI instructions the processor executes and
  which it hands to the licensed internal code as implicit supervisor linkages, the condition
  code mode and the program exceptions of each handler, and what the handlers of the AS/400
  additions do where they show it
  ([The horizontal microcode](impi.md#the-horizontal-microcode)).  The code cites it as
  "HLIC 80840400" and the control-store address of the handler.
* **IBM Canada Ltd. Sales Manual, 5381 System Unit** (M 5381.1-5381.21, June 1987) -- the System/38's
  models: the model codes and names, their cycle times and control stores, the main storage and
  integrated disk each was sold with, their relative performance, the DASD strings each takes, the
  62PC's capacity and timings, and the special features and their limits
  ([s38-models.md](s38-models.md)).
* **IBM System/38 Technical Developments** (G580-0237-1) -- the first System/38 processor (Models 3 and
  5): its LSI technology and LSSD testing, its control store and microinstruction cycle, its main
  storage ([s38-models.md](s38-models.md)).
* **IBM System/38 Installation Manual -- Physical Planning** (GA21-9293) and **IBM System/38
  Introduction** (GC21-7728) -- the work station controllers a System/38 takes, their ports and
  the stations on each.
* **IBM System/38 Problem Determination Guide** (SC21-7876-6, seventh edition, November 1986)
  -- the operator/service panel: its rotary switches and what each setting asks of the IMPL,
  its lights and the codes the system reference code display shows; and the System/38's device
  codes (the IMPL diskette, the 3410 and 3430 tape units).  The code cites it as "PDG
  SC21-7876" or "SC21-7876-6" with the page.
* **IBM System/38 Guide to Program Product Installation and Device Configuration** (GC21-7775-7)
  -- a local display's device description: its controller and its work station address,
  WSCADR(xxyyzz), whose xx is the unit address the controller's commands carry; and a
  communications line's, control unit's and device's: LINNBR, the line's place on the system
  unit, and the CTLADR and DEVADR that end with it.
* **IBM System/38 Operator's Guide** (SC21-7735-03) -- the 5381 System Unit's operator/service
  panel: its lights and condition indicators, the rotary switches' positions and what Load and
  Power On do at each (the IMPL sequence, CPU Stop and CPU Start, Eject Diskette, Force Pwr Off,
  the Lamp Test); the diskette magazine drive's magazines and I/O slots and the names CPF's
  commands give them; a work station's Attention indicator and alarm, and the Attn key
  ([s38.md](s38.md), [control.md](control.md), [running.md](running.md)).
* **IBM System/38 Functional Reference Manual -- Volume 2** (GA21-9800-1, second edition, May
  1984) -- the machine's initialization and its Auto-IMPL (2.7), the Request I/O instruction and
  the events and failures the I/O managers report through it: the tape units' (the 3410 and
  3430: their commands, the compression of a block, the failures and their recovery) and the
  work station controller's (the device not available, negative responses)
  ([s38.md](s38.md)).  The code cites it as "GA21-9800" or
  "GA21-9800-01" with the page.
* **IBM announcement letter ENUS288-287** -- OS/400 Release 1's disk space for its
  main-storage dump, equal to main store, which sets how large a load source a large main
  store needs ([configuration.md](configuration.md), [impi.md](impi.md#os400-v1)); the size of
  the licensed internal code on a 9404 and a 9406 ([cisc-b-models.md](cisc-b-models.md)).
* **IBM announcement letters ENUS188-087, ENUS188-088 and ENUS188-089** (June 1988) -- the
  AS/400 B models as announced: the 9404 B10 and B20 and the 9406 B30 to B60, their main
  storage, disk, features and limits, the 6100 disk unit's figures, and the model-unique
  licensed internal code each ships with ([cisc-b-models.md](cisc-b-models.md)).
* **AS/400 CISC System Builder** (IBM, 2000) -- the B models as they ended up, the B35, B45 and
  B70 included: their relative performance, main storage, disk, buses, card slots and
  features ([cisc-b-models.md](cisc-b-models.md)).

## The display and the twinax link

* **IBM 5250 Information Display System Functions Reference Manual**, SA21-9247-06 -- the 5250
  data stream (commands, orders, the write control character), Clear Unit Alternate and the
  negative responses it is rejected with (2-10), the keyboard states and the pending aid
  (2-119), Sys Req and the system request line (2-127), Attn (2-33).
* **IBM 5494 Remote Control Unit Functions Reference**, SC30-3533-04 -- the 5250 text data
  stream (chapter 15, "Text Support Data Streams", Tables 15-51 to 15-67), the command table that
  says which commands are valid in DP and WP mode (Table 15-1), the Query Reply's device
  capabilities (Table 15-48), and the data stream negative responses (Table 13-26).
* **IBM 5250 Information Display System Functions Reference Manual**, GA21-9247-2 -- the 5225
  and 5256 printers' SNA Character String controls (Section 2, its printer entries): the format,
  line density and positioning controls a twinax printer's data stream carries, and the invalid
  SCS control status.
* **RFC 1205**, *5250 Telnet Interface* -- the framing between the machine and a TN5250 client,
  and the 5250 terminal types with their screen sizes (section 2), the rows of the display
  catalog.

## SNA (the console session)

* **Systems Network Architecture Formats**, GA27-3136-02.
* **Systems Network Architecture -- Sessions Between Logical Units**, GC20-1868-02.
* **Systems Network Architecture Format and Protocol Reference Manual: Architectural Logic**,
  SC30-3112-02.

## The LAN port

* **IEEE Std 802.2**, *Logical Link Control* -- the LLC PDU (DSAP, SSAP, control field), the
  type 1 operation of UI, XID and TEST, and the type 2 operation the port's link stations run:
  SABME/UA/DISC/DM/FRMR, N(S)/N(R), RR/RNR/REJ, the P/F bit, the T1 and T2 timers, N2 and the
  window.
* **IEEE Std 802.3**, *CSMA/CD Access Method and Physical Layer Specifications* -- the MAC
  frame (addresses, the length field, the 46..1500-byte data field, the FCS), the group bit
  of a destination address, and the length/type distinction a frame is read by.
* **RFC 894**, *A Standard for the Transmission of IP Datagrams over Ethernet Networks* -- the
  IP assist's Ethernet II framing (type 0x0800, 0x0806) and its minimum frame padding.
* **RFC 1042**, *A Standard for the Transmission of IP Datagrams over IEEE 802 Networks* -- the
  IP assist's SNAP framing on SAP AA (`AA AA 03`, OUI 000000, the EtherType) and the ARP
  hardware type it uses there.
* **RFC 826**, *An Ethernet Address Resolution Protocol* -- the ARP packet the IP assist sends
  and answers, and its cache of what it learns.
* **RFC 1213**, *Management Information Base for Network Management of TCP/IP-based internets:
  MIB-II* -- the interface group's counters (`ifTable`: ifInOctets .. ifOutErrors) the LLC
  layer's MIB reports, and the IP, ICMP, TCP and UDP ones beside them.
* **The Linux kernel's TUN/TAP interface documentation**, *Documentation/networking/tuntap.rst*
  -- the TAP interface the port's wire is: TUNSETIFF, IFF_TAP and IFF_NO_PI, persistence and
  the owner of an interface.
* **Apple vmnet framework documentation**, *vmnet.h* and its shared, host and bridged operation
  modes -- the macOS Ethernet wire, its host address and subnet settings, and access requirements.

## The service processor

* **Declared physical panel notification interface** -- an operator service-function number
  is one byte in a CE type `0x5d` notification (word 4 bits 16..23, word 8 zero), carried inline
  on SPD maintenance class `0xce` from SP unit 0. Opt-in activation/deactivation acknowledgements
  retain the guest's registered handlers; the guest decides whether to accept the notification.
  This declaration follows locally recovered notification exchanges, not a published panel specification.

## The media

* **ISO 9660** (ECMA-119), *Volume and File Structure of CDROM for Information Interchange* --
  the install discs.
* **UDF** (OSTA *Universal Disk Format* 2.x, on ECMA-167) -- discs
  recorded in UDF: the volume recognition sequence at block 16, the anchor volume descriptor
  pointer at block 256, and the primary volume descriptor's volume identifier.
* **SCSI Primary Commands** (SPC, INCITS T10) -- the INQUIRY command an optical pass-through
  carries (its EVPD bit, page code and allocation length) and the standard INQUIRY data the
  drive answers with (the peripheral device type, the removable-medium bit, the response data
  format, the additional length and the vendor, product and revision fields).
* **SCSI Multimedia Commands** (MMC, INCITS T10) -- peripheral device type 5, the CD/DVD
  device the optical drive reports itself as.
* **SIMH magnetic tape images** (`.tap`; *SIMH Magtape Representation and Handling*, the SIMH
  project) -- the tape unit's cartridges: each record framed by its 32-bit little-endian length
  before and after, data of odd length followed by one pad byte (an image without it is read and
  written without it), a zero word as a tape mark, the high byte of a length as error flags.
  Filler that a capture leaves after the tape's end of volume (two tape marks or more in a
  row) is not read.
* **AWSTAPE tape images** (`.aws`; the P/390's tape container, as the Hercules emulator's
  `tapedev.h` and `awstape.c` document it) -- the tape unit's other cartridge form, and the
  install tape's for an IPL type D: a record in
  one or more chunks, each behind a 6-byte header of its own length and the previous chunk's
  (16-bit little-endian) and two flag bytes (X'80' opens a record, X'20' closes it, X'40' is a
  tape mark), no pad byte, the end of the file as the end of data.
