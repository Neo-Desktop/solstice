//! The System/38's 3430 magnetic tape unit, OU X'52' (the machine configuration record's
//! `34300101 A01`), over a SIMH `.tap` cartridge
//! ([`solstice_devices::tape::Tape6382`]: records and tape marks, the position, either framing).
//!
//! The VMC drives it with its 3430 IOM (one part builds the REQIO commands, one the load/dump
//! ones, one recovers).  The commands are modelled one by one as the IOM issues them; anything
//! else stops the run naming the FOB, so nothing is guessed.

use solstice_cpu_impi::system::{Bstat, ChannelIo, ChannelStop};
use solstice_devices::tape::Tape6382;
use solstice_devices::traits::{StorageUnit, TapeUnit};

use crate::s38::FobData;

/// The 3430 tape unit.
pub struct Tape3430 {
    pub medium: Tape6382,
    /// Device end owed to the channel, as its attention's cmd/resp F ([`Tape3430::DEVICE_END`]).
    pub attention: Option<u8>,
    /// The sense bytes of the operations that ended in an exception and have not been sensed
    /// yet, oldest first ([`Tape3430::SENSE`] takes one).
    pub pending: std::collections::VecDeque<[u8; Tape3430::SENSE_BYTES]>,
    /// The BSTAT of the previous command, which a sense with nothing pending reports.
    pub last: Bstat,
    /// The last mode-set code ([`Tape3430::SET_MODE`]).
    pub mode: Option<u8>,
}

impl Default for Tape3430 {
    fn default() -> Self {
        Tape3430 { medium: Tape6382::default(), attention: None, pending: Default::default(), last: Bstat::COMPLETE, mode: None }
    }
}

impl std::fmt::Debug for Tape3430 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tape3430({})", self.medium.describe())
    }
}

impl Tape3430 {
    /// The machine configuration record's OU for the 3430 (`34300101 A01`).
    pub const OU: u8 = 0x52;

    /// 0C: the IOM's first command after the SCA has powered the unit and loaded its adapter:
    /// no data, cmd/resp A = X'19' and B-E = A8 A9 AA AB, the machine configuration record's
    /// priority and I/O registers for OU 52.  Taken as the adapter's set-up.
    pub const SET_UP: u8 = 0x0C;
    /// 34: rewind, the REQIO RD's own code (GA21-9800-01 p.96 "Rewind - Delayed"): the IOM
    /// passes the RD command through.
    pub const REWIND: u8 = 0x34;
    /// 38: issued by CPF's install (QINSTALL's tape, after "Restore I/O configuration") with
    /// cmd/resp byte B X'D3' and a data address, no data moved.  Taken as a mode (density) set:
    /// X'C3' is the 1600 BPI code the tape LUD's device-specific area carries and X'C3'/X'D3'
    /// are IBM's tape mode-set codes; a read senses the tape's own density, so it is taken,
    /// the code kept
    pub const SET_MODE: u8 = 0x38;
    /// 5C: CPF's install issues it after reading the VOL1 label (cmd/resp B X'D3' as 38's, C
    /// X'40'), no data moved.  A control command by its bits (SC21 p.7-18: bit 5 on, neither
    /// read nor write); one of the IOM's device commands GA21-9800-01 p.77 lists (clear, mode
    /// set, reset, read sense).  Taken, completes at once
    pub const CONTROL_5C: u8 = 0x5C;
    /// 24: space file forward (the RD's own code, GA21-9800-01 p.96), cmd/resp B the count of
    /// files: the tape moves past that many tape marks.
    pub const SPACE_FILE: u8 = 0x24;
    /// The spacing commands, with 24: the IOM's RD-to-command table (four bytes an entry: RD
    /// command, unit command, handler) maps RD 14 forward space block → 14, 1C backward space
    /// block → 94, 24 forward space file → 24, 2C backward space file → A4; the RDs' meanings
    /// GA21-9800-01 p.71.  cmd/resp B the count.
    pub const SPACE_BLOCK: u8 = 0x14;
    pub const BACKSPACE_BLOCK: u8 = 0x94;
    pub const BACKSPACE_FILE: u8 = 0xA4;
    /// B4: rewind and unload (the table's RD B4/B5 → B4; GA21-9800-01 p.71: rewind and unload,
    /// delayed or immediate response).  As the rewind: complete, device end owed; the cartridge
    /// then leaves the drive.  CPF's *ABBRV install issues it after the install prompt.
    pub const REWIND_UNLOAD: u8 = 0xB4;
    /// 02: read one block forward (the RD's own code), into the FOB's page chain (control X'04':
    /// an ALE stack); cmd/resp B the block count (1), C-D the buffer length less one (X'7BFF':
    /// the L/D block of 31,744 bytes, GA21-9800-01 p.93); E-F back: the bytes read.
    pub const READ: u8 = 0x02;
    /// 22: the L/D read of a block of known size in its third state (state 03; states 01 and
    /// 02 issue 02), recovered like 02 by the IOM's error recovery.
    /// The attachment expands an SNA-compressed block (00nnnnnn n literal bytes, 10nnnnnn n
    /// blanks, 11nnnnnn n copies of the next byte): in state 02 the IOM decompresses an 02
    /// read in software and reports the expanded length (X'2600' for record 33), in state 03 it
    /// does not (X'0283', then X'D4FF' "invalid descriptor", GA21-9800-01 section 6.2.2), and the 3430
    /// (PIMA) section lists a hardware error "Compress Hardware Error" (GA21-9800-01 p.102).
    /// So bit X'20' of 21/22 is taken to ask the attachment to compress or expand.
    pub const READ_22: u8 = 0x22;

