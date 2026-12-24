//! The System/38's 3410 magnetic tape unit on its 3411 control, OU X'15' (the machine
//! configuration record's `341101010003`, class X'18', registers A0 and A1), over a SIMH `.tap`
//! reel ([`solstice_devices::tape::Tape6382`]).
//!
//! The VMC drives it with its own IOM, not the 3430's: the command codes mostly agree, but what
//! the IOM expects back does not (its sense is the 3411's 32-byte device status, an exception is
//! unit exception with the cause in that status, 5C is its mode set).  The commands are modelled
//! as the IOM issues them in CPF's install from the 3410, a copy from tape and a save to it;
//! anything else stops the run naming the FOB, so nothing is guessed.  What the IOM reads from
//! a drive with no reel, a reel without its ring and its loop write-to-read is read off its error
//! recovery, `#LOTAERP`.  Not modelled yet: clear tape (4C), which request I/O can issue.

use solstice_cpu_impi::system::{Bstat, ChannelIo, ChannelStop};
use solstice_devices::tape::Tape6382;
use solstice_devices::traits::{SpaceStop, StorageUnit, TapeRead, TapeUnit};

use crate::s38::FobData;

/// The 3410 tape unit and its 3411 control.
#[derive(Default)]
pub struct Tape3410 {
    pub medium: Tape6382,
    /// Device end owed to the channel, as its attention's cmd/resp F ([`Tape3410::DEVICE_END`]).
    pub attention: Option<u8>,
    /// The exception of the previous command, which the next sense reports: (device status
    /// byte 1, the count at X'16'-X'17').  Any other command clears it.
    pub exception: Option<(u8, u16)>,
    /// The unit check of the previous command, which the next sense reports: the 3411's
    /// subsystem sense bytes 0 and 1 (device status bytes 8 and 9), status byte 3
    /// [`Tape3410::UNIT_CHECK`].  Any other command clears it.
    pub check: Option<(u8, u8)>,
    /// Whether a sense has read [`Tape3410::exception`] or [`Tape3410::check`] yet
    /// ([`Tape3410::takes`]).
    pub sensed: bool,
    /// The last mode-set order ([`Tape3410::MODE_SET`]).
    pub mode: Option<u8>,
}

impl std::fmt::Debug for Tape3410 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tape3410({})", self.medium.describe())
    }
}

impl Tape3410 {
    /// The machine configuration record's OU for the 3411 (`341101010003`).
    pub const OU: u8 = 0x15;

    /// 0C: start, the IOM's vary-on: no data, cmd/resp A the configuration record's byte and
    /// B-D the attachment's registers (as the SCA's 0C).  Completes.
    pub const START: u8 = 0x0C;
    /// 5C: mode set, cmd/resp B a 3420-style order the IOM chooses from the tape's sense (X'C3'
    /// 1600 BPI phase encoded, X'CB' 800 BPI NRZI).  A read senses the tape's own recording, so
    /// the order is kept and the command completes.
    pub const MODE_SET: u8 = 0x5C;
    /// 04: reset, no data: CPF's save sends it after reading the labels to the tape mark that
    /// ends them.  The IOM retries it while BSTAT is X'4007' and then wants it complete (its
    /// response's BSTAT byte E X'01'), else error E170, "reset command failed".  Taken as the
    /// control's reset: complete, no tape motion (chosen here: what it resets in the 3411 is not
    /// known).
    pub const RESET: u8 = 0x04;
    /// 0A: sense, the 3411's device status ([`Tape3410::STATUS_BYTES`]) into the FOB's data.
    pub const SENSE: u8 = 0x0A;
    /// 34: rewind, cmd/resp B X'01'.  Completes at once; the drive's device end comes after,
    /// as an attention ([`Tape3410::DEVICE_END`]), and ends the IOM's wait.
    pub const REWIND: u8 = 0x34;
    /// B4: rewind and unload, 34's sibling (the IOM picks one by its request's options); CPF's
    /// install issues it twice after loading QSYS, the second to the drive the first unloaded,
    /// and its power down again.  Taken as the rewind, the reel left on the drive (chosen here:
    /// what the 3411 answers a command to an empty drive is not known, and the install goes
    /// through with the reel kept; the operator unloads it, `solstice media DIR --tape eject`).
    pub const REWIND_UNLOAD: u8 = 0xB4;
    /// 24: space file forward, cmd/resp B the count of files: the tape moves past that many
    /// tape marks.  The IOM reaches a labelled file's data so, past VOL1/HDR1's mark.
    pub const SPACE_FILE: u8 = 0x24;
    /// A4: space file backward, cmd/resp B the count: the tape is left on the load-point side
    /// of the last mark passed, so a read forward reads that mark again (CPF's restore backs
    /// over a file's data and its predecessor's trailer labels so).
    pub const BACKSPACE_FILE: u8 = 0xA4;
    /// 14: space blocks forward, cmd/resp B the count: the scheduler builds it (CPF's save
    /// steps over VOL1 with it before writing its header).  94 spaces backward (the error
    /// recovery's command list pairs them, as the 3430 IOM's table maps RD 14 and 1C).  A tape
    /// mark met ends the spacing as it ends a read, the tape past it in the direction of travel.
    pub const SPACE_BLOCK: u8 = 0x14;
    pub const BACKSPACE_BLOCK: u8 = 0x94;
    /// 02: read forward into the FOB's data (control X'04': an ALE stack); cmd/resp B the
    /// number of blocks (CPF's copy from tape asks for several, its restore for one), C-D each
    /// block's length (X'0050' a label, X'7C00' the restore's data, X'8000' any): the count
    /// itself, not less one as the 3430's.  The blocks lie one after another in the buffer, each
    /// at a stride of the count.
    pub const READ: u8 = 0x02;
    /// 01: write blocks from the FOB's data (control X'0C': an ALE stack), cmd/resp B the count
    /// of blocks, C-D each one's length, the count itself as the read's; the blocks lie one
    /// after another in the buffer (CPF writes HDR1 and HDR2 in one, B X'02').  The IOM's
    /// scheduler builds it with B X'01' for load/dump's blocks and passes request I/O's
    /// (labels, a copy to tape) through.  The blocks go at the position: what followed them on
    /// the reel is gone.
    pub const WRITE: u8 = 0x01;
    /// 54: write tape marks, cmd/resp B the count: the request descriptor's own code (the
    /// 3430's IOM passes it through the same, GA21-9800-01 p.99), one of the commands the
    /// 3410's error recovery knows.
    pub const WRITE_MARK: u8 = 0x54;
    /// 44: erase gap, which the 3410's error recovery (`#LOTAERP`) issues itself between
    /// backspacing over a block written with a data check and writing it again (backspace X'94',
    /// erase gap, write: as the 3430's IOM, whose manual gives the pass, GA21-9800-01 p.96).  The
    /// 3411 erases a 3-inch gap in write status: in the record model nothing from the position
    /// on, as [`solstice_devices::traits::TapeUnit::erase`] leaves it, and the rewrite begins
    /// there.  As the writes, it needs the write ring ([`Tape3410::FILE_PROTECTED`] without
    /// it), and with no reel the drive is not ready.
    pub const ERASE_GAP: u8 = 0x44;
    /// 69: loop write-to-read (LWR), the drive's check of its write and read electronics, no
    /// tape motion.  `#LOTAERP` issues it (+16F2, +2220, +3408, +3A0C) when a data check outlasts
    /// the retries and judges the drive by its ending (+349A): clean, hardware code 7900 "Read
    /// back data (LWR passed)", the tape blamed; else 7700 "(LWR failed)" (the Problem
    /// Determination Guide's 3410 codes, SC21-7876-6 p.2-127).  As on the 3430: the emulated
    /// drive's electronics do not fail, so it completes, the tape and storage as they were.
    pub const LOOP_WRITE_TO_READ: u8 = 0x69;