    /// An SNA-compressed block expanded (`None`: it does not decode as one):
    /// [`solstice_formats::sna::expand`].
    pub fn expand(b: &[u8]) -> Option<Vec<u8>> {
        solstice_formats::sna::expand(b)
    }
    /// 01: write blocks (the RD's own code, GA21-9800-01 p.97), from the FOB's page chain
    /// (control X'0C'); cmd/resp B the block count, C-D each block's length less one.  The
    /// block is appended at the position: what followed it on the reel is gone.
    pub const WRITE: u8 = 0x01;
    /// 21 and 41: the L/D writes of a compressed save (its states 05 and 04; states 02-03 issue
    /// 01), bit X'20' as in read 22.  The attachment compresses the block
    /// ([`solstice_formats::sna::compress`]); the IOM issues 41 once, for the block where a
    /// save turns to compression, and 21 after it.  41's block is the one IBM's tape holds where
    /// L/D's restore expands in software (the 9,728-byte block of the QSYS file read 02 by its
    /// state 02), so it is taken to be compressed alike.
    pub const WRITE_COMPRESSED: u8 = 0x21;
    pub const WRITE_41: u8 = 0x41;
    /// 31: L/D's state 06, no data, issued when a compressed run ends; the IOM clears its
    /// compression flags with it.  Taken as the end of the attachment's compression, with no
    /// tape motion (chosen here: each compressed block is whole on the tape, so nothing is left
    /// to write).
    pub const END_COMPRESSION: u8 = 0x31;
    /// 54: write tape marks (the RD's own code, GA21-9800-01 p.99), cmd/resp B the count.
    pub const WRITE_MARK: u8 = 0x54;
    /// 4C: clear tape (the RD's own code, GA21-9800-01 p.99): erase from the position to the
    /// end of the reel.
    pub const CLEAR: u8 = 0x4C;
    /// 44: erase gap.  No request descriptor maps to it: the IOM's write recovery issues it
    /// itself, between backspacing over a block written with a data check and writing it again
    /// (`#LOSGERP` +3BC6 and +3EAE, count 1; GA21-9800-01 p.96, Modify LUD error retry values:
    /// "each 'pass' will cause a backspace, an erase gap and a rewrite attempt").  The drive
    /// erases a 3-inch gap ahead of the head in write status: what was there is gone.  In the
    /// record model that is everything from the position on, as clear tape erases it, and the
    /// rewrite that follows begins there; no gap is recorded (a SIMH gap marker is not decoded
    /// by the index, and AWSTAPE has none).  It needs the write ring.
    pub const ERASE_GAP: u8 = 0x44;
    /// 69: loop write-to-read (LWR), the drive's own check of its write and read electronics: the
    /// block sent through them with no tape motion.  No request descriptor maps to it
    /// (`#LOSGRIM`'s RD table); the IOM's error recovery issues it when a read's or a write's data
    /// check outlasts the retry passes, as the failing FOB again with its command changed
    /// (`#LOSGERP` +2FEA, +3AEA), and judges the drive by its ending (+3C0C).  Clean, the
    /// electronics are good and the tape is blamed: E010 0019 "possible tape media failure",
    /// hardware code 5700/5900 "data check ... with LWR good" (GA21-9800-01 p.104).  Failed, the
    /// drive is: E010 0002, 5800/5A00 "... with LWR failure" (p.103).  The emulated drive's
    /// electronics do not fail: it completes, the tape and storage as they were.
    pub const LOOP_WRITE_TO_READ: u8 = 0x69;
    /// The IOM's RD-to-command table maps RD 0A (check tape, immediate) to 5C and RD 0B (check
    /// tape, delayed) to 38: the check sets the drive's density from the LUD (cmd/resp B) and
    /// the IOM reports the drive's state (GA21-9800-01 p.98).
    pub const CHECK_TAPE: u8 = Self::CONTROL_5C;

    /// BSTAT byte E X'02' with sense byte 3 X'80': a unit check whose cause is in the drive's own
    /// sense, bytes 7 on, read by the IOM's error recovery as a 3420-family drive's sense bytes
    /// 0 and 1 ([`Tape3430::drive_sense`]).
    pub const UNIT_CHECK: u8 = 0x80;
    /// Drive sense byte 0 (sense byte 7) X'80': command reject.  With a write to a reel without
    /// its write ring the IOM's error recovery gives hardware code 5300, "write ring is
    /// missing" (E010 0006, GA21-9800-01 p.102).
    pub const COMMAND_REJECT: u8 = 0x80;
    /// Drive sense byte 1 (sense byte 8) X'08': at load point; X'01': not capable, the reel's
    /// recording not one the drive reads.  The IOM's error recovery gives "not capable" hardware
    /// code 5D00, E010 0007 "wrong input tape (not PE and not GCR)" (GA21-9800-01 p.102).  A
    /// reel never written has no identification burst at load point to read its density from,
    /// so a read there is taken to end so (chosen here); CPF's answer to it, "Device cannot
    /// process mounted volume", tells the operator to initialize such a tape with
    /// `INZTAP ... CHECK(*NO)`, which writes without reading first.
    pub const LOAD_POINT: u8 = 0x08;
    pub const NOT_CAPABLE: u8 = 0x01;
    /// Drive sense byte 1 (sense byte 8) X'40': the drive ready (a 3420-family drive's "TU
    /// status A").  After a delayed check tape (38) whose device end asked for a sense, the
    /// IOM's attention routine (#LOSGCAM X'0272') answers X'E018' X'000C' "ready, but not at
    /// BOT" on this bit, X'E014' X'0008' "not ready, at BOT" on [`Tape3430::LOAD_POINT`]
    /// without it, X'E014' X'0013' "not ready" on neither (GA21-9800-01 pp.74, 104).
    pub const READY: u8 = 0x40;
    /// Attention byte F X'08' beside device end: the IOM's attention routine (#LOSGCAM
    /// X'013E') senses the drive before it answers the request.  Taken as unit check with
    /// device end (the bit's name is INFERRED from what the IOM does with it).
    pub const ATTENTION_SENSE: u8 = 0x08;

    /// The sense of a unit check: I/O error, sense byte 3 [`Tape3430::UNIT_CHECK`], the drive's
    /// sense bytes 0 and 1 at bytes 7 and 8.
    pub fn drive_sense(byte0: u8, byte1: u8) -> [u8; Self::SENSE_BYTES] {
        let mut sense = [0; Self::SENSE_BYTES];
        sense[0..2].copy_from_slice(&Self::IO_ERROR.0.to_be_bytes());
        sense[3] = Self::UNIT_CHECK;
        sense[7] = byte0;
        sense[8] = byte1;
        sense
    }

    /// A unit check owed to the next sense.
    fn unit_check(&mut self, byte0: u8, byte1: u8) -> Bstat {
        self.pending.push_back(Self::drive_sense(byte0, byte1));
        Self::IO_ERROR
    }