    /// The 3411's device status, as the sense returns it: byte 1 the exception
    /// ([`Tape3410::TAPE_MARK`], [`Tape3410::WRONG_LENGTH`]), byte 3 the attachment's error
    /// class, 5-7 detail codes, 8 on the control's own sense, X'16'-X'17' a read's count.  The
    /// IOM's error recovery clears 32 bytes for it.
    pub const STATUS_BYTES: usize = 32;
    /// Status byte X'0A': the tape unit's sense byte 0 (the 3411 puts the unit's sense bytes 0,
    /// 1, 2 in its own bytes 2, 4, 6), of which the control keeps
    /// bits 5 and 7 as the unit's state.  The IOM takes the drive as ready only with X'05'
    /// there; else CPF ends its use of the device ("dropped ready", the Problem Determination
    /// Guide's 3410 codes, SC21-7876 p.2-127).
    pub const UNIT_STATE: usize = 0x0A;
    /// [`Tape3410::UNIT_STATE`] of a drive loaded and ready.
    pub const READY: u8 = 0x05;
    /// [`Tape3410::UNIT_STATE`] X'40', tape unit sense byte 0 bit 1: not file protected, the
    /// reel's write-enable ring in (the bit the 360/370 attachment inverts to FILE
    /// PROTECTED).  The IOM sets its request's write-protect flag
    /// when the bit is off, and CPF then asks the operator for the ring ("Write ring missing").
    /// A reel whose `.tap` file is read-only has no ring.
    pub const NOT_FILE_PROTECTED: u8 = 0x40;
    /// BSTAT byte E X'08', unit exception: the 3411 ends a read so when it meets a tape mark or
    /// a block of another length than the count; the IOM then
    /// senses, and finds the cause in status byte 1.
    pub const UNIT_EXCEPTION: Bstat = Bstat(0x0800);
    /// Status byte 1 X'80': the read met a tape mark ("tape mark sensed" to the IOM's caller).
    /// X'20' is also a tape mark to the IOM; X'40' without either is a wrong length; any other
    /// exception it logs as a hardware error.
    pub const TAPE_MARK: u8 = 0x80;
    /// BSTAT byte E X'04': the drive not ready.  `#LOTAERP` +0554 sends a command that ends so to
    /// +2D4C, which senses and reads the cause in status byte 1 ([`Tape3410::DRIVE_NOT_READY`]).
    pub const NOT_READY: Bstat = Bstat(0x0400);
    /// Status byte 1 X'04': the drive not ready.  `#LOTAERP` +2ECA: hardware code 8100 "drive not
    /// ready (command reject)", and the feedback by [`Tape3410::UNIT_STATE`] X'10', the tape at
    /// load point -- E014 0008 "at load point but not ready" with it, E014 0013 "tape not mounted
    /// on drive" without (GA21-9800-01 p.79), whose recovery is "mount the tape, make the drive
    /// ready and restart".  A drive with no reel is not at load point: 0013.
    pub const DRIVE_NOT_READY: u8 = 0x04;
    /// BSTAT byte E X'02', I/O error: `#LOTAERP` +0566 senses (+0986) and decodes the status for
    /// the failing command.
    pub const IO_ERROR: Bstat = Bstat(0x0200);
    /// Status byte 3 X'80': a unit check, the 3411's sense in status bytes 8 on (+0CEE).
    pub const UNIT_CHECK: u8 = 0x80;
    /// Status byte 8 (subsystem sense byte 0) X'04': the command rejected, the cause in byte 9
    /// (`#LOTAERP` +0E64..+0EC0: X'01' not capable, 8B00; X'40' file protected, below) -- the
    /// Problem Determination Guide's 3410 codes 81xx-8Cxx, all "(command reject)".
    pub const COMMAND_REJECT: u8 = 0x04;
    /// Status byte 9 (subsystem sense byte 1) X'40' with [`Tape3410::COMMAND_REJECT`]: file
    /// protected.  `#LOTAERP` +0F5C: hardware code 8600 "tape drive file protected", and with the
    /// ring out ([`Tape3410::NOT_FILE_PROTECTED`] off in [`Tape3410::UNIT_STATE`]) E010 0006
    /// "write ring is missing", "correct problem, reissue REQIO" (GA21-9800-01 p.78).
    pub const FILE_PROTECTED: u8 = 0x40;
    /// Status byte 1 X'40': a block shorter or longer than the count.  X'16'-X'17' then hold
    /// the block's own length, the bytes read, not a residual: the IOM copies it to the
    /// request, and the restore takes it over 512 as the pages its buffer holds.
    pub const WRONG_LENGTH: u8 = 0x40;
    /// The end of a disconnected operation (the rewind's), an attention of OU 15 with F X'02'
    /// (the channel IOM routes it to the 3410's IOM) and drive 0 in bits X'30'.
    pub const DEVICE_END: u8 = 0x02;

    /// Whether the unit starts command `command` now: while an exception is owed its sense,
    /// only the sense.  The IOM keeps its next read queued while it handles a read's exception;
    /// started at once, that read went on past the label's tape mark into the second mark of a
    /// reel INZTAP had just written, and the save ended in error E110.  So the queued command
    /// waits on the OU queue behind the sense, as the 3430's does (chosen here, as there: the
    /// hardware's mechanism is not documented).
    pub fn takes(&self, command: u8) -> bool {
        command == Self::SENSE || (self.exception.is_none() && self.check.is_none()) || self.sensed
    }

    /// The device status the next sense returns: the drive's state, and the previous command's
    /// exception if it had one.
    pub fn status(&self) -> [u8; Self::STATUS_BYTES] {
        let mut s = [0; Self::STATUS_BYTES];
        // a drive with no reel is not ready (chosen here: the unit's bits clear)
        s[Self::UNIT_STATE] = match (self.medium.media_present(), self.medium.write_protected()) {
            (false, _) => 0,
            (true, true) => Self::READY,
            (true, false) => Self::READY | Self::NOT_FILE_PROTECTED,
        };
        if let Some((byte1, count)) = self.exception {
            s[1] = byte1;
            s[0x16..0x18].copy_from_slice(&count.to_be_bytes());
        }
        if let Some((byte8, byte9)) = self.check {
            s[3] = Self::UNIT_CHECK;
            s[8] = byte8;
            s[9] = byte9;
        }
        s
    }