    /// 0A: sense, into the IOM's sense area (ORE+X'40').
    pub const SENSE: u8 = 0x0A;
    /// The sense bytes the VMC's 3430 error recovery reads: through byte X'17' at least (it
    /// takes the count from ORE+X'56').
    pub const SENSE_BYTES: usize = 24;
    /// BSTAT byte F (and so sense byte 1) X'40': a block shorter than the read asked for.
    /// The IOM's error recovery sends BSTAT byte E X'08' and then sense byte 1 X'40' to its
    /// length routine, which for a compressed L/D read (state X'02') copies sense bytes
    /// X'16'-X'17', the bytes read, to L/D's request (+X'A4'): the reading that code suggests.
    pub const WRONG_LENGTH: u8 = 0x40;
    /// The status of a short block: BSTAT byte E X'09', I/O exception and command complete, the
    /// suppressed exception SC21-9037-03 p.7-42 names ("incorrect length on tape units"); byte F
    /// [`Tape3430::WRONG_LENGTH`].  The IOM senses on any byte E but X'01'.
    pub const SHORT_BLOCK: Bstat = Bstat(0x0900 | Self::WRONG_LENGTH as u16);
    /// BSTAT byte F (sense byte 1) X'20': a tape mark read (the IOM's error recovery then sets
    /// C016 "tape mark sensed"; X'80' is end of tape, C017, X'10' not ready to ready, C019): the
    /// reading that code suggests.
    pub const TAPE_MARK: u8 = 0x20;
    /// The status of a read that met a tape mark: I/O exception and complete, [`Tape3430::TAPE_MARK`].
    pub const MARK_READ: Bstat = Bstat(0x0900 | Self::TAPE_MARK as u16);
    /// Whether the unit starts command `command` now: while an exception is owed its sense,
    /// only the sense.  The IOM keeps the next read queued while it handles a read's exception
    /// (two OREs in turn), and its error recovery holds one failing ORE at a time (a second
    /// exception in flight loses the first's tape mark); CPF's twelve-RD label read must end at
    /// the tape mark after HDR2.  So the queued read waits on the OU queue behind the sense
    /// (chosen here; the hardware's mechanism is not documented).
    pub fn takes(&self, command: u8) -> bool {
        command == Self::SENSE || self.pending.is_empty()
    }
    /// BSTAT byte E X'02', I/O error: "a read sense command must be issued to receive the device
    /// status bytes" (SC21-9037-03 p.7-42).  Sense byte 3 is then the attachment's error class,
    /// as the 3430 IOM's error recovery (`#LOSGERP` +0630..+0840) decodes it into the Problem
    /// Determination Guide's 0052 codes (SC21-7876-6 p.2-129): X'02' 3000 select in error, power
    /// off or offline; X'10' 3200 disconnect in active; X'40' 3300 System/370-type interface
    /// check; X'20' 3400/3500 adapter-detected bus in/bus out check (byte X'1F' says which); X'01'
    /// 3600 subsystem status error; X'08' 4000, X'04' 4100 channel errors; X'80'
    /// [`Tape3430::UNIT_CHECK`], the drive's own unit check, its sense from byte 7 on.  The
    /// attachment joins the 3430 to the S/38 through a System/370-type interface.
    pub const IO_ERROR: Bstat = Bstat(0x0200);
    /// Drive sense byte 0 (sense byte 7) X'40': intervention required, the 3420 family's bit.
    /// The 3430 IOM's error recovery (`#LOSGERP`, the 3430's; the 3410's is `#LOTA*`) decodes a
    /// unit check's drive sense at +0846: byte 0 X'40' with
    /// [`Tape3430::INITIAL_STATUS_UNIT_CHECK`] goes to its hardware-code-5200 handler at +265C
    /// ([`Tape3430::NOT_READY`]).  (On its own in sense byte 3 -- what an empty drive answered here
    /// before -- it is the attachment's interface check, 3300, which +0C06 takes to "Control unit
    /// ... failed".)
    pub const INTERVENTION_REQUIRED: u8 = 0x40;
    /// Sense byte 5 X'02': unit check in the status the drive presented when the command was
    /// selected -- the command refused before any tape moved, as a System/370 tape drive refuses
    /// one when it is not ready [I].  Bytes 5 and 6 are the attachment's, before the drive's sense,
    /// and the IOM tests only X'02' in each (Unit Check in a System/370 status byte): byte 5 here,
    /// at +0890, beside intervention required on the way to the not-ready handler; byte 6 when
    /// the unit check came at the end of a command that ran -- +21F4/+220C back a write that
    /// failed so over one block (FOB command X'94') before writing it again, and reissue it as it
    /// was without byte 6, and +089E takes byte 6 with not ready (drive sense byte 1 X'20') and
    /// drive sense byte 5 X'20' as a drive that went not ready in the middle of a command.
    pub const INITIAL_STATUS_UNIT_CHECK: u8 = 0x02;
    /// Drive sense byte 1 (sense byte 8) X'20': the 3420 family's tape unit status B, the drive
    /// not ready.  `#LOSGERP` +267C: with it the 5200 handler posts the feedback GA21-9800-01 p.74
    /// gives a drive without a tape -- E014 0008 "not ready, but at BOT" when byte 1
    /// [`Tape3430::LOAD_POINT`] is on too (+2704), else E014 0013 "tape not mounted on drive" --
    /// whose recovery is "make the drive ready and re-issue the command" (pp.102-104); for a
    /// Check Tape RD (0A/0B) it logs no hardware error (+26C4).  Without it the same handler
    /// posts E010 0002, a tape drive failure.
    pub const NOT_READY: u8 = 0x20;

    /// The sense of a command to a drive with no reel: a unit check at the command's selection,
    /// intervention required, the drive not ready and not at load point -- `#LOSGERP` posts E014
    /// 0013 for it, so CPF ends the command with "Device ... not ready" and the drive is used as
    /// soon as a reel is on it.  The bare sense byte 3 X'40' a drive with no reel used to answer
    /// with made `#LOSGERP` fail the whole control unit, the drive unusable after a mount.
    pub fn not_ready_sense() -> [u8; Self::SENSE_BYTES] {
        let mut sense = Self::drive_sense(Self::INTERVENTION_REQUIRED, Self::NOT_READY);
        sense[5] = Self::INITIAL_STATUS_UNIT_CHECK;
        sense
    }
    /// A disconnected operation's end (the rewind's: GA21-9800-01 p.95 names rewind a
    /// disconnected operation), an attention of OU 52 with F = X'02' (the channel IOM routes it
    /// to the 3430 IOM) and drive 0 in bits X'30' (as the IOM decodes it).
    pub const DEVICE_END: u8 = 0x02;