    /// A command the OU takes.
    pub fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Bstat, ChannelStop> {
        let cr: String = fob.command_response.iter().map(|b| format!("{b:02x}")).collect();
        let at = format!("record {} of {}{}", self.medium.position(), self.medium.records(), if self.medium.media_present() { "" } else { " (no reel)" });
        if io.tracing() {
            io.trace(&format!("3410 OU 15: command {:02X}, control {:02X}, cmd/resp {cr}, data {} ({at})", fob.command, fob.control, fob.address));
        }
        if fob.command == Self::SENSE {
            // the status stays for the next sense too: only another command clears it
            self.sensed = true;
            if fob.control & 0x08 != 0 {
                let s = self.status();
                io.write(fob.address, &s)?;
                if io.tracing() {
                    io.trace(&format!("3410 OU 15: sense: {}", s.iter().map(|b| format!("{b:02x}")).collect::<String>()));
                }
            }
            return Ok(Bstat::COMPLETE);
        }
        self.exception = None;
        self.check = None;
        self.sensed = false;
        if (fob.command == Self::START || fob.command == Self::RESET) && fob.control & 0x08 == 0 {
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::MODE_SET && fob.control & 0x08 == 0 {
            self.mode = Some(fob.command_response[1]);
            return Ok(Bstat::COMPLETE);
        }
        let known = matches!(fob.command, Self::REWIND | Self::REWIND_UNLOAD | Self::SPACE_FILE | Self::BACKSPACE_FILE | Self::SPACE_BLOCK | Self::BACKSPACE_BLOCK | Self::READ | Self::WRITE | Self::WRITE_MARK | Self::ERASE_GAP | Self::LOOP_WRITE_TO_READ);
        if known && !self.medium.media_present() {
            // no reel: the drive is not ready, and the status says so ([`Tape3410::NOT_READY`]);
            // CPF ends the command "not ready", and once a reel is mounted it works
            self.exception = Some((Self::DRIVE_NOT_READY, 0));
            if io.tracing() {
                io.trace(&format!("3410 OU 15: command {:02X} with no reel: not ready", fob.command));
            }
            return Ok(Self::NOT_READY);
        }
        if (fob.command == Self::REWIND || fob.command == Self::REWIND_UNLOAD) && fob.control & 0x08 == 0 {
            self.medium.rewind().map_err(|e| ChannelStop(format!("3410 rewind: {e}")))?;
            self.attention = Some(Self::DEVICE_END);
            return Ok(Bstat::COMPLETE);
        }
        if (fob.command == Self::SPACE_FILE || fob.command == Self::BACKSPACE_FILE) && fob.control & 0x08 == 0 {
            let n = i64::from(fob.command_response[1].max(1));
            let n = if fob.command == Self::BACKSPACE_FILE { -n } else { n };
            let r = self.medium.space(n, true).map_err(|e| ChannelStop(format!("3410 space file: {e}")))?;
            if io.tracing() {
                io.trace(&format!("3410 OU 15: space file {n}: {r:?}, now at record {}", self.medium.position()));
            }
            if r.stop != SpaceStop::Done {
                return Err(ChannelStop(format!("3410 space file {n} from {at}: {r:?}: the unit's status for that is not modelled")));
            }
            return Ok(Bstat::COMPLETE);
        }
        if (fob.command == Self::SPACE_BLOCK || fob.command == Self::BACKSPACE_BLOCK) && fob.control & 0x08 == 0 {
            let n = i64::from(fob.command_response[1].max(1));
            let n = if fob.command == Self::BACKSPACE_BLOCK { -n } else { n };
            let r = self.medium.space(n, false).map_err(|e| ChannelStop(format!("3410 space block: {e}")))?;
            if io.tracing() {
                io.trace(&format!("3410 OU 15: space block {n}: {r:?}, now at record {}", self.medium.position()));
            }
            return match r.stop {
                SpaceStop::Done => Ok(Bstat::COMPLETE),
                // the count: the blocks spaced before the mark (chosen here, as a read's)
                SpaceStop::MarkHit => {
                    self.exception = Some((Self::TAPE_MARK, r.spaced as u16));
                    Ok(Self::UNIT_EXCEPTION)
                }
                _ => Err(ChannelStop(format!("3410 space block {n} from {at}: {r:?}: the unit's status for that is not modelled"))),
            };
        }
        if fob.command == Self::READ && fob.control & 0x08 != 0 {
            return self.read(fob, io, &at);
        }
        if matches!(fob.command, Self::WRITE | Self::WRITE_MARK | Self::ERASE_GAP) && self.medium.write_protected() {
            // a reel without its write ring: the command rejected, file protected
            self.check = Some((Self::COMMAND_REJECT, Self::FILE_PROTECTED));
            if io.tracing() {
                io.trace(&format!("3410 OU 15: command {:02X} to a reel without its write ring: unit check, command reject, file protected", fob.command));
            }
            return Ok(Self::IO_ERROR);
        }
        if fob.command == Self::WRITE && fob.control & 0x08 != 0 {
            let r = fob.command_response;
            let n = usize::from(u16::from_be_bytes([r[2], r[3]]));
            let blocks = usize::from(r[1].max(1));
            // without page chaining the data address names one area (as the read's)
            let data = if fob.page_chaining() {
                let pages = crate::s38::Magazine::ale_stack(fob.address, n * blocks, io)?;
                crate::s38::gather(io, &pages, n * blocks, "3410 write")?
            } else {
                io.read(fob.address, n * blocks)?
            };
            for block in data.chunks(n.max(1)) {
                self.medium.write_block(block).map_err(|e| ChannelStop(format!("3410 write ({at}): {e}")))?;
            }
            if io.tracing() {
                io.trace(&format!("3410 OU 15: write: {blocks} block(s) of {n} bytes, now record {} of {}", self.medium.position(), self.medium.records()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::WRITE_MARK && fob.control & 0x08 == 0 {
            for _ in 0..fob.command_response[1].max(1) {
                self.medium.write_mark().map_err(|e| ChannelStop(format!("3410 write tape mark ({at}): {e}")))?;
            }
            if io.tracing() {
                io.trace(&format!("3410 OU 15: write tape mark x{}, now record {} of {}", fob.command_response[1].max(1), self.medium.position(), self.medium.records()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::LOOP_WRITE_TO_READ {
            if io.tracing() {
                io.trace(&format!("3410 OU 15: loop write-to-read: good; the tape at record {}", self.medium.position()));
            }
            return Ok(Bstat::COMPLETE);
        }
        if fob.command == Self::ERASE_GAP && fob.control & 0x08 == 0 {
            self.medium.erase().map_err(|e| ChannelStop(format!("3410 erase gap ({at}): {e}")))?;
            if io.tracing() {
                io.trace(&format!("3410 OU 15: erase gap: nothing from record {} on", self.medium.position()));
            }
            return Ok(Bstat::COMPLETE);
        }
        Err(ChannelStop(format!("3410 (OU 15) command {:02X} (control {:02X}, cmd/resp {cr}, data {}; tape at {at}): not modelled yet", fob.command, fob.control, fob.address)))
    }

    /// 02: cmd/resp B blocks of C-D bytes.  A tape mark or a block of another length ends the
    /// read with unit exception; the blocks read before it are in the buffer.
    fn read(&mut self, fob: &FobData, io: &mut dyn ChannelIo, at: &str) -> Result<Bstat, ChannelStop> {
        let r = fob.command_response;
        let n = usize::from(u16::from_be_bytes([r[2], r[3]]));
        let blocks = usize::from(r[1].max(1));
        let mut data = Vec::new();
        let mut end = Bstat::COMPLETE;
        for k in 0..blocks {
            match self.medium.read_forward(n).map_err(|e| ChannelStop(format!("3410 read: {e}")))? {
                TapeRead::Block { data: mut b, overlength } => {
                    let full = overlength.unwrap_or(b.len());
                    if k + 1 < blocks {
                        // the next block starts a count further on
                        b.resize(n, 0);
                    }
                    data.extend(b);
                    if full != n {
                        if io.tracing() {
                            io.trace(&format!("3410 OU 15: read: record {}, a {full}-byte block for a count of {n}: wrong length", self.medium.position() - 1));
                        }
                        self.exception = Some((Self::WRONG_LENGTH, full as u16));
                        end = Self::UNIT_EXCEPTION;
                        break;
                    }
                }
                TapeRead::Mark => {
                    // X'16'-X'17' the blocks read before the mark (chosen here: how the 3411
                    // reports a read of several blocks that ends early is not known; a read of
                    // one ends with 0 there)
                    if io.tracing() {
                        io.trace(&format!("3410 OU 15: read: a tape mark (record {}) after {k} block(s)", self.medium.position() - 1));
                    }
                    self.exception = Some((Self::TAPE_MARK, k as u16));
                    end = Self::UNIT_EXCEPTION;
                    break;
                }
                other => return Err(ChannelStop(format!("3410 read at {at}: {other:?}: not modelled yet"))),
            }
        }
        if !data.is_empty() {
            // without page chaining the data address names one area, the block runs on across
            // page ends
            let pages = if fob.page_chaining() { crate::s38::Magazine::ale_stack(fob.address, data.len(), io)? } else { vec![fob.address] };
            if fob.page_chaining() {
                crate::s38::scatter(io, &pages, &data, "3410 read")?;
            } else {
                io.write(fob.address, &data)?;
            }
            if io.tracing() {
                io.trace(&format!("3410 OU 15: read: {} bytes into {} page(s), now at record {}", data.len(), pages.len(), self.medium.position()));
            }
        }
        Ok(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_impi::address::{Step, VirtualAddress};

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

    fn fob(command: u8, cr: [u8; 6]) -> FobData {
        FobData { at: VirtualAddress::new(0), ou: Tape3410::OU, command, control: 0x80, address: VirtualAddress::new(0), bytes: vec![], command_response: cr }
    }

    /// A sense into X'40'.
    fn sense() -> FobData {
        FobData { control: 0x88, address: VirtualAddress::new(0x40), ..fob(Tape3410::SENSE, [0; 6]) }
    }

    /// A read of `blocks` blocks of `n` bytes into X'1000', one data address.
    fn read(blocks: u8, n: u16) -> FobData {
        let [hi, lo] = n.to_be_bytes();
        FobData { control: 0x88, address: VirtualAddress::new(0x1000), ..fob(Tape3410::READ, [0, blocks, hi, lo, 0, 0]) }
    }

    /// A reel in SIMH framing: records of the given lengths (each filled with its index + 1),
    /// 0 a tape mark.
    fn reel(name: &str, records: &[usize]) -> std::path::PathBuf {
        let mut img = Vec::new();
        for (i, &n) in records.iter().enumerate() {
            if n == 0 {
                img.extend([0; 4]);
                continue;
            }
            img.extend((n as u32).to_le_bytes());
            img.extend(std::iter::repeat(i as u8 + 1).take(n));
            if n % 2 == 1 {
                img.push(0);
            }
            img.extend((n as u32).to_le_bytes());
        }
        let path = std::env::temp_dir().join(format!("solstice-3410-{name}-{}.tap", std::process::id()));
        std::fs::write(&path, &img).unwrap();
        path
    }

    /// The install's way through a labelled reel: start, mode set, an 80-byte label, space file
    /// to the data, a block shorter than the count (wrong length, its length in the status),
    /// the tape mark after it; a sense without an exception reports the drive ready.
    #[test]
    fn a_label_then_a_file_reads_with_its_exceptions_in_the_status() {
        let path = reel("labels", &[80, 80, 0, 643, 0, 80, 0, 0]);
        let mut t = Tape3410::default();
        t.medium.mount(Some(&path)).unwrap();
        let mut io = MemIo(vec![0; 0x4000]);
        assert_eq!(t.fob(&fob(Tape3410::START, [0x18, 0xA0, 0xA1, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3410::RESET, [0; 6]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.medium.position(), 0, "reset moves no tape");
        assert_eq!(t.fob(&fob(Tape3410::MODE_SET, [0, 0xC3, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.mode, Some(0xC3));
        assert_eq!(t.fob(&sense(), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((io.0[0x41], io.0[0x40 + Tape3410::UNIT_STATE]), (0, Tape3410::READY | Tape3410::NOT_FILE_PROTECTED));
        // VOL1: exactly the count
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((io.0[0x1000], io.0[0x104F], io.0[0x1050]), (1, 1, 0));
        // past HDR1 and its mark: the data
        assert_eq!(t.fob(&fob(Tape3410::SPACE_FILE, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.medium.position(), 3);
        // 643 bytes for a count of X'7C00': unit exception, status byte 1 X'40', 643 at X'16'
        assert_eq!(t.fob(&read(1, 0x7C00), &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        assert_eq!((io.0[0x1000], io.0[0x1282], io.0[0x1283]), (4, 4, 0));
        assert!(!t.takes(Tape3410::READ) && t.takes(Tape3410::SENSE), "the exception is owed its sense: only the sense is taken");
        assert_eq!(t.fob(&sense(), &mut io), Ok(Bstat::COMPLETE));
        assert!(t.takes(Tape3410::READ));
        assert_eq!(io.0[0x41], Tape3410::WRONG_LENGTH);
        assert_eq!(&io.0[0x56..0x58], &643u16.to_be_bytes());
        assert_eq!(t.fob(&sense(), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[0x41], Tape3410::WRONG_LENGTH, "a second sense still finds it");
        // the mark: unit exception, X'80', nothing moved
        io.0[0x1000] = 0xEE;
        assert_eq!(t.fob(&read(1, 0x7C00), &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        assert_eq!(io.0[0x1000], 0xEE);
        assert_eq!(t.fob(&sense(), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((io.0[0x41], &io.0[0x56..0x58]), (Tape3410::TAPE_MARK, &[0u8, 0][..]));
        // back over the mark just read: before it, so it reads again
        assert_eq!(t.fob(&fob(Tape3410::BACKSPACE_FILE, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.medium.position(), 4);
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        // another command clears the exception
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&sense(), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[0x41], 0);
        assert!(t.fob(&fob(0x7E, [0; 6]), &mut io).is_err(), "a command not modelled stops the run");
        let _ = std::fs::remove_file(&path);
    }

    /// A copy from tape reads several blocks at a stride of the count, into a page chain; a
    /// longer block is cut to the count with its own length in the status, and a mark ends the
    /// read with the blocks before it in the buffer.
    #[test]
    fn a_read_of_several_blocks_strides_by_the_count() {
        let path = reel("blocks", &[100, 100, 60, 0, 300, 0, 0]);
        let mut t = Tape3410::default();
        t.medium.mount(Some(&path)).unwrap();
        let mut io = MemIo(vec![0; 0x4000]);
        // three blocks of 100 asked: 100, 100, then 60: wrong length after all three moved
        assert_eq!(t.fob(&read(3, 100), &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        assert_eq!((io.0[0x1000], io.0[0x1063], io.0[0x1064], io.0[0x10C7], io.0[0x10C8], io.0[0x1103], io.0[0x1104]), (1, 1, 2, 2, 3, 3, 0));
        assert_eq!(t.status()[1], Tape3410::WRONG_LENGTH);
        assert_eq!(&t.status()[0x16..0x18], &60u16.to_be_bytes());
        // two blocks asked, the mark first: nothing moved, 0 blocks
        assert_eq!(t.fob(&read(2, 100), &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        assert_eq!(t.status()[1], Tape3410::TAPE_MARK);
        // a 300-byte block for a count of 256, page-chained over two pages
        let chained = FobData { control: 0x8C, address: VirtualAddress::new(0x3000), ..read(1, 256) };
        io.0[0x3000..0x3010].copy_from_slice(&[0xC3, 0, 0, 0, 0, 0, 0x11, 0xC0, 0xC3, 0x80, 0, 0, 0, 0, 0x20, 0]);
        assert_eq!(t.fob(&chained, &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        assert_eq!((io.0[0x11FF], io.0[0x2000], io.0[0x20BF], io.0[0x20C0]), (5, 5, 5, 0), "64 bytes to the first page's end, 192 on");
        assert_eq!(&t.status()[0x16..0x18], &300u16.to_be_bytes());
        // the mark then the end of data: the second stops the run
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        assert!(t.fob(&read(1, 0x50), &mut io).is_err(), "reading past the end of data stops the run");
        let _ = std::fs::remove_file(&path);
    }

    /// A save's way onto a blank reel: two labels, a mark, a block from a page chain, two marks;
    /// read back as written; two labels in one write go on as two blocks.
    #[test]
    fn writes_go_on_the_reel_and_read_back() {
        let path = std::env::temp_dir().join(format!("solstice-3410-write-{}.tap", std::process::id()));
        std::fs::write(&path, b"").unwrap();
        let mut t = Tape3410::default();
        t.medium.mount(Some(&path)).unwrap();
        let mut io = MemIo(vec![0; 0x4000]);
        let write = |n: u16, control: u8, at: u64| {
            let [hi, lo] = n.to_be_bytes();
            FobData { control, address: VirtualAddress::new(at), ..fob(Tape3410::WRITE, [0, 1, hi, lo, 0, 0]) }
        };
        io.0[0x1000..0x1050].fill(0xE5);
        assert_eq!(t.fob(&write(0x50, 0x88, 0x1000), &mut io), Ok(Bstat::COMPLETE));
        io.0[0x1000..0x1050].fill(0xC8);
        assert_eq!(t.fob(&write(0x50, 0x88, 0x1000), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3410::WRITE_MARK, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        // 600 bytes over two pages of an ALE stack: 0x1F00 to its page end, then 0x2400
        io.0[0x3000..0x3010].copy_from_slice(&[0xC3, 0, 0, 0, 0, 0, 0x1F, 0x00, 0xC3, 0x80, 0, 0, 0, 0, 0x24, 0]);
        io.0[0x1F00..0x2000].fill(0x11);
        io.0[0x2400..0x2600].fill(0x22);
        assert_eq!(t.fob(&write(600, 0x8C, 0x3000), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3410::WRITE_MARK, [0, 2, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((t.medium.position(), t.medium.records()), (6, 6));
        // back from the start: space block over VOL1, read HDR1, back a block, read it again;
        // spacing into the mark ends with the mark's exception
        assert_eq!(t.fob(&fob(Tape3410::REWIND, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3410::SPACE_BLOCK, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[0x1000], 0xC8);
        assert_eq!(t.fob(&fob(Tape3410::BACKSPACE_BLOCK, [0, 2, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[0x1000], 0xE5);
        assert_eq!(t.fob(&fob(Tape3410::SPACE_BLOCK, [0, 3, 0, 0, 0, 0]), &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        assert_eq!((t.status()[1], t.medium.position()), (Tape3410::TAPE_MARK, 3));
        assert_eq!(t.fob(&sense(), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3410::REWIND, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3410::SPACE_FILE, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&read(1, 600), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((io.0[0x1000], io.0[0x10FF], io.0[0x1100], io.0[0x1257]), (0x11, 0x11, 0x22, 0x22));
        assert_eq!(t.fob(&read(1, 600), &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        assert_eq!(t.status()[1], Tape3410::TAPE_MARK);
        // HDR1 and HDR2 in one write, over the mark: two 80-byte blocks
        t.medium.rewind().unwrap();
        t.medium.space(1, false).unwrap();
        io.0[0x1000..0x1050].fill(0xC1);
        io.0[0x1050..0x10A0].fill(0xC2);
        let two = FobData { control: 0x88, address: VirtualAddress::new(0x1000), ..fob(Tape3410::WRITE, [0, 2, 0, 0x50, 0, 0]) };
        assert_eq!(t.fob(&two, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((t.medium.position(), t.medium.records()), (3, 3));
        t.medium.rewind().unwrap();
        t.medium.space(2, false).unwrap();
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[0x1000], 0xC2);
        // a read-only reel has no write ring: the status says file protected, a write ends in
        // an I/O error with the unit check
        // (where the host lets this user write through a read-only mode, as root's does, the
        // reel is writable and there is nothing to test)
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms.clone()).unwrap();
        if std::fs::OpenOptions::new().write(true).open(&path).is_err() {
            let mut p = Tape3410::default();
            p.medium.mount(Some(&path)).unwrap();
            assert_eq!(p.status()[Tape3410::UNIT_STATE], Tape3410::READY);
            let before = p.medium.records();
            assert_eq!(p.fob(&write(0x50, 0x88, 0x1000), &mut io), Ok(Tape3410::IO_ERROR));
            let s = p.status();
            assert_eq!((s[3], s[8], s[9]), (Tape3410::UNIT_CHECK, Tape3410::COMMAND_REJECT, Tape3410::FILE_PROTECTED));
            assert!(!p.takes(Tape3410::WRITE) && p.takes(Tape3410::SENSE));
            assert_eq!(p.medium.records(), before, "the reel as it was");
        }
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms).unwrap();
        let _ = std::fs::remove_file(&path);
    }

    /// The write recovery's backspace, erase gap and rewrite: the erase leaves nothing from the
    /// position on, the rewrite lands where the failed block was, and the reel reads back as if
    /// the first write had worked.  Without its write ring an erase gap is rejected, file
    /// protected, as a write is; with no reel the drive is not ready.
    #[test]
    fn erase_gap_clears_ahead_of_a_rewrite() {
        let path = std::env::temp_dir().join(format!("solstice-3410-erg-{}.tap", std::process::id()));
        std::fs::write(&path, b"").unwrap();
        let mut t = Tape3410::default();
        t.medium.mount(Some(&path)).unwrap();
        let mut io = MemIo(vec![0; 0x4000]);
        let write = FobData { control: 0x88, address: VirtualAddress::new(0x1000), ..fob(Tape3410::WRITE, [0, 1, 0, 0x50, 0, 0]) };
        for fill in [0xA1u8, 0xB2, 0xC3] {
            io.0[0x1000..0x1050].fill(fill);
            assert_eq!(t.fob(&write, &mut io), Ok(Bstat::COMPLETE));
        }
        assert_eq!(t.fob(&fob(Tape3410::WRITE_MARK, [0, 2, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        // the third block failed: from just past it, back over it, erase, write it again
        t.medium.rewind().unwrap();
        t.medium.space(3, false).unwrap();
        assert_eq!(t.fob(&fob(Tape3410::BACKSPACE_BLOCK, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3410::ERASE_GAP, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((t.medium.position(), t.medium.records()), (2, 2), "the failed block and what followed are gone");
        io.0[0x1000..0x1050].fill(0xC4);
        assert_eq!(t.fob(&write, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3410::WRITE_MARK, [0, 2, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3410::REWIND, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        for want in [0xA1u8, 0xB2, 0xC4] {
            io.0[0x1000..0x1050].fill(0);
            assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Bstat::COMPLETE));
            assert!(io.0[0x1000..0x1050].iter().all(|&b| b == want), "block {want:02X}");
        }
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Tape3410::UNIT_EXCEPTION));
        assert_eq!(t.status()[1], Tape3410::TAPE_MARK);
        // no write ring: an I/O error with the unit check, the reel untouched
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms.clone()).unwrap();
        if std::fs::OpenOptions::new().write(true).open(&path).is_err() {
            let mut p = Tape3410::default();
            p.medium.mount(Some(&path)).unwrap();
            p.medium.space(1, false).unwrap();
            assert_eq!(p.fob(&fob(Tape3410::ERASE_GAP, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Tape3410::IO_ERROR));
            assert_eq!((p.status()[8], p.status()[9]), (Tape3410::COMMAND_REJECT, Tape3410::FILE_PROTECTED));
            assert_eq!(p.medium.records(), 5, "the reel as it was");
        }
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms).unwrap();
        // no reel: not ready
        let mut e = Tape3410::default();
        assert_eq!(e.fob(&fob(Tape3410::ERASE_GAP, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Tape3410::NOT_READY));
        assert_eq!(e.status()[1], Tape3410::DRIVE_NOT_READY);
        let _ = std::fs::remove_file(&path);
    }

    /// Loop write-to-read, the IOM's last test after a data check outlasts its retries: it
    /// completes, the electronics good, moves no tape and leaves storage alone, so the IOM blames
    /// the tape; with no reel the drive is not ready.
    #[test]
    fn loop_write_to_read_completes_and_moves_nothing() {
        let path = reel("lwr", &[80, 80, 0, 0]);
        let mut t = Tape3410::default();
        t.medium.mount(Some(&path)).unwrap();
        t.medium.space(1, false).unwrap();
        let mut io = MemIo(vec![0x5A; 0x2000]);
        let lwr = FobData { control: 0x88, address: VirtualAddress::new(0x1000), ..fob(Tape3410::LOOP_WRITE_TO_READ, [0, 1, 0, 0x50, 0, 0]) };
        let before = io.0.clone();
        assert_eq!(t.fob(&lwr, &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((t.medium.position(), t.medium.records()), (1, 4), "no tape motion, nothing written");
        assert!(io.0 == before, "storage as it was");
        assert!(t.takes(Tape3410::WRITE), "nothing owed");
        let mut e = Tape3410::default();
        assert_eq!(e.fob(&lwr, &mut io), Ok(Tape3410::NOT_READY));
        assert_eq!(e.status()[1], Tape3410::DRIVE_NOT_READY);
        let _ = std::fs::remove_file(&path);
    }

    /// Rewind owes device end; rewind and unload rewinds and keeps the reel, twice over as
    /// CPF's install issues it; an empty drive senses not ready, a command to it ends not ready,
    /// and a reel mounted after it works.
    #[test]
    fn rewind_owes_device_end_and_unload_keeps_the_reel() {
        let path = reel("rewind", &[80, 0, 0]);
        let mut t = Tape3410::default();
        t.medium.mount(Some(&path)).unwrap();
        let mut io = MemIo(vec![0; 0x2000]);
        assert_eq!(t.fob(&read(1, 0x50), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&fob(Tape3410::REWIND, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((t.attention.take(), t.medium.position()), (Some(Tape3410::DEVICE_END), 0));
        for _ in 0..2 {
            assert_eq!(t.fob(&fob(Tape3410::REWIND_UNLOAD, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
            assert_eq!(t.attention.take(), Some(Tape3410::DEVICE_END));
        }
        assert!(t.medium.media_present());
        assert_eq!(t.fob(&sense(), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[0x40 + Tape3410::UNIT_STATE], Tape3410::READY | Tape3410::NOT_FILE_PROTECTED);
        // the operator unloads it
        t.medium.mount(None).unwrap();
        assert_eq!(t.fob(&sense(), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(io.0[0x40 + Tape3410::UNIT_STATE], 0);
        // a command to the empty drive: not ready, the cause in status byte 1 (E014 0013 to the
        // IOM: not at load point), owed its sense
        assert_eq!(t.fob(&fob(Tape3410::REWIND, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Tape3410::NOT_READY));
        assert!(!t.takes(Tape3410::REWIND) && t.takes(Tape3410::SENSE));
        assert_eq!(t.fob(&sense(), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((io.0[0x41], io.0[0x40 + Tape3410::UNIT_STATE]), (Tape3410::DRIVE_NOT_READY, 0));
        assert!(t.takes(Tape3410::REWIND));
        // the operator mounts the reel again: the drive answers as before
        t.medium.mount(Some(&path)).unwrap();
        assert_eq!(t.fob(&fob(Tape3410::REWIND, [0, 1, 0, 0, 0, 0]), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!(t.fob(&sense(), &mut io), Ok(Bstat::COMPLETE));
        assert_eq!((io.0[0x41], io.0[0x40 + Tape3410::UNIT_STATE]), (0, Tape3410::READY | Tape3410::NOT_FILE_PROTECTED));
        let _ = std::fs::remove_file(&path);
    }
}