    /// A command the OU takes; its BSTAT is the previous command's for the next sense.
    pub fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        let b = self.command(fob, io)?;
        self.last = b;
        Ok(b)
    }

    /// An exception's status, owed to a sense: bytes 0-1 the BSTAT (SC21-9037-03 p.7-43: DSTAT
    /// bytes 0-1 are the previous FOB's BSTAT), `count` (a wrong length's bytes moved) at
    /// X'16'-X'17'.
    fn exception(&mut self, b: Bstat, count: Option<u16>) -> Bstat {
        let mut sense = [0; Self::SENSE_BYTES];
        sense[0..2].copy_from_slice(&b.0.to_be_bytes());
        if let Some(n) = count {
            sense[0x16..0x18].copy_from_slice(&n.to_be_bytes());
        }
        self.pending.push_back(sense);
        b
    }

    /// What the next sense returns: the oldest exception not yet sensed, else the previous
    /// command's BSTAT.
    pub fn next_sense(&self) -> [u8; Self::SENSE_BYTES] {
        self.pending.front().copied().unwrap_or_else(|| {
            let mut sense = [0; Self::SENSE_BYTES];
            sense[0..2].copy_from_slice(&self.last.0.to_be_bytes());
            sense
        })
    }

    fn command(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        let cr: String = fob.command_response.iter().map(|b| format!("{b:02x}")).collect();
        let at = format!("record {} of {}{}", self.medium.position(), self.medium.records(), if self.medium.media_present() { "" } else { " (no cartridge)" });
        if io.tracing() {
            io.trace(&format!("3430 OU 52: command {:02X}, control {:02X}, cmd/resp {cr}, data {} ({at})", fob.command, fob.control, fob.address));
        }
        if fob.command == Self::SET_UP && fob.control & 0x08 == 0 {
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::CONTROL_5C && fob.control & 0x08 == 0 {
            return Ok(Bstat::COMPLETE);
        }
        if !self.medium.media_present() && fob.command != Self::SENSE {
            // no tape loaded (never mounted, or after a rewind/unload): the drive is not ready, so
            // a command to it ends in a unit check whose drive sense says so
            // ([`Tape3430::not_ready_sense`]); CPF's deactivate unloads every drive it has seen a
            // volume on, and the operator may issue a command before mounting one
            self.pending.push_back(Self::not_ready_sense());
            if io.tracing() {
                io.trace("3430 OU 52: no tape loaded: unit check, intervention required, not ready");
            }
            return Ok(Self::IO_ERROR);
        }
        if matches!(fob.command, Self::WRITE | Self::WRITE_COMPRESSED | Self::WRITE_41 | Self::WRITE_MARK | Self::CLEAR | Self::ERASE_GAP) && self.medium.write_protected() {
            // no write ring: the drive rejects the command
            if io.tracing() {
                io.trace(&format!("3430 OU 52: command {:02X} to a reel without its write ring: unit check, command reject", fob.command));
            }
            return Ok(self.unit_check(Self::COMMAND_REJECT, if self.medium.at_bot() { Self::LOAD_POINT } else { 0 }));
        }
        if matches!(fob.command, Self::WRITE | Self::WRITE_COMPRESSED | Self::WRITE_41) && fob.control & 0x08 != 0 {
            let r = fob.command_response;
            // B blocks of C-D + 1 bytes each, one after another in the buffer (as a read of
            // several blocks fills it, GA21-9800-01 p.98; CPF writes HDR1 and HDR2 so)
            let n = usize::from(u16::from_be_bytes([r[2], r[3]])) + 1;
            let blocks = usize::from(r[1].max(1));
            let pages = if fob.page_chaining() { crate::s38::Magazine::ale_stack(fob.address, n * blocks, io)? } else { vec![fob.address] };
            let data = crate::s38::gather(io, &pages, n * blocks, "3430 write")?;
            for block in data.chunks(n) {
                let block = if fob.command == Self::WRITE { block.to_vec() } else { solstice_formats::sna::compress(block) };
                self.medium.write_block(&block).map_err(|e| ChannelStop(format!("3430 write ({at}): {e}")))?;
            }
            if io.tracing() {
                io.trace(&format!("3430 OU 52: write {:02X}: {blocks} block(s) of {n} bytes from {} page(s), now record {} of {}", fob.command, pages.len(), self.medium.position(), self.medium.records()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::WRITE_MARK && fob.control & 0x08 == 0 {
            for _ in 0..fob.command_response[1].max(1) {
                self.medium.write_mark().map_err(|e| ChannelStop(format!("3430 write tape mark ({at}): {e}")))?;
            }
            if io.tracing() {
                io.trace(&format!("3430 OU 52: write tape mark x{}, now record {} of {}", fob.command_response[1].max(1), self.medium.position(), self.medium.records()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::END_COMPRESSION && fob.control & 0x08 == 0 {
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::LOOP_WRITE_TO_READ {
            if io.tracing() {
                let n = usize::from(u16::from_be_bytes([fob.command_response[2], fob.command_response[3]])) + 1;
                io.trace(&format!("3430 OU 52: loop write-to-read: {n} bytes through the electronics, good; the tape at record {}", self.medium.position()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::ERASE_GAP && fob.control & 0x08 == 0 {
            self.medium.erase().map_err(|e| ChannelStop(format!("3430 erase gap ({at}): {e}")))?;
            if io.tracing() {
                io.trace(&format!("3430 OU 52: erase gap: nothing from record {} on", self.medium.position()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::CLEAR && fob.control & 0x08 == 0 {
            self.medium.erase().map_err(|e| ChannelStop(format!("3430 clear tape ({at}): {e}")))?;
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::SET_MODE && fob.control & 0x08 == 0 {
            // the delayed check tape: complete, then device end owed (the IOM and CPF's process
            // wait for it).  At load point a plain device end, which the IOM answers X'0000'.
            // Elsewhere the density cannot change (GA21-9800-01 p.69: only at load point), and
            // the device end asks for a sense that finds the drive ready: the IOM answers
            // X'E018' X'000C', and CPF's tape open keeps its place on the reel instead of
            // rewinding (QTAVOPEN keeps its position only on that answer)
            self.mode = Some(fob.command_response[1]);
            if self.medium.at_bot() {
                self.attention = Some(Self::DEVICE_END);
            } else {
                self.pending.push_back(Self::drive_sense(0, Self::READY));
                self.attention = Some(Self::DEVICE_END | Self::ATTENTION_SENSE);
                if io.tracing() {
                    io.trace(&format!("3430 OU 52: check tape (38) at record {}, not at load point: device end with a sense owed, ready", self.medium.position()));
                }
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::REWIND_UNLOAD && fob.control & 0x08 == 0 {
            self.medium.rewind().map_err(|e| ChannelStop(format!("3430 rewind/unload: {e}")))?;
            self.medium.mount(None).map_err(|e| ChannelStop(format!("3430 unload: {e}")))?;
            self.attention = Some(Self::DEVICE_END);
            if io.tracing() {
                io.trace("3430 OU 52: rewind and unload: the cartridge is out");
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::REWIND && fob.control & 0x08 == 0 {
            self.medium.rewind().map_err(|e| ChannelStop(format!("3430 rewind: {e}")))?;
            self.attention = Some(Self::DEVICE_END);
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::SPACE_FILE && fob.control & 0x08 == 0 {
            let n = i64::from(fob.command_response[1].max(1));
            let r = self.medium.space(n, true).map_err(|e| ChannelStop(format!("3430 space file: {e}")))?;
            if io.tracing() {
                io.trace(&format!("3430 OU 52: space file forward {n}: {r:?}, now at record {}", self.medium.position()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::BACKSPACE_FILE && fob.control & 0x08 == 0 {
            // back over that many tape marks, the tape left on the load-point side of the last
            let n = i64::from(fob.command_response[1].max(1));
            let r = self.medium.space(-n, true).map_err(|e| ChannelStop(format!("3430 backspace file: {e}")))?;
            if io.tracing() {
                io.trace(&format!("3430 OU 52: backspace file {n}: {r:?}, now at record {}", self.medium.position()));
            }
            if r.stop != solstice_devices::traits::SpaceStop::Done {
                return Err(ChannelStop(format!("3430 backspace file {n} from {at}: {r:?}: the unit's status for that is not modelled")));
            }
            return Ok(Bstat::COMPLETE);
        }
        if (fob.command == Self::SPACE_BLOCK || fob.command == Self::BACKSPACE_BLOCK) && fob.control & 0x08 == 0 {
            // a tape mark met ends the spacing as it ends a read
            let n = i64::from(fob.command_response[1].max(1));
            let n = if fob.command == Self::BACKSPACE_BLOCK { -n } else { n };
            let r = self.medium.space(n, false).map_err(|e| ChannelStop(format!("3430 space block: {e}")))?;
            if io.tracing() {
                io.trace(&format!("3430 OU 52: space block {n}: {r:?}, now at record {}", self.medium.position()));
            }
            return match r.stop {
                solstice_devices::traits::SpaceStop::Done => Ok(Bstat::COMPLETE),
                solstice_devices::traits::SpaceStop::MarkHit => Ok(self.exception(Self::MARK_READ, None)),
                _ => Err(ChannelStop(format!("3430 space block {n} from {at}: {r:?}: the unit's status for that is not modelled"))),
            };
        }
        if fob.command == Self::SENSE && fob.control & 0x08 != 0 {
            // the exceptions in order, each to its own sense: the IOM keeps the next read queued
            // while it handles one, and on the drive the queued read waits behind the tape's
            // motion, so the sense it sends for an exception finds that exception's status (the
            // IOM's error recovery tests sense byte 1 for the cause and calls anything else
            // invalid DSTAT, error 7000)
            let sense = self.next_sense();
            self.pending.pop_front();
            io.write(fob.address, &sense)?;
            if io.tracing() {
                io.trace(&format!("3430 OU 52: sense: {}", sense.iter().map(|b| format!("{b:02x}")).collect::<String>()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if (fob.command == Self::READ || fob.command == Self::READ_22) && fob.control & 0x08 != 0 {
            let r = fob.command_response;
            let max = usize::from(u16::from_be_bytes([r[2], r[3]])) + 1;
            let got = self.medium.read_forward(if fob.command == Self::READ_22 { usize::MAX >> 1 } else { max }).map_err(|e| ChannelStop(format!("3430 read: {e}")))?;
            let got = match got {
                solstice_devices::traits::TapeRead::Block { data, .. } if fob.command == Self::READ_22 => {
                    // the attachment expands the block (a block that does not decode is passed
                    // as it is); then it meets the buffer as any block does
                    let data = match Self::expand(&data) {
                        Some(x) if !x.is_empty() && x.len() % 512 == 0 => {
                            if io.tracing() {
                                io.trace(&format!("3430 OU 52: read 22: record {}: {} bytes expanded to {}", self.medium.position() - 1, data.len(), x.len()));
                            }
                            x
                        }
                        _ => data,
                    };
                    let overlength = (data.len() > max).then_some(data.len());
                    solstice_devices::traits::TapeRead::Block { data, overlength }
                }
                other => other,
            };
            let mut long = None;
            let data = match got {
                solstice_devices::traits::TapeRead::Block { mut data, overlength } => {
                    // a block longer than the buffer: the buffer's worth moves, wrong length
                    // (GA21-9800-01 p.97: truncated to the size asked, Block Size Detected 0)
                    if let Some(n) = overlength {
                        data.truncate(max);
                        long = Some(n);
                    }
                    data
                }
                solstice_devices::traits::TapeRead::Mark => {
                    // past the mark; nothing transferred
                    io.write(fob.at + 0xE, &[0, 0])?;
                    if io.tracing() {
                        io.trace(&format!("3430 OU 52: read: a tape mark (record {}), BSTAT {:04X}", self.medium.position() - 1, Self::MARK_READ.0));
                    }
                    return Ok(self.exception(Self::MARK_READ, None));
                }
                solstice_devices::traits::TapeRead::EndOfData if self.medium.at_bot() => {
                    // a reel never written: nothing at load point to read (see NOT_CAPABLE)
                    if io.tracing() {
                        io.trace("3430 OU 52: read at load point of a reel never written: unit check, not capable");
                    }
                    return Ok(self.unit_check(0, Self::LOAD_POINT | Self::NOT_CAPABLE));
                }
                other => return Err(ChannelStop(format!("3430 read at record {}: {other:?}: not modelled yet", self.medium.position().saturating_sub(1)))),
            };
            // the block, then zeros to a multiple of eight (GA21-9800-01 p.72: "the buffer padded
            // with hexadecimal zeros until the block size is a multiple of eight"); the IOM's
            // decompression reads that far (it rounds the length up)
            let mut padded = data.clone();
            padded.resize(((data.len() + 7) & !7).min(max), 0);
            let pages = if fob.page_chaining() { crate::s38::Magazine::ale_stack(fob.address, padded.len(), io)? } else { vec![fob.address] };
            crate::s38::scatter(io, &pages, &padded, "3430 read")?;
            // the block's length into cmd/resp E-F, which the IOM clears before the read (it asks
            // X'7FFF' for a compressed block of unknown size): the console's convention for a
            // read's byte count, taken here for the tape too
            io.write(fob.at + 0xE, &(data.len() as u16).to_be_bytes())?;
            if let Some(n) = long {
                // as a short block, the count the bytes moved (= the buffer): the IOM tells the
                // two apart by the count
                if io.tracing() {
                    io.trace(&format!("3430 OU 52: read: record {}, a {n}-byte block into {max}: wrong length, truncated (BSTAT {:04X})", self.medium.position() - 1, Self::SHORT_BLOCK.0));
                }
                return Ok(self.exception(Self::SHORT_BLOCK, Some(data.len() as u16)));
            }
            if data.len() < max {
                // a short block: wrong length, its count in the sense
                if io.tracing() {
                    io.trace(&format!("3430 OU 52: read: record {}, {} bytes of {max}: wrong length (BSTAT {:04X})", self.medium.position() - 1, data.len(), Self::SHORT_BLOCK.0));
                }
                return Ok(self.exception(Self::SHORT_BLOCK, Some(data.len() as u16)));
            }
            if io.tracing() {
                io.trace(&format!("3430 OU 52: read: record {}, {} bytes into {} page(s)", self.medium.position() - 1, data.len(), pages.len()));
            }
            return Ok(Bstat::COMPLETE);
        }
        Err(ChannelStop(format!("3430 (OU 52) command {:02X} (control {:02X}, cmd/resp {cr}, data {}; tape at {at}): not modelled yet", fob.command, fob.control, fob.address)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_impi::address::{Step, VirtualAddress};

    struct NoIo;
    impl ChannelIo for NoIo {
        fn steps(&self) -> Step {
            Step(0)
        }
        fn time(&self) -> u64 {
            0
        }
        fn read(&mut self, va: VirtualAddress, _: usize) -> Result<Vec<u8>, ChannelStop> {
            Err(ChannelStop(format!("read at {va}")))
        }
        fn write(&mut self, va: VirtualAddress, _: &[u8]) -> Result<(), ChannelStop> {
            Err(ChannelStop(format!("write at {va}")))
        }
        fn tracing(&self) -> bool {
            false
        }
        fn trace(&mut self, _: &str) {}
        fn operator(&mut self, _: &str) {}
    }

    /// Storage for FOBs that transfer: a flat byte array addressed by the low bits.
    struct MemIo(Vec<u8>);
    impl ChannelIo for MemIo {
        fn steps(&self) -> Step {
            Step(0)
        }
        fn time(&self) -> u64 {
            0
        }
        fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, ChannelStop> {
            let a = va.bits() as usize;
            Ok(self.0[a..a + n].to_vec())
        }
        fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), ChannelStop> {
            let a = va.bits() as usize;
            self.0[a..a + data.len()].copy_from_slice(data);
            Ok(())
        }
        fn tracing(&self) -> bool {
            false
        }
        fn trace(&mut self, _: &str) {}
        fn operator(&mut self, _: &str) {}
    }

    /// A sense into X'40' (the sense count lands at X'56').
    fn sense_of(_t: &Tape3430) -> FobData {
        FobData { control: 0x88, address: VirtualAddress::new(0x40), ..fob(Tape3430::SENSE, [0; 6]) }
    }

    fn fob(command: u8, cr: [u8; 6]) -> FobData {
        FobData { at: VirtualAddress::new(0), ou: Tape3430::OU, command, control: 0x80, address: VirtualAddress::new(0), bytes: vec![], command_response: cr }
    }

    /// The CPF tape's shape, unpadded: HDR1 HDR2 TM data TM, twice over: rewind owes device end,
    /// and space file forward 2 from the start stops at the second file's first record.
    #[test]
    fn rewind_owes_device_end_and_space_file_passes_tape_marks() {
        let rec = |n: usize| {
            let mut v = (n as u32).to_le_bytes().to_vec();
            v.extend(std::iter::repeat(0x40).take(n));
            v.extend_from_slice(&(n as u32).to_le_bytes());
            v
        };
        let mut img = Vec::new();
        for part in [rec(80), rec(80), vec![0; 4], rec(643), vec![0; 4], rec(80), rec(80), vec![0; 4], rec(311), vec![0; 4]] {
            img.extend(part);
        }
        let path = std::env::temp_dir().join(format!("solstice-3430-{}.tap", std::process::id()));
        std::fs::write(&path, &img).unwrap();
        let mut t = Tape3430::default();
        t.medium.mount(Some(&path)).unwrap();
        assert_eq!(t.fob(&fob(Tape3430::SET_UP, [0x19, 0xA8, 0xA9, 0xAA, 0xAB, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3430::REWIND, [0; 6]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(t.attention.take(), Some(Tape3430::DEVICE_END));
        assert_eq!(t.fob(&fob(Tape3430::SPACE_FILE, [0, 2, 0, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(t.medium.position(), 5, "past the second tape mark: the second file's HDR1");
        assert!(t.attention.is_none());
        assert!(t.fob(&fob(0x7E, [0; 6]), &mut NoIo).is_err(), "anything else stops the run");
        // rewind/unload leaves the drive empty: a second one is a unit check, the drive not
        // ready in its sense
        let mut e = Tape3430::default();
        e.medium.mount(Some(&path)).unwrap();
        assert_eq!(e.fob(&fob(Tape3430::REWIND_UNLOAD, [0; 6]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(e.fob(&fob(Tape3430::REWIND_UNLOAD, [0; 6]), &mut NoIo), Ok(Tape3430::IO_ERROR));
        assert!(!e.takes(Tape3430::REWIND_UNLOAD) && e.takes(Tape3430::SENSE));
        assert_eq!(e.next_sense(), Tape3430::not_ready_sense());
        // a 643-byte record into a 32 KB buffer: wrong length, its count in the sense; then the
        // tape mark: BSTAT 0920
        t.medium.rewind().unwrap();
        t.medium.space(1, true).unwrap();
        let read = FobData { control: 0x8C, address: VirtualAddress::new(0x2000), ..fob(Tape3430::READ, [0, 1, 0x7F, 0xFF, 0, 0]) };
        let mut io = MemIo(vec![0; 0x9000]);
        // a two-page ALE stack (SC21 p.7-33): C3, X'80' on the last, the page address
        io.0[0x2000..0x2010].copy_from_slice(&[0xC3, 0, 0, 0, 0, 0, 0x10, 0, 0xC3, 0x80, 0, 0, 0, 0, 0x12, 0]);
        io.0[0x1200..0x1400].fill(0xEE);
        // read 22 reads as 02; the 643 bytes are padded with zeros to 648 (a multiple of eight)
        let read22 = FobData { command: Tape3430::READ_22, ..read.clone() };
        assert_eq!(t.fob(&read22, &mut io), Ok(Tape3430::SHORT_BLOCK));
        assert_eq!(&io.0[0x1283..0x1288], &[0; 5], "zero padding to a multiple of eight");
        assert_eq!(io.0[0x1288], 0xEE, "and no further");
        assert_eq!(t.fob(&sense_of(&t), &mut io).ok(), Some(Bstat::COMPLETE));
        t.medium.space(-1, false).unwrap();
        assert_eq!(t.fob(&read, &mut io), Ok(Tape3430::SHORT_BLOCK));
        assert_eq!(t.fob(&read, &mut io), Ok(Tape3430::MARK_READ));
        // the next read went ahead of the IOM's senses (it queues it while it handles the
        // exception): each sense still finds its own exception, in order
        assert!(!t.takes(Tape3430::READ) && t.takes(Tape3430::SENSE), "two exceptions owed: only a sense is taken");
        let label = FobData { command_response: [0, 1, 0, 0x4F, 0, 0], ..read.clone() };
        assert_eq!(t.fob(&label, &mut io), Ok(Bstat::COMPLETE), "the next file's 80-byte label");
        let sense = FobData { control: 0x88, address: VirtualAddress::new(0x40), ..fob(Tape3430::SENSE, [0; 6]) };
        assert_eq!(t.fob(&sense, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(&io.0[0x40..0x42], &[0x09, 0x40]);
        assert_eq!(&io.0[0x56..0x58], &643u16.to_be_bytes());
        assert_eq!(t.fob(&sense, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(&io.0[0x40..0x42], &[0x09, 0x20]);
        assert_eq!(&io.0[0x56..0x58], &[0, 0]);
        // nothing pending: the previous command's BSTAT (the sense's own)
        assert_eq!(t.fob(&sense, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(&io.0[0x40..0x42], &[0x01, 0x00]);
        assert!(t.takes(Tape3430::READ));
        // backspace file: back over the mark, left before it; space block: a mark met ends it
        // with the mark's exception, the tape past the mark in the direction of travel
        t.medium.rewind().unwrap();
        assert_eq!(t.fob(&fob(Tape3430::SPACE_FILE, [0, 1, 0, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(t.medium.position(), 3);
        assert_eq!(t.fob(&fob(Tape3430::BACKSPACE_FILE, [0, 1, 0, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(t.medium.position(), 2, "on the load-point side of the mark");
        assert_eq!(t.fob(&fob(Tape3430::SPACE_BLOCK, [0, 1, 0, 0, 0, 0]), &mut NoIo), Ok(Tape3430::MARK_READ));
        assert_eq!(t.medium.position(), 3);
        assert!(!t.takes(Tape3430::BACKSPACE_BLOCK));
        assert_eq!(t.fob(&sense, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3430::BACKSPACE_BLOCK, [0, 1, 0, 0, 0, 0]), &mut NoIo), Ok(Tape3430::MARK_READ));
        assert_eq!(t.medium.position(), 2);
        let _ = std::fs::remove_file(&path);
    }

    /// The delayed check tape (38): at load point a plain device end; past it a device end that
    /// asks for a sense, the sense finding the drive ready and not at load point (the IOM's
    /// X'E018' X'000C', on which CPF's next open spaces on from where the tape is).
    #[test]
    fn check_tape_away_from_load_point_owes_a_sense() {
        let rec = |n: usize| {
            let mut v = (n as u32).to_le_bytes().to_vec();
            v.extend(std::iter::repeat(0x40).take(n));
            v.extend_from_slice(&(n as u32).to_le_bytes());
            v
        };
        let mut img = Vec::new();
        for part in [rec(80), rec(80), vec![0; 4], rec(80), vec![0; 4]] {
            img.extend(part);
        }
        let path = std::env::temp_dir().join(format!("solstice-3430-check-{}.tap", std::process::id()));
        std::fs::write(&path, &img).unwrap();
        let mut t = Tape3430::default();
        t.medium.mount(Some(&path)).unwrap();
        let check = fob(Tape3430::SET_MODE, [0, 0xD3, 0, 0, 0, 0]);
        assert_eq!(t.fob(&check, &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(t.attention.take(), Some(Tape3430::DEVICE_END), "at load point: device end alone");
        assert!(t.pending.is_empty());
        assert_eq!(t.fob(&fob(Tape3430::SPACE_FILE, [0, 1, 0, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&check, &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(t.attention.take(), Some(Tape3430::DEVICE_END | Tape3430::ATTENTION_SENSE));
        assert!(!t.takes(Tape3430::READ) && t.takes(Tape3430::SENSE), "the sense first");
        let sense = t.next_sense();
        assert_eq!((sense[7], sense[8]), (0, Tape3430::READY), "ready, not at load point");
        assert_eq!(t.medium.position(), 3, "the tape stays where it was");
        let _ = std::fs::remove_file(&path);
    }

    /// A drive that never had a reel (the machine started without one): a command ends in a unit
    /// check whose sense `#LOSGERP` decodes as E014 0013 "tape not mounted" -- sense byte 3 X'80',
    /// byte 5 X'02' (unit check at selection), drive sense byte 0 (7) X'40' intervention
    /// required, byte 1 (8) X'20' not ready, no load point -- not the bare byte 3 X'40' that
    /// once failed the control unit.  The sense is taken once; a reel mounted after it, the
    /// drive answers as any loaded drive.
    #[test]
    fn a_drive_with_no_reel_is_not_ready_until_one_is_mounted() {
        let mut t = Tape3430::default();
        let mut io = MemIo(vec![0; 0x3000]);
        let write = FobData { control: 0x8C, address: VirtualAddress::new(0x2000), ..fob(Tape3430::WRITE, [0, 1, 0, 0x4F, 0x01, 0x10]) };
        assert_eq!(t.fob(&write, &mut io), Ok(Tape3430::IO_ERROR));
        assert!(!t.takes(Tape3430::WRITE) && t.takes(Tape3430::SENSE), "the unit check is owed its sense");
        let sense = FobData { control: 0x88, address: VirtualAddress::new(0x40), ..fob(Tape3430::SENSE, [0; 6]) };
        assert_eq!(t.fob(&sense, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(&io.0[0x40..0x49], &[0x02, 0x00, 0x00, 0x80, 0x00, 0x02, 0x00, 0x40, 0x20]);
        assert_eq!(io.0[0x48] & Tape3430::LOAD_POINT, 0, "no reel: not at load point, so E014 0013 not 0008");
        // the operator mounts a reel: the next command is the loaded drive's
        let path = std::env::temp_dir().join(format!("solstice-3430-late-{}.tap", std::process::id()));
        std::fs::write(&path, b"").unwrap();
        t.medium.mount(Some(&path)).unwrap();
        assert!(t.takes(Tape3430::WRITE));
        io.0[0x2000..0x2008].copy_from_slice(&[0xC3, 0x80, 0, 0, 0, 0, 0x10, 0]);
        assert_eq!(t.fob(&write, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.medium.records(), 1);
        let _ = std::fs::remove_file(&path);
    }

    /// The IOM's write recovery as measured on CPF R8 (a data check injected into a SAVLIB):
    /// backspace block, erase gap, write the block again.  The erase leaves nothing from the
    /// position on, the rewrite lands where the failed block was, and the reel reads back as if
    /// the first write had worked.  Without its write ring the reel rejects an erase gap as any
    /// write; with no reel the drive is not ready.
    #[test]
    fn erase_gap_clears_ahead_of_a_rewrite() {
        let path = std::env::temp_dir().join(format!("solstice-3430-erg-{}.tap", std::process::id()));
        std::fs::write(&path, b"").unwrap();
        let mut t = Tape3430::default();
        t.medium.mount(Some(&path)).unwrap();
        let mut io = MemIo(vec![0; 0x3000]);
        io.0[0x2000..0x2008].copy_from_slice(&[0xC3, 0x80, 0, 0, 0, 0, 0x10, 0]);
        let write = FobData { control: 0x8C, address: VirtualAddress::new(0x2000), ..fob(Tape3430::WRITE, [0, 1, 0, 0x4F, 0x01, 0x10]) };
        for fill in [0xA1u8, 0xB2, 0xC3] {
            io.0[0x1000..0x1050].fill(fill);
            assert_eq!(t.fob(&write, &mut io), Ok(Bstat::COMPLETE));
        }
        assert_eq!(t.fob(&fob(Tape3430::WRITE_MARK, [0, 2, 0, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        // the third block failed: from just past it, back over it, erase, write it again
        t.medium.rewind().unwrap();
        t.medium.space(3, false).unwrap();
        assert_eq!(t.fob(&fob(Tape3430::BACKSPACE_BLOCK, [0, 1, 0, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(t.medium.position(), 2);
        assert_eq!(t.fob(&fob(Tape3430::ERASE_GAP, [0, 1, 0, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!((t.medium.position(), t.medium.records()), (2, 2), "the failed block and what followed are gone");
        io.0[0x1000..0x1050].fill(0xC4);
        assert_eq!(t.fob(&write, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3430::WRITE_MARK, [0, 2, 0, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        // read back: the first two as written, the rewrite, the marks
        assert_eq!(t.fob(&fob(Tape3430::REWIND, [0; 6]), &mut NoIo), Ok(Bstat::COMPLETE));
        let read = FobData { command_response: [0, 1, 0, 0x4F, 0, 0], ..FobData { command: Tape3430::READ, ..write.clone() } };
        for want in [0xA1u8, 0xB2, 0xC4] {
            io.0[0x1000..0x1050].fill(0);
            assert_eq!(t.fob(&read, &mut io), Ok(Bstat::COMPLETE));
            assert!(io.0[0x1000..0x1050].iter().all(|&b| b == want), "block {want:02X}");
        }
        assert_eq!(t.fob(&read, &mut io), Ok(Tape3430::MARK_READ));
        // no write ring: command reject, the reel untouched
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms.clone()).unwrap();
        if std::fs::OpenOptions::new().write(true).open(&path).is_err() {
            let mut p = Tape3430::default();
            p.medium.mount(Some(&path)).unwrap();
            p.medium.space(1, false).unwrap();
            assert_eq!(p.fob(&fob(Tape3430::ERASE_GAP, [0, 1, 0, 0, 0, 0]), &mut NoIo), Ok(Tape3430::IO_ERROR));
            assert_eq!(p.next_sense()[7], Tape3430::COMMAND_REJECT);
            assert_eq!(p.medium.records(), 5, "the reel as it was");
        }
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms).unwrap();
        // no reel: not ready
        let mut e = Tape3430::default();
        assert_eq!(e.fob(&fob(Tape3430::ERASE_GAP, [0, 1, 0, 0, 0, 0]), &mut NoIo), Ok(Tape3430::IO_ERROR));
        assert_eq!(e.next_sense(), Tape3430::not_ready_sense());
        let _ = std::fs::remove_file(&path);
    }

    /// Loop write-to-read, the IOM's last test after a data check outlasts its retries: it
    /// completes (the electronics good), moves no tape and leaves storage alone, so the IOM blames
    /// the tape.  With no reel the drive is not ready, as for any command.
    #[test]
    fn loop_write_to_read_completes_and_moves_nothing() {
        let path = std::env::temp_dir().join(format!("solstice-3430-lwr-{}.tap", std::process::id()));
        std::fs::write(&path, b"").unwrap();
        let mut t = Tape3430::default();
        t.medium.mount(Some(&path)).unwrap();
        let mut io = MemIo(vec![0; 0x3000]);
        io.0[0x2000..0x2008].copy_from_slice(&[0xC3, 0x80, 0, 0, 0, 0, 0x10, 0]);
        let write = FobData { control: 0x8C, address: VirtualAddress::new(0x2000), ..fob(Tape3430::WRITE, [0, 1, 0, 0x4F, 0x01, 0x10]) };
        for fill in [0xA1u8, 0xB2] {
            io.0[0x1000..0x1050].fill(fill);
            assert_eq!(t.fob(&write, &mut io), Ok(Bstat::COMPLETE));
        }
        // as the IOM issues it: the failing write's FOB with its command changed
        let lwr = FobData { command: Tape3430::LOOP_WRITE_TO_READ, ..write.clone() };
        let before = io.0.clone();
        assert_eq!(t.fob(&lwr, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((t.medium.position(), t.medium.records()), (2, 2), "no tape motion, nothing written");
        assert!(io.0 == before, "storage as it was");
        assert!(t.takes(Tape3430::WRITE), "no sense owed");
        let mut e = Tape3430::default();
        assert_eq!(e.fob(&lwr, &mut io), Ok(Tape3430::IO_ERROR));
        assert_eq!(e.next_sense(), Tape3430::not_ready_sense());
        let _ = std::fs::remove_file(&path);
    }

    /// A reel never written: the first read ends in a unit check, not capable at load point;
    /// INZTAP's writes (VOL1, HDR1, two tape marks) then go on it in the image's framing, read
    /// back as written; a reel without its write ring rejects a write.
    #[test]
    fn a_blank_reel_reads_as_not_capable_and_takes_writes() {
        let path = std::env::temp_dir().join(format!("solstice-3430-blank-{}.tap", std::process::id()));
        std::fs::write(&path, b"").unwrap();
        let mut t = Tape3430::default();
        t.medium.mount(Some(&path)).unwrap();
        let mut io = MemIo(vec![0; 0x3000]);
        let read = FobData { control: 0x8C, address: VirtualAddress::new(0x2000), ..fob(Tape3430::READ, [0, 1, 0, 0x4F, 0x01, 0x10]) };
        assert_eq!(t.fob(&read, &mut io), Ok(Tape3430::IO_ERROR));
        assert!(!t.takes(Tape3430::WRITE), "the unit check is owed its sense first");
        let sense = FobData { control: 0x88, address: VirtualAddress::new(0x40), ..fob(Tape3430::SENSE, [0; 6]) };
        assert_eq!(t.fob(&sense, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(&io.0[0x40..0x49], &[0x02, 0x00, 0, Tape3430::UNIT_CHECK, 0, 0, 0, 0, Tape3430::LOAD_POINT | Tape3430::NOT_CAPABLE]);
        // INZTAP CHECK(*NO): an 80-byte label from one page, another, then two tape marks
        let label = |text: &str| -> Vec<u8> {
            let mut v: Vec<u8> = text.bytes().map(|c| match c { b'0'..=b'9' => c - b'0' + 0xF0, b'A'..=b'I' => c - b'A' + 0xC1, b'J'..=b'R' => c - b'J' + 0xD1, b'S'..=b'Z' => c - b'S' + 0xE2, _ => 0x40 }).collect();
            v.resize(80, 0x40);
            v
        };
        let write = FobData { control: 0x8C, address: VirtualAddress::new(0x2000), ..fob(Tape3430::WRITE, [0, 1, 0, 0x4F, 0x01, 0x10]) };
        io.0[0x2000..0x2008].copy_from_slice(&[0xC3, 0x80, 0, 0, 0, 0, 0x10, 0]);
        io.0[0x1000..0x1050].copy_from_slice(&label("VOL1SAV001"));
        assert_eq!(t.fob(&write, &mut io), Ok(Bstat::COMPLETE));
        io.0[0x1000..0x1050].copy_from_slice(&label("HDR1"));
        assert_eq!(t.fob(&write, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3430::WRITE_MARK, [0, 2, 0, 0, 0, 0]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!((t.medium.position(), t.medium.records()), (4, 4));
        assert_eq!(t.medium.volume(), Some("SAV001"));
        // SIMH framing (a blank reel's): 80-byte records need no pad; the file ends in the marks
        let img = std::fs::read(&path).unwrap();
        assert_eq!(img.len(), 2 * (4 + 80 + 4) + 2 * 4);
        assert_eq!(&img[..4], &80u32.to_le_bytes());
        assert_eq!(&img[img.len() - 8..], &[0; 8]);
        // read back from the start: VOL1, HDR1, the mark
        assert_eq!(t.fob(&fob(Tape3430::REWIND, [0; 6]), &mut NoIo), Ok(Bstat::COMPLETE));
        let read = FobData { command_response: [0, 1, 0, 0x4F, 0, 0], ..read };
        io.0[0x1000..0x1050].fill(0);
        assert_eq!(t.fob(&read, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(&io.0[0x1000..0x1050], &label("VOL1SAV001")[..]);
        assert_eq!(t.fob(&read, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&read, &mut io), Ok(Tape3430::MARK_READ));
        // clear tape from the second label: the reel ends after VOL1
        t.medium.rewind().unwrap();
        t.medium.space(1, false).unwrap();
        assert_eq!(t.fob(&sense, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3430::CLEAR, [0; 6]), &mut NoIo), Ok(Bstat::COMPLETE));
        assert_eq!(t.medium.records(), 1);
        // no write ring: a write is rejected (unit check, command reject), the reel untouched
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms.clone()).unwrap();
        let mut p = Tape3430::default();
        p.medium.mount(Some(&path)).unwrap();
        assert_eq!(p.fob(&write, &mut io), Ok(Tape3430::IO_ERROR));
        assert_eq!((p.next_sense()[3], p.next_sense()[7], p.next_sense()[8]), (Tape3430::UNIT_CHECK, Tape3430::COMMAND_REJECT, Tape3430::LOAD_POINT));
        assert_eq!(p.medium.records(), 3, "VOL1 and the two closing marks, as mounted");
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms).unwrap();
        let _ = std::fs::remove_file(&path);
    }

    /// The SNA scheme: 00nnnnnn n literal bytes, 10nnnnnn n blanks, 11nnnnnn n copies of the
    /// next byte; 01 does not decode.
    #[test]
    fn a_compressed_block_expands() {
        assert_eq!(Tape3430::expand(&[0x02, 0xC1, 0xC2, 0x83, 0xC4, 0x00]), Some(vec![0xC1, 0xC2, 0x40, 0x40, 0x40, 0, 0, 0, 0]));
        assert_eq!(Tape3430::expand(&[0x41]), None);
        assert_eq!(Tape3430::expand(&[0x05, 0xC1]), None, "a literal run past the block");
    }

}
