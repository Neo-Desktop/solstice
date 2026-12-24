//! The storage controller: one CCIOA command block in, one call on a device
//! trait, the answer back through the guest's DATA-IN buffers.
//!
//! **The opcode collision is resolved per connection.**  `0x0200` Report Status
//! and `0x1001` Read exist for BOTH units with different record formats.  The
//! open block's service selector names a SERVICE, not a unit (a type-B IPL opens
//! its DISK connection with `0x0008/0x0000`, the selector a D IPL uses for the
//! optical), so each IPCF connection is bound to its unit at its FIRST
//! UNIT-SPECIFIC COMMAND, and a shared code arriving first on an unbound
//! connection falls back to the selector (`0x0004` disk, `0x0008` optical) and is
//! reported as an inference.
//!
//! **What this controller will not do.**  A command it cannot decode returns
//! [`Outcome::Halt`] with the code and the block bytes, and so does a field whose
//! meaning is not decoded arriving with a value no known builder produces (a
//! `0x0780` with a non-zero flags word, a `0x5a00` load, a skip-mask byte
//! that is neither `0x00` nor `0xff`).  Buffers that cannot hold an answer are a
//! fact about the request, not a mystery: those [`Outcome::Decline`].

use solstice_bus::ioa::{Command, Ioa, Outcome, Reply};
use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::rrcb::DataIn;
use solstice_devices::traits::{
    DiskUnit, OpticalUnit, Sectors, SpaceStop, TapeRead, TapeUnit, UnitKind, STATUS_LEN,
};

use crate::declarations::{
    dasd_parms_record, optical_not_ready_reply, optical_parms_record, query_record, DASDPARMS_LEN,
    optical_inquiry_record, tape_exception_reply, tape_parms_record, tape_status_record, TapeDensity,
    DASD_INIT_HOLD_STEPS, OPTICAL_PARMS_LEN, QUERY_LEN, STATUS_OPTICAL_NOT_READY, STATUS_STORAGE_CLEAN,
    STATUS_TAPE_EXCEPTION, TAPE_EXC_END_OF_DATA, TAPE_EXC_LONG_BLOCK, TAPE_EXC_NOT_READY,
    TAPE_EXC_SHORT_BLOCK, TAPE_EXC_TAPE_MARK, TAPE_EXC_WRITE_PROTECTED,
};

/// The CCIOA commands this controller answers, by name.
pub mod code {
    // ---- 6607 disk
    pub const READ_DASD_PARMS: u16 = 0x1100;
    pub const CONTINUE: u16 = 0x0300;
    /// Read Sectors with the `0x80` per-caller modifier.
    pub const READ_SECTORS_MOD: u16 = 0x1081;
    /// Read Sectors with no modifier — the SAME code as the optical read.
    pub const READ: u16 = 0x1001;
    pub const WRITE_SECTORS: u16 = 0x2001;
    pub const WRITE_VERIFY: u16 = 0x2003;
    pub const WRITE_VERIFY_MOD: u16 = 0x2083;
    /// Report Status — the SAME code for both units, different records.
    pub const REPORT_STATUS: u16 = 0x0200;
    pub const WRITE_PATTERN: u16 = 0x2101;
    pub const WRITE_PATTERN_WHOLE: u16 = 0x2103;
    pub const WRITE_PATTERN_MOD: u16 = 0x2181;
    pub const WRITE_PATTERN_WHOLE_MOD: u16 = 0x2183;
    pub const FORMAT: u16 = 0x0500;
    /// Format with the `0x20` modifier: the CISC system's form (V1R1 formatting a
    /// second unit to add it to the ASP).  Its block has Format's 15-byte shape,
    /// `000f 0520 00000000 00000000 0301 a0`; what `0x20` asks of the unit is not
    /// decoded, and it is answered as a Format.
    pub const FORMAT_MOD_20: u16 = 0x0520;
    pub const INITIALIZE: u16 = 0x0f00;
    pub const QUERY_CMD_STATUS: u16 = 0x7700;
    pub const SKIP_WRITE: u16 = 0x2401;
    pub const SKIP_WRITE_MOD: u16 = 0x2481;
    /// Verify (`0x1201`, `0x1281` with the read's `0x80` modifier): the read family's
    /// `0x12`, a read without data transfer.  Its one sender writes a pattern over the whole
    /// unit first, then sends it with the whole unit's count and no buffer that could hold the
    /// data, so it is probably a check that the range reads, moving nothing.
    pub const VERIFY: u16 = 0x1201;
    pub const VERIFY_MOD: u16 = 0x1281;
    pub const SKIP_READ: u16 = 0x1401;
    pub const SKIP_READ_MOD: u16 = 0x1481;
    pub const REASSIGN: u16 = 0x0780;

    // ---- 6320 optical
    pub const READ_OPTICAL_PARMS: u16 = 0x5c00;
    /// Set Optical Parameters — the date form.
    pub const SET_OPTICAL_PARMS_DATE: u16 = 0x5b04;
    /// Set Optical Parameters — the `(int, int)` form a volume prepare issues.
    pub const SET_OPTICAL_PARMS_FLAGS: u16 = 0x5b00;
    pub const LOCK_UNLOCK: u16 = 0x5a00;
    /// Pass-through: the block carries a SCSI command descriptor block for the drive
    /// itself.  The command byte is the HIGH byte and the low byte its modifier, as on
    /// the tape, so the family is matched on the high byte.
    pub const PASS_THROUGH: u8 = 0x39;

    // ---- tape (6380 family, 63A0 controller).  The command byte is the HIGH byte
    // and the low byte is the command's MODIFIER (the guest puts the command at
    // block+2 and the modifier at block+3), so a family is matched on
    // the high byte: `0x3200` is Rewind, `0x3208` Rewind-and-Unload.
    /// Reserve (`0x0100`) / Release (`0x0101`).
    pub const TAPE_RESERVE: u8 = 0x01;
    /// Read Tape Parameters: DATA-IN of `0x12` bytes.
    pub const TAPE_READ_PARMS: u8 = 0x0a;
    /// Set Tape Parameters: a `0x1d`-byte block.
    pub const TAPE_SET_PARMS: u8 = 0x0c;
    /// Write Buffer: flush the drive's write buffer to the medium.  No data, no
    /// reply.  A write-through unit has nothing buffered, so it completes.
    pub const TAPE_WRITE_BUFFER: u8 = 0x06;
    /// Read block(s) — the same `0x10` as the disk's and optical's read.
    pub const TAPE_READ: u8 = 0x10;
    pub const TAPE_READ_BUFFER: u8 = 0x16;
    /// Write block(s) — the same `0x20` as the disk's write.
    pub const TAPE_WRITE: u8 = 0x20;
    /// Space: modifier `0` blocks forward, `8` blocks backward, `1` files forward,
    /// `9` files backward, `3` to end of data; the count at `+0x04`.
    pub const TAPE_SPACE: u8 = 0x31;
    /// Rewind; modifier `8` = rewind and unload.
    pub const TAPE_REWIND: u8 = 0x32;
    pub const TAPE_ERASE: u8 = 0x34;
    /// Write tape mark(s); the count at `+0x04`.
    pub const TAPE_WRITE_MARK: u8 = 0x35;
    pub const TAPE_READ_POSITION: u8 = 0x37;
    pub const TAPE_LOAD_DISPLAY: u8 = 0x38;
    pub const TAPE_NOP: u8 = 0xfd;
}

/// Space modifier bits (`block+0x03`).
pub const SPACE_BACKWARD: u8 = 0x08;
pub const SPACE_FILES: u8 = 0x01;
pub const SPACE_TO_END_OF_DATA: u8 = 0x03;
/// Rewind modifier: unload the cartridge.
pub const REWIND_UNLOAD: u8 = 0x08;
/// Write modifier: the IOP compresses the block before it goes to the tape (SNA string control
/// bytes, [`solstice_formats::sna::compress`]); the reader expands it itself (CVTSC).
pub const WRITE_COMPRESS_IN_IOP: u8 = 0x40;
/// Write modifier: the device compacts the block (transparent to the reader).
pub const WRITE_COMPACT_IN_DEVICE: u8 = 0x08;
/// Read modifier: the IOP expands a block it compressed on the write ([`WRITE_COMPRESS_IN_IOP`]).
/// The medium carries no mark of a compressed block: the reader asks for the expansion of the
/// blocks it knows were written compressed.
pub const READ_EXPAND_IN_IOP: u8 = 0x40;
/// The longest record a compressed read takes off the tape (a block's SNA form can be longer
/// than the block by one control byte in 63).
const COMPRESSED_RECORD_MAX: usize = 0x2_0000;

/// Offsets inside the request block.
pub mod block {
    /// u32 sector/block count.
    pub const COUNT: usize = 0x04;
    /// u32 start sector / LBA.
    pub const START: usize = 0x08;
    /// `0x2101`: the pattern byte (the block is 13 bytes).
    pub const PATTERN_BYTE: usize = 0x0c;
    /// `0x2401`/`0x1401`: one mask byte per PAGE, `0x0c + n` long.
    pub const SKIP_MASK: usize = 0x0c;
    /// `0x0780`: the flags word; not decoded, always 0.
    pub const REASSIGN_FLAGS: usize = 0x04;
    /// `0x0780`: the sector to reassign.
    pub const REASSIGN_SECTOR: usize = 0x08;
    /// `0x5a00`: the flags byte — bit `0x04` = lock, `0x01`/`0x02` = LoadUnload.
    pub const LOCK_FLAGS: usize = 0x03;
    /// `0x39`: u32, the most bytes the drive's answer may put in the DATA-IN.
    pub const PASS_DATA_IN_LIMIT: usize = 0x04;
    /// `0x39`: u32, zero; another value is not decoded.
    pub const PASS_RESERVED: usize = 0x08;
    /// `0x39`: u32, the form of what follows ([`super::PASS_FORM`]).
    pub const PASS_FORM: usize = 0x10;
    /// `0x39`: the command descriptor block, to the block's end (its length at `+0x00`).
    pub const PASS_CDB: usize = 0x14;
}

/// `0x39`'s modifier (`block+0x03`) on every pass-through; another is not decoded.
pub const PASS_MODIFIER: u8 = 0x04;
/// `0x39`'s form word (`block+0x10`): a command descriptor block follows at `+0x14`.
/// The only form decoded; its bytes' separate meanings are not.
pub const PASS_FORM: u32 = 0x0101_0000;

/// The SCSI commands a pass-through carries that the drive answers (SCSI Primary
/// Commands, SPC).
pub mod scsi {
    /// INQUIRY, a 6-byte command descriptor block.
    pub const INQUIRY: u8 = 0x12;
    pub const INQUIRY_CDB_LEN: usize = 6;
    /// INQUIRY byte 1: EVPD, a vital product data page is asked for.
    pub const INQUIRY_EVPD: u8 = 0x01;
    /// INQUIRY byte 2: the page code.
    pub const INQUIRY_PAGE: usize = 2;
    /// INQUIRY bytes 3 and 4: the allocation length, big-endian (SPC-3 and later).
    pub const INQUIRY_ALLOCATION: usize = 3;
}

/// `0x5a00` flag bits.
pub const LOCK_BIT: u8 = 0x04;
pub const LOAD_UNLOAD_BITS: u8 = 0x03;
/// The LoadUnload value that ejects: an install that is done with a volume sends `0x5a02`.
/// The reading follows SCSI's START STOP UNIT, whose LoEj bit without Start ejects (SBC).
pub const UNLOAD: u8 = 0x02;
/// The LoadUnload value that loads: the tray goes back in with the disc on it.  An Advanced
/// System/36 IPL from the optical unit sends `0x5a01` after its own `0x5a02`; `0x03`, LoEj
/// with Start, loads by the same reading (SBC) and is taken alike.
pub const LOAD: u8 = 0x01;

/// A disc change the guest commanded, told once to the host ([`StorageIoa::take_guest_media`]):
/// the operator's record of what the drive holds follows it, and the IOP reports it to the
/// guest as it reports an operator's change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestMedia {
    /// `0x5a02`: the drive is empty, its disc on the open tray.
    Ejected,
    /// `0x5a01`: the tray went in with this disc.
    Loaded(std::path::PathBuf),
}

/// `page × 8 = first sector`; the skip mask is one byte per page.  Cross-checked
/// against the geometry at use: it is `PAGE_BYTES / data bytes per sector`.
pub const SECTORS_PER_PAGE: usize = 8;
/// The 4 KiB page the skip mask counts in.
pub const PAGE_BYTES: usize = 4096;
/// The only two skip-mask byte values any builder produces: a selected page is
/// `0xff`, everything else is left `0x00`.
pub const MASK_IN: u8 = 0xff;
pub const MASK_OUT: u8 = 0x00;

/// A `0x0f00` Initialize whose op-end is being held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Initialize {
    pub issued: u64,
    pub due: u64,
}

impl Initialize {
    /// `entry+0x03`, the percentage the poller paints; the consumer reads it
    /// only in state 2, and DST's own bar never shows 100 before the end.
    pub fn percent(&self, step: u64) -> u8 {
        let span = self.due.saturating_sub(self.issued).max(1);
        let done = step.saturating_sub(self.issued).min(span);
        (done * 100 / span).min(99) as u8
    }
    pub fn over(&self, step: u64) -> bool {
        step >= self.due
    }
}

/// The storage IOA: the disk and optical units of one IOP, and the decode from
/// a command block to a call on one of them.
#[derive(Default)]
pub struct StorageIoa {
    /// Which unit each IPCF connection carries, BOUND AT ITS FIRST UNIT-SPECIFIC
    /// COMMAND.  On a type-B IPL the DISK's connection opens with service
    /// `0x0008/0x0000` — the selector a D IPL uses for the optical — and its first
    /// command is `0x1100` Read DASD Parameters: the open block's `+0x08` halfword
    /// names a SERVICE, not a unit.  Keyed by connection id, which the bus assigns
    /// ascending and never reuses; the value is the unit's kind and its index
    /// among that kind (`load_source_disk` the load-source disk's).
    bindings: std::collections::HashMap<u32, (UnitKind, usize)>,
    /// Bytes and operations served per unit kind, for the front panel's
    /// activity meters.  A controller knows what it served; nothing else has to
    /// guess.
    pub disk_bytes: u64,
    pub disk_ops: u64,
    /// The operations served per disk unit, by its index (attachment order): the front
    /// panel's lamp for each unit.  Not part of the state: a lamp needs only to see it move.
    pub disk_unit_ops: Vec<u64>,
    /// The 512-byte blocks a disk unit keeps for its microcode load, answered at the
    /// `0x1100` record's `+0x0C` (a word).  OS/400 V1's stand-alone install refuses
    /// a unit whose load is larger than this (SRC B6xx6160); later releases do not read the
    /// field.  `None` leaves the record's filler.  A declaration, not state.
    pub microcode_area_blocks: Option<u32>,
    pub optical_bytes: u64,
    pub optical_ops: u64,
    pub tape_bytes: u64,
    pub tape_ops: u64,
    /// Sectors actually COMMITTED by a write, skip-write or pattern.  Counted
    /// where the unit accepted them, not where the command arrived.
    pub written_sectors: u64,
    disks: Vec<Box<dyn DiskUnit>>,
    opticals: Vec<Box<dyn OpticalUnit>>,
    tapes: Vec<Box<dyn TapeUnit>>,
    /// The `0x0f00` Initialize held per disk unit, by its index: each unit's
    /// `0x7700` progress record is its own.
    inits: std::collections::HashMap<usize, Initialize>,
    reassigned: Vec<u64>,
    /// Command blocks we answered whose FIELDS are not decoded — the two Set
    /// Optical Parameters forms.  Reported, never silently forgotten.
    unexplained: Vec<String>,
    /// `0x5a00`'s media lock.  Nothing reads it back on the wire (the guest only
    /// clears its own device flag); it is kept so the state is somewhere true
    /// rather than nowhere.
    locked: bool,
    /// The guest ejected or loaded the disc (`0x5a02`, `0x5a01`) and the host has not yet
    /// been told: what the operator's drive holds is the system's to keep, and it learns of
    /// the change from [`StorageIoa::take_guest_media`].
    guest_media: Option<GuestMedia>,
    /// The disc on each optical unit's open tray, by attachment order: the one the guest's
    /// eject carried out, which its load carries back in.  An operator's change empties the
    /// tray (the operator took the disc or put another in).
    trays: Vec<Option<std::path::PathBuf>>,
    /// The unit whose Resource Scan Table entry carries the load-source flag,
    /// when it is one of this controller's.  The load source is the first unit
    /// a D IPL opens on the `0x0008` service and speaks to with a shared code
    /// (`0x0200` Report Status); with more than one unit free that is the fact
    /// the binding goes by, before the selector's precedent.
    load_source: Option<UnitKind>,
    /// The index (attachment order) of the load-source disk unit: the disk a
    /// connection that names no unit is for when more than one is attached.
    /// The declaration's, fixed at attach; 0 unless `with_load_source_disk`.
    load_source_disk: usize,
    /// The high halfword of each unit's Resource Scan Table key, as the open
    /// block's `+0x0e` names it, with the unit's kind and index: an open that
    /// carries a unit binds its connection there and then.
    unit_addresses: Vec<(u16, UnitKind, usize)>,
    /// What one skip-mask bit selects: a RISC controller's byte per page, or the
    /// CISC MFIOP's bit per sector (`with_sector_skip_mask`).
    skip_grain: SkipGrain,
    /// The tape units' write format, reported in Read Tape Parameters: the 6380's *QIC2GB
    /// unless the machine declares another type (`with_tape_density`).
    tape_density: TapeDensity,
}

/// The unit a skip mask counts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SkipGrain {
    /// One byte per 4 KiB page of 8 sectors, `0xff` or `0x00` (RISC).
    #[default]
    Page,
    /// One bit per sector, the high bit first; the count is the number of bits set
    /// (CISC MFIOP: V2R3 sends mask `0x90` with count 2; the bit order is probably so).
    Sector,
}

impl StorageIoa {
    pub fn new() -> StorageIoa {
        StorageIoa::default()
    }

    /// The skip mask counts one bit per sector (the CISC MFIOP's disk).
    pub fn with_sector_skip_mask(mut self) -> StorageIoa {
        self.skip_grain = SkipGrain::Sector;
        self
    }

    pub fn with_disk(mut self, unit: Box<dyn DiskUnit>) -> StorageIoa {
        self.disks.push(unit);
        self
    }

    /// A disk unit the open block names by `address` (its RST key's high
    /// halfword, `0x0101` for unit 1).  Disks are indexed in attachment
    /// order; `with_load_source_disk` names the load source's index.
    pub fn with_disk_at(mut self, address: u16, unit: Box<dyn DiskUnit>) -> StorageIoa {
        let ix = self.disks.len();
        self.disks.push(unit);
        if address != 0 {
            self.unit_addresses.push((address, UnitKind::Disk, ix));
        }
        self
    }

    pub fn with_optical(mut self, unit: Box<dyn OpticalUnit>) -> StorageIoa {
        self.opticals.push(unit);
        self
    }

    /// The 6320 a machine declares: the disc at `medium` in it when there is one; an EMPTY
    /// drive when the topology declares the drive and nothing is in it (Report Status byte 0
    /// bit `0x01`, media present, clear -- the one status bit the guest's get-parameters
    /// reads); and no unit at all when none is declared.
    pub fn with_declared_optical(
        self,
        medium: Option<&std::path::Path>,
        declared: bool,
    ) -> std::io::Result<StorageIoa> {
        Ok(match (medium, declared) {
            (Some(p), _) => self.with_optical(Box::new(solstice_devices::Optical6320::with_media(p)?)),
            (None, true) => self.with_optical(Box::new(solstice_devices::Optical6320::empty())),
            (None, false) => self,
        })
    }

    /// How many optical units are attached.
    pub fn optical_units(&self) -> usize {
        self.opticals.len()
    }

    /// The write format the tape units report (their declared type's, [`TapeDensity::of_type`]).
    pub fn with_tape_density(mut self, density: TapeDensity) -> StorageIoa {
        self.tape_density = density;
        self
    }

    pub fn with_tape(mut self, unit: Box<dyn TapeUnit>) -> StorageIoa {
        self.tapes.push(unit);
        self
    }

    /// The tape unit a machine declares: the cartridge at `medium` in it when there is
    /// one; an EMPTY drive (no cartridge: Report Status byte 0 bit `0x01` clear) when the
    /// topology declares the unit and nothing is in it; no unit at all when none is
    /// declared.
    pub fn with_declared_tape(
        self,
        medium: Option<&std::path::Path>,
        declared: bool,
    ) -> std::io::Result<StorageIoa> {
        Ok(match (medium, declared) {
            (Some(p), _) => self.with_tape(Box::new(solstice_devices::Tape6382::with_media(p)?)),
            (None, true) => self.with_tape(Box::new(solstice_devices::Tape6382::empty())),
            (None, false) => self,
        })
    }

    pub fn tape_units(&self) -> usize {
        self.tapes.len()
    }

    /// The unit addresses (Resource Scan Table key high halfwords) of the
    /// optical and tape units, in that order; 0 = not declared.  A disk unit
    /// names its own in `with_disk_at`.
    pub fn with_unit_addresses(mut self, optical: u16, tape: u16) -> StorageIoa {
        for (a, k) in [(optical, UnitKind::Optical), (tape, UnitKind::Tape)] {
            if a != 0 {
                self.unit_addresses.push((a, k, 0));
            }
        }
        self
    }

    /// The load-source disk unit: `index` in attachment order (the unit the
    /// declaration flags).  Without it the first attached disk is.
    pub fn with_load_source_disk(mut self, index: usize) -> StorageIoa {
        self.load_source_disk = index;
        self
    }

    /// Name the load-source unit's kind.
    pub fn with_load_source(mut self, kind: UnitKind) -> StorageIoa {
        self.load_source = Some(kind);
        self
    }

    /// The operator changed the cartridge: `None` unloads.  As with the optical,
    /// the unit pushes nothing at the guest; the IOP's Resource-Alter auto-send
    /// is what reports the change (`BusBridge::mount_tape`).
    pub fn mount_tape(&mut self, path: Option<&std::path::Path>) -> Result<(), String> {
        match self.tapes.len() {
            0 => Err("no tape unit is attached to this controller".into()),
            1 => self.tapes[0].mount(path).map_err(|e| e.to_string()),
            n => Err(format!("{n} tape units are attached and a cartridge change names none: not decoded")),
        }
    }

    /// What the tape unit holds, for the trace and the operator: its `describe()`.
    pub fn tape_state(&self) -> Option<String> {
        self.tapes.first().map(|t| t.describe())
    }

    /// Release every unit and with it every HOST file this controller holds:
    /// the DASD image and its lock file, the optical medium.  Returns one line
    /// per unit released, for the trace.
    ///
    /// The lock file beside a DASD image is released by `DasdImage`'s `Drop`, and
    /// an object owned by an embedding interpreter may never be dropped -- so a
    /// stop path calls this, and a clean stop does not leave the next boot of the
    /// same session finding its own disk locked by a pid that no longer exists.
    ///
    /// The COUNTERS stay: the end-of-run report is printed from them, and it is
    /// printed before this is called.  A command arriving after a detach finds
    /// no unit and halts (`unit_for`: "no such unit is attached") -- releasing
    /// the DASD image must not quietly turn the controller into a stub.
    pub fn detach_devices(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        for d in self.disks.drain(..) {
            out.push(format!("disk unit released: {}", d.describe()));
        }
        for o in self.opticals.drain(..) {
            out.push(format!("optical unit released: {}", o.describe()));
        }
        for t in self.tapes.drain(..) {
            out.push(format!("tape unit released: {}", t.describe()));
        }
        out
    }

    /// The operator changed the disc: `None` ejects.  A real drive does not
    /// interrupt on a media change and neither does this; the operating system
    /// finds out at its next `0x0200` Report Status (and from the IOP's
    /// Resource-Alter auto-send).  An OS/400 install's volume swap is the first
    /// thing that needs it.
    pub fn mount_optical(&mut self, path: Option<&std::path::Path>) -> Result<(), String> {
        match self.opticals.len() {
            0 => Err("no optical unit is attached to this controller".into()),
            1 => {
                self.trays.clear();
                self.opticals[0].mount(path).map_err(|e| e.to_string())
            }
            n => Err(format!("{n} optical units are attached and a media change names none: not decoded")),
        }
    }

    /// The disc change the guest commanded since the last call, if any: the system's record
    /// of what the drive holds follows the drive, and the change is reported to the guest.
    pub fn take_guest_media(&mut self) -> Option<GuestMedia> {
        self.guest_media.take()
    }

    /// The disc on optical unit `ix`'s open tray.
    pub fn tray(&self, ix: usize) -> Option<&std::path::Path> {
        self.trays.get(ix).and_then(|t| t.as_deref())
    }

    fn tray_mut(&mut self, ix: usize) -> &mut Option<std::path::PathBuf> {
        if self.trays.len() <= ix {
            self.trays.resize(ix + 1, None);
        }
        &mut self.trays[ix]
    }

    /// What each disk unit says it last did with a write: the image it wrote, or
    /// the in-memory store, one line per unit in attachment order.  The one
    /// thing that distinguishes "committed" from "committed WHERE".
    pub fn disk_sink(&self) -> String {
        if self.disks.is_empty() {
            return "no disk".into();
        }
        self.disks.iter().map(|d| d.describe()).collect::<Vec<_>>().join("\n")
    }

    /// Sectors a `0x0780` asked us to reassign.  A sector-keyed store has
    /// nothing to relocate, so the request is ledgered and the bytes kept.
    pub fn reassigned(&self) -> &[u64] {
        &self.reassigned
    }

    /// Blocks answered without their fields being decoded.
    pub fn unexplained(&self) -> &[String] {
        &self.unexplained
    }

    pub fn locked(&self) -> bool {
        self.locked
    }

    /// The Initialize disk unit `disk` (its index in attachment order) holds, if any.
    pub fn initialize_in_flight(&self, disk: usize) -> Option<Initialize> {
        self.inits.get(&disk).copied()
    }

    /// Which unit of `kind` a connection that NAMED NONE at its open addresses.
    /// No field of a storage request names a unit, so the one attached unit is
    /// it; with several disks the load source (`load_source_disk`) is, and the inference
    /// comes back as the note `unit_for` ledgers (once, with its own); several
    /// opticals or tapes halt rather than guess.  `unit_for`'s declared check
    /// runs first, so `kind` has at least one unit here.
    fn fallback_index(&self, kind: UnitKind) -> Result<(usize, Option<String>), String> {
        let n = match kind {
            UnitKind::Disk => self.disks.len(),
            UnitKind::Optical => self.opticals.len(),
            UnitKind::Tape => self.tapes.len(),
        };
        match (kind, n) {
            (_, 1) => Ok((0, None)),
            (UnitKind::Disk, n) if self.load_source_disk < n => {
                Ok((self.load_source_disk, Some(format!("with {n} disk units attached, the load-source disk"))))
            }
            (_, n) => Err(format!(
                "{n} {} units are attached and no field of the request names one: not decoded",
                kind_name(kind)
            )),
        }
    }

    // ------------------------------------------------------------- the tape

    /// The 6380-family commands.  The block is `LLLL CCMM PPPPPPPP 00000000`
    /// (the same on V4R4 and V4R5): the command byte at +2, its modifier at +3,
    /// one u32 parameter at +4.
    ///
    /// The answers follow the conventions the guest's tape driver expects (on
    /// V4R4): the clean status is 0; an operational condition — a short block, a tape mark,
    /// end of data, an empty drive, a write-protected cartridge — is status
    /// `0x02000000` with a 16-byte reply blob whose byte 0 is the condition and
    /// whose bytes 4..8 are the residual count.  What is not decoded halts with
    /// the bytes.
    fn tape_command(&mut self, ix: usize, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        let family = (cmd.code >> 8) as u8;
        let modifier = (cmd.code & 0xff) as u8;
        let parm = cmd.u32_at(block::COUNT).unwrap_or(0);
        let present = self.tapes[ix].media_present();
        let protected = self.tapes[ix].write_protected();
        match family {
            0x02 => {
                let st = tape_status_record(present, self.tapes[ix].at_bot(), protected);
                match short(data_in, st.len(), "the 0x0200 status bytes") {
                    Some(d) => d,
                    None => {
                        data_in.put(&st);
                        done()
                    }
                }
            }
            code::TAPE_RESERVE | code::TAPE_NOP => done(),
            // Write Buffer (flush): a write-through unit holds nothing buffered.
            // A flush of a write-protected cartridge still has nothing to write.
            code::TAPE_WRITE_BUFFER => done(),
            // The parameters travel IN the request block (0x1d bytes: the
            // guest's tape parameters at +0xc); nothing is read back and the guest
            // sends only densities it believes the drive writes.
            code::TAPE_SET_PARMS => done(),
            code::TAPE_READ_PARMS => {
                let rec = tape_parms_record(protected, self.tape_density);
                match short(data_in, rec.len(), "the 0x0a00 parameters record") {
                    Some(d) => d,
                    None => {
                        data_in.put(&rec);
                        done()
                    }
                }
            }
            _ if !present => exception(TAPE_EXC_NOT_READY.value(), 0),
            code::TAPE_REWIND => {
                let r = if modifier & REWIND_UNLOAD != 0 {
                    self.tapes[ix].unload()
                } else {
                    self.tapes[ix].rewind()
                };
                match r {
                    Ok(()) => {
                        self.tape_ops += 1;
                        done()
                    }
                    Err(e) => halt(cmd, &format!("the tape unit could not rewind: {e}")),
                }
            }
            code::TAPE_SPACE => {
                if modifier == SPACE_TO_END_OF_DATA {
                    return match self.tapes[ix].space_to_end_of_data() {
                        Ok(()) => {
                            self.tape_ops += 1;
                            done()
                        }
                        Err(e) => halt(cmd, &format!("the tape unit could not space to end of data: {e}")),
                    };
                }
                if modifier & !(SPACE_BACKWARD | SPACE_FILES) != 0 {
                    return halt(cmd, &format!("space modifier {modifier:#04x}: not decoded"));
                }
                let n = parm as i64 * if modifier & SPACE_BACKWARD != 0 { -1 } else { 1 };
                let files = modifier & SPACE_FILES != 0;
                self.tape_ops += 1;
                match self.tapes[ix].space(n, files) {
                    Ok(sp) => match sp.stop {
                        SpaceStop::Done => done(),
                        SpaceStop::MarkHit => exception(TAPE_EXC_TAPE_MARK.value(), parm - sp.spaced as u32),
                        SpaceStop::EndOfData => exception(TAPE_EXC_END_OF_DATA.value(), parm - sp.spaced as u32),
                        SpaceStop::BeginningOfTape => halt(
                            cmd,
                            "a backward space reached the beginning of tape: how the drive reports it is not decoded",
                        ),
                    },
                    Err(e) => halt(cmd, &format!("the tape unit could not space: {e}")),
                }
            }
            code::TAPE_WRITE_MARK | code::TAPE_ERASE if protected => exception(TAPE_EXC_WRITE_PROTECTED.value(), 0),
            code::TAPE_WRITE_MARK => {
                let n = parm.max(1);
                for _ in 0..n {
                    if let Err(e) = self.tapes[ix].write_mark() {
                        return halt(cmd, &format!("the tape unit could not write a mark: {e}"));
                    }
                }
                self.tape_ops += 1;
                done()
            }
            code::TAPE_ERASE => match self.tapes[ix].erase() {
                Ok(()) => {
                    self.tape_ops += 1;
                    done()
                }
                Err(e) => halt(cmd, &format!("the tape unit could not erase: {e}")),
            },
            // One command reads ONE block: `+4` is the byte count = the buffer
            // length.  The actual length comes back as the residual in the reply
            // blob of an incorrect-length exception, never in the data; the
            // driver's suppress modifier 0x04 turns that exception into rc 0.
            // Modifier 0x40: the record is a block the IOP compressed; the reader
            // gets it expanded, and the lengths are the expanded block's.
            code::TAPE_READ | code::TAPE_READ_BUFFER => {
                let want = parm as usize;
                if want == 0 {
                    return halt(cmd, "a zero-byte tape read: not decoded");
                }
                if let Some(d) = short(data_in, want, "the block asked for") {
                    return d;
                }
                self.tape_ops += 1;
                let read = if modifier & READ_EXPAND_IN_IOP != 0 {
                    match self.tapes[ix].read_forward(COMPRESSED_RECORD_MAX) {
                        Ok(TapeRead::Block { data, overlength: None }) => match solstice_formats::sna::expand(&data) {
                            Some(mut block) => {
                                let len = block.len();
                                block.truncate(want);
                                Ok(TapeRead::Block { data: block, overlength: (len > want).then_some(len) })
                            }
                            None => return halt(cmd, &format!("tape read modifier {modifier:#04x}: a {}-byte record does not expand as an SNA-compressed block", data.len())),
                        },
                        Ok(TapeRead::Block { overlength: Some(n), .. }) => return halt(cmd, &format!("tape read modifier {modifier:#04x}: a {n}-byte record is longer than a compressed block")),
                        other => other,
                    }
                } else {
                    self.tapes[ix].read_forward(want)
                };
                match read {
                    Ok(TapeRead::Block { data, overlength }) => {
                        let got = data.len();
                        data_in.put(&data);
                        self.tape_bytes += got as u64;
                        if overlength.is_some() {
                            exception(TAPE_EXC_LONG_BLOCK.value(), 0)
                        } else if got < want {
                            exception(TAPE_EXC_SHORT_BLOCK.value(), (want - got) as u32)
                        } else {
                            done()
                        }
                    }
                    Ok(TapeRead::Mark) => exception(TAPE_EXC_TAPE_MARK.value(), parm),
                    Ok(TapeRead::EndOfData) => exception(TAPE_EXC_END_OF_DATA.value(), parm),
                    Ok(TapeRead::NoMedia) => exception(TAPE_EXC_NOT_READY.value(), 0),
                    Ok(TapeRead::BeginningOfTape) => halt(cmd, "a forward read reported the beginning of tape: the device contract is broken"),
                    Err(e) => halt(cmd, &format!("the tape unit could not read: {e}")),
                }
            }
            // One command writes ONE block of `+4` bytes, the DATA-OUT.  The
            // modifier's 0x08 (compaction in the device) is transparent to a reader:
            // the block goes to the tape as it is.  0x40 is compression in the IOP:
            // OS/400 V2R1's save sets it on the blocks of a compressed object, and its
            // restore expands each such block itself with CVTSC (SNA string control
            // bytes, prime character X'40') or asks the IOP to (read modifier 0x40).
            code::TAPE_WRITE => {
                if protected {
                    return exception(TAPE_EXC_WRITE_PROTECTED.value(), 0);
                }
                let want = parm as usize;
                if want == 0 || cmd.data_out.len() != want {
                    return halt(
                        cmd,
                        &format!(
                            "tape write of {want:#x} byte(s) with {:#x} DATA-OUT byte(s): not the one-block shape",
                            cmd.data_out.len()
                        ),
                    );
                }
                if modifier & !(WRITE_COMPRESS_IN_IOP | WRITE_COMPACT_IN_DEVICE) != 0 {
                    return halt(cmd, &format!("tape write modifier {modifier:#04x}: not decoded"));
                }
                let compressed;
                let block = if modifier & WRITE_COMPRESS_IN_IOP != 0 {
                    compressed = solstice_formats::sna::compress(cmd.data_out);
                    &compressed[..]
                } else {
                    cmd.data_out
                };
                match self.tapes[ix].write_block(block) {
                    Ok(()) => {
                        self.tape_ops += 1;
                        self.tape_bytes += block.len() as u64;
                        done()
                    }
                    Err(e) => halt(cmd, &format!("the tape unit could not write: {e}")),
                }
            }
            code::TAPE_READ_POSITION => halt(cmd, "Read Tape Position: the 12-byte record is not decoded"),
            code::TAPE_LOAD_DISPLAY => halt(cmd, "Load Display: not decoded"),
            _ => halt(cmd, "not a decoded tape command"),
        }
    }

    // ------------------------------------------------------------- the disk

    fn disk_command(&mut self, ix: usize, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        match cmd.code {
            code::READ_DASD_PARMS => {
                let g = self.disks[ix].geometry();
                let mut rec = match dasd_parms_record(g) {
                    Ok(r) => r,
                    Err(e) => return halt(cmd, &format!("the unit's geometry is unanswerable: {e}")),
                };
                if let Some(blocks) = self.microcode_area_blocks {
                    rec[0x0C..0x10].copy_from_slice(&blocks.to_be_bytes());
                }
                match short(data_in, DASDPARMS_LEN, "the 0x1100 parameters record") {
                    Some(d) => d,
                    None => {
                        data_in.put(&rec);
                        done()
                    }
                }
            }
            // The reply IS the completion status: `lbz [req+0xec]` non-zero
            // takes the log leg, and nothing else is read.  What "continue" means
            // to a 6607 is named from its builder only.
            code::CONTINUE => done(),
            code::READ_SECTORS_MOD | code::READ => self.disk_read(ix, cmd, data_in),
            code::WRITE_SECTORS | code::WRITE_VERIFY | code::WRITE_VERIFY_MOD => {
                self.disk_write(ix, cmd)
            }
            code::REPORT_STATUS => {
                let st = self.disks[ix].status();
                match short(data_in, st.len(), "the 0x0200 status bytes") {
                    Some(d) => d,
                    None => {
                        data_in.put(&st);
                        done()
                    }
                }
            }
            code::WRITE_PATTERN
            | code::WRITE_PATTERN_WHOLE
            | code::WRITE_PATTERN_MOD
            | code::WRITE_PATTERN_WHOLE_MOD => self.disk_pattern(ix, cmd),
            // The block's three fields (`<word>`, `0301`, the trailing byte)
            // are not decoded, and none of them is read back: a Format is a
            // pattern 0 over the whole unit.
            code::FORMAT | code::FORMAT_MOD_20 => {
                let g = self.disks[ix].geometry();
                match self.disks[ix].write_pattern(0, g.sectors as usize, 0) {
                    Ok(()) => done(),
                    Err(e) => halt(cmd, &format!("the unit could not be formatted: {e}")),
                }
            }
            // An Initialize leaves the unit reading zeros, as a Format does: the
            // ensure clear that issues it reads sectors it wrote before it back
            // and requires them cleared.  The op-end is still held.
            code::INITIALIZE => {
                let g = self.disks[ix].geometry();
                if let Err(e) = self.disks[ix].write_pattern(0, g.sectors as usize, 0) {
                    return halt(cmd, &format!("the unit could not be initialized: {e}"));
                }
                let steps = DASD_INIT_HOLD_STEPS.value();
                self.inits.insert(ix, Initialize { issued: cmd.step, due: cmd.step + steps });
                Outcome::Defer { steps, status: STATUS_STORAGE_CLEAN.value() }
            }
            code::QUERY_CMD_STATUS => {
                let pct = self
                    .inits
                    .get(&ix)
                    .filter(|i| !i.over(cmd.step))
                    .map(|i| i.percent(cmd.step));
                match short(data_in, QUERY_LEN, "the 0x7700 progress record") {
                    Some(d) => d,
                    None => {
                        data_in.put(&query_record(pct));
                        done()
                    }
                }
            }
            code::VERIFY | code::VERIFY_MOD => self.disk_verify(ix, cmd),
            code::SKIP_WRITE | code::SKIP_WRITE_MOD => self.disk_skip_write(ix, cmd),
            code::SKIP_READ | code::SKIP_READ_MOD => self.disk_skip_read(ix, cmd, data_in),
            code::REASSIGN => {
                let flags = cmd.u32_at(block::REASSIGN_FLAGS).unwrap_or(0);
                let Some(sector) = cmd.u32_at(block::REASSIGN_SECTOR) else {
                    return halt(cmd, "the block is shorter than its sector word");
                };
                if flags != 0 {
                    return halt(
                        cmd,
                        &format!(
                            "0x0780 carries flags {flags:#010x}: the flags word is NOT decoded and \
                             the guest's Reassign sends it zero"
                        ),
                    );
                }
                self.reassigned.push(sector as u64);
                done()
            }
            _ => halt(cmd, "not a decoded DASD command"),
        }
    }

    /// A Verify: `+0x04` the count (0 = to the end of the unit, as a pattern write's), `+0x08`
    /// the start sector.  The range must lie on the unit; nothing is read back or moved.
    fn disk_verify(&mut self, ix: usize, cmd: &Command<'_>) -> Outcome {
        let Some((count, start)) = run_of(cmd) else {
            return halt(cmd, "the block is shorter than its count and start sector");
        };
        let sectors = self.disks[ix].geometry().sectors;
        let n = if count == 0 { sectors.saturating_sub(start) } else { count as u64 };
        if start.saturating_add(n) > sectors {
            return halt(cmd, &format!("a Verify of {n} sector(s) from {start} runs past the unit's {sectors} sectors"));
        }
        done()
    }

    fn disk_read(&mut self, ix: usize, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        let Some((count, start)) = run_of(cmd) else {
            return halt(cmd, "the block is shorter than its count and start sector");
        };
        if count == 0 {
            return halt(cmd, "a zero-sector read: no builder issues one and its meaning is not decoded");
        }
        let g = self.disks[ix].geometry();
        let need = count * g.sector_size;
        if let Some(d) = short(data_in, need, "the sectors asked for") {
            return d;
        }
        let s = match self.disks[ix].read(start, count) {
            Ok(s) => s,
            Err(e) => return halt(cmd, &format!("the unit could not read {count} sector(s) at {start}: {e}")),
        };
        if let Some(h) = sectors_wrong_size(&s, count, ix, cmd, g.header_bytes, g.data_bytes()) {
            return h;
        }
        if let Some(h) = put_two_lists(data_in, &s.headers, &s.data, cmd) {
            return h;
        }
        done()
    }

    fn disk_write(&mut self, ix: usize, cmd: &Command<'_>) -> Outcome {
        let Some((count, start)) = run_of(cmd) else {
            return halt(cmd, "the block is shorter than its count and start sector");
        };
        let g = self.disks[ix].geometry();
        let need = count * g.sector_size;
        if cmd.data_out.len() != need {
            return halt(
                cmd,
                &format!(
                    "the DATA-OUT is {:#x} bytes and {count} sector(s) need exactly {need:#x} \
                     (headers {:#x} then data {:#x})",
                    cmd.data_out.len(),
                    count * g.header_bytes,
                    count * g.data_bytes()
                ),
            );
        }
        let (headers, data) = cmd.data_out.split_at(count * g.header_bytes);
        let s = Sectors { headers: headers.to_vec(), data: data.to_vec() };
        match self.disks[ix].write(start, &s) {
            Ok(()) => {
                self.written_sectors += count as u64;
                done()
            }
            Err(e) => halt(cmd, &format!("the unit could not write {count} sector(s) at {start}: {e}")),
        }
    }

    fn disk_pattern(&mut self, ix: usize, cmd: &Command<'_>) -> Outcome {
        let Some((count, start)) = run_of(cmd) else {
            return halt(cmd, "the block is shorter than its count and start sector");
        };
        let Some(&byte) = cmd.block.get(block::PATTERN_BYTE) else {
            return halt(cmd, "the block is shorter than its pattern byte");
        };
        let g = self.disks[ix].geometry();
        if start >= g.sectors {
            return Outcome::Decline(format!(
                "a pattern write starting at sector {start} of a {}-sector unit",
                g.sectors
            ));
        }
        // count 0 = the whole unit from `start` (the guest's entire-device
        // pattern write); the unit spells that rule so both sides spell it the same way.
        let count = self.disks[ix].pattern_count(start, count as u64);
        if start + count as u64 > g.sectors {
            return Outcome::Decline(format!(
                "a pattern write of {count} sector(s) from {start} runs past the unit's {}",
                g.sectors
            ));
        }
        match self.disks[ix].write_pattern(start, count, byte) {
            Ok(()) => done(),
            Err(e) => halt(cmd, &format!("the unit could not write the pattern: {e}")),
        }
    }

    fn disk_skip_write(&mut self, ix: usize, cmd: &Command<'_>) -> Outcome {
        let g = self.disks[ix].geometry();
        if self.skip_grain == SkipGrain::Sector {
            let (start, offsets) = match sector_skip(cmd) {
                Ok(s) => s,
                Err(why) => return halt(cmd, &why),
            };
            let n = offsets.len();
            if cmd.data_out.len() != n * g.sector_size {
                return halt(
                    cmd,
                    &format!(
                        "the DATA-OUT is {:#x} bytes and the {n} selected sector(s) need exactly {:#x}",
                        cmd.data_out.len(),
                        n * g.sector_size
                    ),
                );
            }
            // Packed as on RISC: every selected sector's header, then every data part.
            let (headers, data) = cmd.data_out.split_at(n * g.header_bytes);
            for (k, off) in offsets.iter().enumerate() {
                let one = Sectors {
                    headers: headers[k * g.header_bytes..(k + 1) * g.header_bytes].to_vec(),
                    data: data[k * g.data_bytes()..(k + 1) * g.data_bytes()].to_vec(),
                };
                if let Err(e) = self.disks[ix].write(start + off, &one) {
                    return halt(cmd, &format!("the unit could not write sector {}: {e}", start + off));
                }
                self.written_sectors += 1;
            }
            return done();
        }
        let skip = match Skip::decode(cmd, g.data_bytes()) {
            Ok(s) => s,
            Err(why) => return halt(cmd, &why),
        };
        let need = skip.count * g.sector_size;
        if cmd.data_out.len() != need {
            return halt(
                cmd,
                &format!(
                    "the DATA-OUT is {:#x} bytes and the {} selected page(s) need exactly {need:#x}",
                    cmd.data_out.len(),
                    skip.selected()
                ),
            );
        }
        // The wire packs ONLY the selected pages, in mask order, and that is
        // exactly the shape `DiskUnit::write_skip_mask` takes: headers list
        // then data list, `count` whole sectors.  Nothing is unpacked here.
        let (headers, data) = cmd.data_out.split_at(skip.count * g.header_bytes);
        let packed = Sectors { headers: headers.to_vec(), data: data.to_vec() };
        match self.disks[ix].write_skip_mask(skip.start, &skip.mask, &packed) {
            Ok(()) => {
                self.written_sectors += skip.count as u64;
                done()
            }
            Err(e) => halt(cmd, &format!("the unit could not write the masked pages: {e}")),
        }
    }

    fn disk_skip_read(&mut self, ix: usize, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        let g = self.disks[ix].geometry();
        if self.skip_grain == SkipGrain::Sector {
            let (start, offsets) = match sector_skip(cmd) {
                Ok(s) => s,
                Err(why) => return halt(cmd, &why),
            };
            if let Some(d) = short(data_in, offsets.len() * g.sector_size, "the selected sectors") {
                return d;
            }
            let mut headers = Vec::with_capacity(offsets.len() * g.header_bytes);
            let mut data = Vec::with_capacity(offsets.len() * g.data_bytes());
            for off in &offsets {
                let at = start + off;
                let s = match self.disks[ix].read(at, 1) {
                    Ok(s) => s,
                    Err(e) => return halt(cmd, &format!("the unit could not read sector {at}: {e}")),
                };
                if let Some(h) = sectors_wrong_size(&s, 1, ix, cmd, g.header_bytes, g.data_bytes()) {
                    return h;
                }
                headers.extend_from_slice(&s.headers);
                data.extend_from_slice(&s.data);
            }
            if let Some(h) = put_two_lists(data_in, &headers, &data, cmd) {
                return h;
            }
            return done();
        }
        let skip = match Skip::decode(cmd, g.data_bytes()) {
            Ok(s) => s,
            Err(why) => return halt(cmd, &why),
        };
        let need = skip.count * g.sector_size;
        if let Some(d) = short(data_in, need, "the selected pages") {
            return d;
        }
        let mut headers = Vec::with_capacity(skip.count * g.header_bytes);
        let mut data = Vec::with_capacity(skip.count * g.data_bytes());
        for page in skip.pages() {
            let at = skip.start + (page * SECTORS_PER_PAGE) as u64;
            let s = match self.disks[ix].read(at, SECTORS_PER_PAGE) {
                Ok(s) => s,
                Err(e) => return halt(cmd, &format!("the unit could not read the page at {at}: {e}")),
            };
            if let Some(h) =
                sectors_wrong_size(&s, SECTORS_PER_PAGE, ix, cmd, g.header_bytes, g.data_bytes())
            {
                return h;
            }
            headers.extend_from_slice(&s.headers);
            data.extend_from_slice(&s.data);
        }
        if let Some(h) = put_two_lists(data_in, &headers, &data, cmd) {
            return h;
        }
        done()
    }

    // ---------------------------------------------------------- the optical

    fn optical_command(&mut self, ix: usize, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        // A disc the operator put in over another is still loading for a Report Status
        // (it shows the empty drive the change passed through) and in for anything else.
        // This is a rule about command order, not a model of the tray: the drive is empty
        // for exactly one command, whichever comes first.  It serves the two orders a
        // change is followed by: a guest that re-reads the volume after the IOP's Resource
        // Alter or an install's reply sends a Continue first and finds the disc at once; a
        // guest that polls sends Report Status first and sees bit `0x20` set, then clear on
        // the next poll.  A guest whose first command is neither gets the disc.  A tray
        // empty for a span of guest time would be the drive's own behaviour, but it would
        // refuse a disc to a reply typed straight after the change.
        if cmd.code != code::REPORT_STATUS {
            self.opticals[ix].finish_loading();
        }
        match cmd.code {
            code::REPORT_STATUS => {
                // refused before it is answered: a loading disc stays loading
                if let Some(d) = short(data_in, STATUS_LEN, "the 0x0200 status bytes") {
                    return d;
                }
                let st = self.opticals[ix].report_status();
                data_in.put(&st);
                done()
            }
            code::READ_OPTICAL_PARMS => {
                let g = self.opticals[ix].geometry();
                let rec = match optical_parms_record(g) {
                    Ok(r) => r,
                    Err(e) => return halt(cmd, &format!("the drive's geometry is unanswerable: {e}")),
                };
                // The record goes in the FIRST buffer; the second (0xfc2
                // bytes) is left as it is — nothing decoded reads it.
                let first = data_in.segment_lens().first().copied().unwrap_or(0);
                if first < OPTICAL_PARMS_LEN {
                    return Outcome::Decline(format!(
                        "the first DATA-IN buffer is {first:#x} bytes and the 0x5c00 record is \
                         {OPTICAL_PARMS_LEN:#x}"
                    ));
                }
                data_in.put(&rec);
                done()
            }
            code::READ => {
                let Some((count, lba)) = run_of(cmd) else {
                    return halt(cmd, "the block is shorter than its count and LBA");
                };
                if count == 0 {
                    return halt(cmd, "a zero-block read: not decoded");
                }
                let g = self.opticals[ix].geometry();
                if !g.media_present {
                    // Nothing is written to the DATA-IN: the unit is not ready and
                    // says so in the op-end.
                    return Outcome::CompleteWith {
                        status: STATUS_OPTICAL_NOT_READY.value(),
                        reply: Reply::Blob(optical_not_ready_reply()),
                    };
                }
                let need = count * g.block_size;
                if let Some(d) = short(data_in, need, "the blocks asked for") {
                    return d;
                }
                let bytes = match self.opticals[ix].read(lba, count) {
                    Ok(b) => b,
                    Err(e) => return halt(cmd, &format!("the drive could not read {count} block(s) at {lba}: {e}")),
                };
                if bytes.len() != need {
                    return halt(
                        cmd,
                        &format!(
                            "optical unit {ix} returned {:#x} bytes for {count} block(s) of \
                             {:#x}: the device contract is broken",
                            bytes.len(),
                            g.block_size
                        ),
                    );
                }
                data_in.put(&bytes);
                done()
            }
            // Both Set Optical Parameters blocks are effectively not decoded:
            // the date form's EBCDIC digits at +0xc and the flags form's single
            // byte have no known field table.  Nothing is read back — the reply
            // is the completion status alone — so the command is answered and
            // the block is kept for the report rather than being interpreted.
            code::SET_OPTICAL_PARMS_DATE | code::SET_OPTICAL_PARMS_FLAGS => {
                self.unexplained.push(format!(
                    "{:#06x} at step {}: block {} — fields not decoded",
                    cmd.code,
                    cmd.step,
                    hex(cmd.block)
                ));
                done()
            }
            // `0x5a00`'s flags byte is `block+0x03` — which is the LOW BYTE OF
            // THE COMMAND HALFWORD itself (`000c` length, `5a` command, then a
            // flags byte at +3).  So a lock arrives as command `0x5a04`, and the
            // family has to be matched on the high byte or a lock reads as an
            // unknown command.
            c if c & 0xff00 == code::LOCK_UNLOCK => {
                let flags = (c & 0xff) as u8;
                debug_assert_eq!(cmd.block.get(block::LOCK_FLAGS), Some(&flags));
                match flags & LOAD_UNLOAD_BITS {
                    0 => {}
                    // The drive empties at once, the disc on the open tray.  The IOP reports
                    // the change as it reports an operator's ([`GuestMedia`]): the system's
                    // eject waits for that Resource Alter, not for a status poll, and gives
                    // up after a dozen of its command-timer ticks.
                    UNLOAD if flags & LOCK_BIT == 0 => {
                        let disc = self.opticals[ix].medium();
                        if let Err(e) = self.opticals[ix].mount(None) {
                            return halt(cmd, &format!("the eject failed: {e}"));
                        }
                        if disc.is_some() {
                            *self.tray_mut(ix) = disc;
                        }
                        self.guest_media = Some(GuestMedia::Ejected);
                    }
                    UNLOAD => return halt(cmd, "0x5a00 asks for an eject and a lock together — no run has produced one"),
                    // The tray goes in.  With a disc on it the disc is in and ready at once
                    // (the guest commanded the load and reads next, so there is no change for
                    // a poll to see) and the change is reported; an empty tray, or a drive
                    // that holds its disc already, changes nothing.
                    _ => {
                        if let Some(disc) = self.tray_mut(ix).take() {
                            if let Err(e) = self.opticals[ix].mount(Some(&disc)) {
                                return halt(cmd, &format!("the load of {} failed: {e}", disc.display()));
                            }
                            self.opticals[ix].finish_loading();
                            self.guest_media = Some(GuestMedia::Loaded(disc));
                        }
                    }
                }
                self.locked = flags & LOCK_BIT != 0;
                done()
            }
            c if (c >> 8) as u8 == code::PASS_THROUGH => self.optical_pass_through(cmd, data_in),
            _ => halt(cmd, "not a decoded 6320 command"),
        }
    }

    /// `0x39` Pass-through: the drive answers the SCSI command at `+0x14` itself.  The standard
    /// INQUIRY is the one decoded, answered alike with or without a disc (SPC).
    fn optical_pass_through(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        let modifier = (cmd.code & 0xff) as u8;
        if modifier != PASS_MODIFIER {
            return halt(cmd, &format!("pass-through modifier {modifier:#04x}: not decoded"));
        }
        let (Some(limit), Some(reserved), Some(form)) = (
            cmd.u32_at(block::PASS_DATA_IN_LIMIT),
            cmd.u32_at(block::PASS_RESERVED),
            cmd.u32_at(block::PASS_FORM),
        ) else {
            return halt(cmd, "the block is shorter than the pass-through's header");
        };
        if reserved != 0 {
            return halt(cmd, &format!("the pass-through's +0x08 word is {reserved:#x}: not decoded"));
        }
        if form != PASS_FORM {
            return halt(cmd, &format!("pass-through form {form:#010x}: not decoded"));
        }
        let len = cmd.block_len().unwrap_or(0) as usize;
        if len > cmd.block.len() {
            return halt(cmd, &format!("the block's length {len:#x} exceeds the {:#x} bytes delivered", cmd.block.len()));
        }
        let cdb = match cmd.block.get(block::PASS_CDB..len) {
            Some(c) if !c.is_empty() => c,
            _ => return halt(cmd, &format!("no command descriptor block within the block's length {len:#x}")),
        };
        if !cmd.data_out.is_empty() {
            return halt(cmd, "a pass-through with DATA-OUT: not decoded");
        }
        match cdb[0] {
            scsi::INQUIRY => {
                if cdb.len() != scsi::INQUIRY_CDB_LEN {
                    return halt(cmd, &format!("an INQUIRY of {} bytes, not {}", cdb.len(), scsi::INQUIRY_CDB_LEN));
                }
                if cdb[1] & scsi::INQUIRY_EVPD != 0 || cdb[scsi::INQUIRY_PAGE] != 0 {
                    return halt(cmd, "an INQUIRY for a vital product data page: not decoded");
                }
                let a = scsi::INQUIRY_ALLOCATION;
                let allocation = u16::from_be_bytes([cdb[a], cdb[a + 1]]) as usize;
                let rec = optical_inquiry_record();
                let n = rec.len().min(allocation).min(limit as usize);
                if let Some(d) = short(data_in, n, "the INQUIRY data") {
                    return d;
                }
                data_in.put(&rec[..n]);
                done()
            }
            op => halt(cmd, &format!("SCSI operation code {op:#04x} in a pass-through: not decoded")),
        }
    }
}

impl StorageIoa {
    /// A snapshot was taken: every disk unit starts a new generation at its next write.
    pub fn snapshot_epoch(&mut self) {
        for d in &mut self.disks {
            d.snapshot_epoch();
        }
    }

    /// Each disk unit, in the order they were attached.
    pub fn for_each_disk(&mut self, f: &mut dyn FnMut(&mut dyn DiskUnit)) {
        for d in &mut self.disks {
            f(d.as_mut());
        }
    }
}

impl Ioa for StorageIoa {
    /// The controller's bindings, counters and held Initializes, then each unit's state in
    /// its place (disks, optical drives, tape units).
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        w.put(&self.bindings);
        w.put(&(self.disk_bytes, self.disk_ops, self.optical_bytes, self.optical_ops));
        w.put(&(self.tape_bytes, self.tape_ops, self.written_sectors));
        w.put(&self.inits);
        w.put(&self.reassigned);
        w.put(&self.unexplained);
        w.bool(self.locked);
        w.put(&self.load_source);
        w.put(&self.unit_addresses);
        w.count(self.disks.len());
        for d in &self.disks {
            d.save_state(w)?;
        }
        w.count(self.opticals.len());
        for o in &self.opticals {
            o.save_state(w)?;
        }
        w.count(self.tapes.len());
        for t in &self.tapes {
            t.save_state(w)?;
        }
        // last, so a state written before the trays were kept reads as every tray empty
        w.put(&self.trays);
        Ok(())
    }

    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.bindings = r.get()?;
        (self.disk_bytes, self.disk_ops, self.optical_bytes, self.optical_ops) = r.get()?;
        (self.tape_bytes, self.tape_ops, self.written_sectors) = r.get()?;
        self.inits = r.get()?;
        self.reassigned = r.get()?;
        self.unexplained = r.get()?;
        self.locked = r.bool()?;
        self.load_source = r.get()?;
        self.unit_addresses = r.get()?;
        let n = r.count()?;
        if n != self.disks.len() {
            return Err(r.error(&format!("{n} disk unit(s) in the state, {} here", self.disks.len())));
        }
        for d in &mut self.disks {
            d.load_state(r)?;
        }
        let n = r.count()?;
        if n != self.opticals.len() {
            return Err(r.error(&format!("{n} optical unit(s) in the state, {} here", self.opticals.len())));
        }
        for o in &mut self.opticals {
            o.load_state(r)?;
        }
        let n = r.count()?;
        if n != self.tapes.len() {
            return Err(r.error(&format!("{n} tape unit(s) in the state, {} here", self.tapes.len())));
        }
        for t in &mut self.tapes {
            t.load_state(r)?;
        }
        self.trays = if r.remaining() > 0 { r.get()? } else { Vec::new() };
        Ok(())
    }

    fn name(&self) -> String {
        format!(
            "storage IOA ({} disk unit(s), {} optical unit(s), {} tape unit(s))",
            self.disks.len(),
            self.opticals.len(),
            self.tapes.len()
        )
    }

    fn accepts(&self, selector: ServiceSelector) -> bool {
        selector == ServiceSelector::STORAGE_DISK
            || selector == ServiceSelector::STORAGE_DISK_SIOA
            || selector == ServiceSelector::STORAGE_OPTICAL
    }

    /// An open that names a unit (block `+0x0e` = the unit's key, high half)
    /// binds its connection to that unit now; one that names none (zero) is
    /// bound at its first command, by code, then by the load-source rule.
    fn connection_opened(&mut self, conn: u32, _selector: ServiceSelector, unit: Option<u16>) -> Option<String> {
        let u = unit.filter(|u| *u != 0)?;
        let (kind, ix) = self.unit_addresses.iter().find(|(a, _, _)| *a == u).map(|(_, k, i)| (*k, *i))?;
        let count = match kind {
            UnitKind::Disk => self.disks.len(),
            UnitKind::Optical => self.opticals.len(),
            UnitKind::Tape => self.tapes.len(),
        };
        if ix >= count {
            return None;
        }
        self.bindings.insert(conn, (kind, ix));
        // With one unit of its kind the note is the one it always was.
        let which = if count == 1 { format!("the {kind:?} unit") } else { format!("{kind:?} unit {ix}") };
        Some(format!("bound to {which} by the open's unit address {u:#06x}"))
    }

    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        // `0x0300` Continue is NOT unit-specific (below) and binds nothing.  On a
        // connection bound to an optical unit it is a command for that drive; on one not
        // yet bound but opened on the optical selector it may be, so it puts a loading
        // disc in too.  One opened on the disk's selector is never the drive's, and
        // leaves a loading disc for the next Report Status.
        if cmd.code == code::CONTINUE {
            match self.bindings.get(&cmd.conn) {
                Some(&(UnitKind::Optical, ix)) => self.opticals[ix].finish_loading(),
                Some(_) => {}
                None if cmd.selector == ServiceSelector::STORAGE_OPTICAL => {
                    self.opticals.iter_mut().for_each(|o| o.finish_loading())
                }
                None => {}
            }
            return Outcome::Complete { status: STATUS_STORAGE_CLEAN.value() };
        }
        let (unit, ix) = match self.unit_for(cmd) {
            Ok(u) => u,
            Err(why) => return halt(cmd, &why),
        };
        // `0x0300` Continue is NOT unit-specific: a D IPL issues three, TWO on
        // optical connections and one on the disk's, and the machine answers all
        // three the same way — status 0, nothing read back.
        let outcome = match unit {
            UnitKind::Disk => self.disk_command(ix, cmd, data_in),
            UnitKind::Optical => self.optical_command(ix, cmd, data_in),
            UnitKind::Tape => self.tape_command(ix, cmd, data_in),
        };
        // Count what this command moved, for the front panel (see the fields).
        // The block's `+0x04` is the sector/block count on every read, write and
        // skip-write the controller serves.  A command answered with a reply blob
        // (a read of an empty drive) moved nothing.
        let moved = match outcome {
            Outcome::CompleteWith { reply: Reply::Blob(_), .. } => 0,
            // A pass-through's `+0x04` is a byte limit, and it moves nothing off the disc.
            _ if unit == UnitKind::Optical && (cmd.code >> 8) as u8 == code::PASS_THROUGH => 0,
            // A Verify's `+0x04` is the range it checks; it moves nothing.
            _ if unit == UnitKind::Disk && matches!(cmd.code, code::VERIFY | code::VERIFY_MOD) => 0,
            _ => cmd.u32_at(0x04).unwrap_or(0) as u64,
        };
        if moved > 0 {
            match unit {
                UnitKind::Optical => {
                    self.optical_bytes += moved * 2048;
                    self.optical_ops += 1;
                }
                UnitKind::Disk => {
                    self.disk_bytes += moved * 520;
                    self.disk_ops += 1;
                    if self.disk_unit_ops.len() <= ix {
                        self.disk_unit_ops.resize(ix + 1, 0);
                    }
                    self.disk_unit_ops[ix] += 1;
                }
                // The tape's `+0x04` is a count of blocks, files or marks, not a
                // byte count: `tape_command` counts what it moved.
                UnitKind::Tape => {}
            }
        }
        outcome
    }

    fn connection_closed(&mut self, conn: u32) {
        self.bindings.remove(&conn);
    }
}

/// The codes only a 6320 issues.
const OPTICAL_ONLY: [u16; 4] = [
    code::READ_OPTICAL_PARMS,
    code::SET_OPTICAL_PARMS_DATE,
    code::SET_OPTICAL_PARMS_FLAGS,
    code::LOCK_UNLOCK,
];
/// The codes only a DASD unit issues.  `0x0200`, `0x1001` and `0x0300` are shared
/// and say nothing about the unit.
const DISK_ONLY: [u16; 20] = [
    code::READ_DASD_PARMS,
    code::READ_SECTORS_MOD,
    code::VERIFY,
    code::VERIFY_MOD,
    code::WRITE_SECTORS,
    code::WRITE_VERIFY,
    code::WRITE_VERIFY_MOD,
    code::WRITE_PATTERN,
    code::WRITE_PATTERN_WHOLE,
    code::WRITE_PATTERN_MOD,
    code::WRITE_PATTERN_WHOLE_MOD,
    code::FORMAT,
    code::FORMAT_MOD_20,
    code::INITIALIZE,
    code::QUERY_CMD_STATUS,
    code::SKIP_WRITE,
    code::SKIP_WRITE_MOD,
    code::SKIP_READ,
    code::SKIP_READ_MOD,
    code::REASSIGN,
];

/// The command bytes only a tape unit issues (the HIGH byte of the code; the
/// low byte is the builder's modifier).  `0x02` Report Status and `0x10` read
/// are shared with the other two units; `0x20` write with the disk.
const TAPE_ONLY: [u8; 11] = [
    code::TAPE_RESERVE,
    code::TAPE_READ_PARMS,
    code::TAPE_SET_PARMS,
    code::TAPE_READ_BUFFER,
    code::TAPE_SPACE,
    code::TAPE_REWIND,
    code::TAPE_ERASE,
    code::TAPE_WRITE_MARK,
    code::TAPE_READ_POSITION,
    code::TAPE_LOAD_DISPLAY,
    code::TAPE_NOP,
];

impl StorageIoa {
    /// Which unit `cmd` is for: the unit bound to its connection, else bind it
    /// now.  A shared code on an unbound connection while MORE than one unit is
    /// free falls back to the selector's D-mode precedent (`0x0004` disk,
    /// `0x0008` optical) and is reported as an inference.  A type-B IPL never
    /// reaches that arm (its disk binds at `0x1100`); the D IPL's own order does.
    /// The index within the kind is `fallback_index`'s: the only unit, or the
    /// load-source disk.
    fn unit_for(&mut self, cmd: &Command<'_>) -> Result<(UnitKind, usize), String> {
        if let Some(u) = self.bindings.get(&cmd.conn) {
            return Ok(*u);
        }
        let declared: Vec<UnitKind> = [
            (!self.disks.is_empty(), UnitKind::Disk),
            (!self.opticals.is_empty(), UnitKind::Optical),
            (!self.tapes.is_empty(), UnitKind::Tape),
        ]
        .iter()
        .filter(|(d, _)| *d)
        .map(|(_, u)| *u)
        .collect();
        // `how` is the kind's inference when neither the code nor the set of
        // free units named it, else None.
        let (unit, how) = if DISK_ONLY.contains(&cmd.code) {
            (UnitKind::Disk, None)
        } else if OPTICAL_ONLY.contains(&cmd.code) {
            (UnitKind::Optical, None)
        } else if TAPE_ONLY.contains(&((cmd.code >> 8) as u8)) {
            (UnitKind::Tape, None)
        } else {
            let bound: Vec<UnitKind> = self.bindings.values().map(|(k, _)| *k).collect();
            let free: Vec<UnitKind> = declared.iter().copied().filter(|u| !bound.contains(u)).collect();
            match free.as_slice() {
                [only] => (*only, None),
                // one declared unit: a second connection to it is not ambiguous (the
                // CISC MFIOP's tape controller after a volume change: VLIC opens a new tape
                // connection, unit address 0 = the F02 tape's, while the old one stays open)
                [] if declared.len() == 1 => (declared[0], None),
                [] => {
                    return Err(format!(
                        "shared command {:#06x} on connection {} and every declared unit ({declared:?}) is \
                         already bound to another connection: cannot tell which unit is asked",
                        cmd.code, cmd.conn
                    ))
                }
                _ => {
                    // The 0x0008 service carries the optical and (MEASURED on
                    // V4R4) the tape; the 0x0004 service the disk.  On that
                    // service the load-source unit, when it is still free, is
                    // the one a D IPL speaks to first.
                    let ls = self
                        .load_source
                        .filter(|k| *k != UnitKind::Disk && free.contains(k))
                        .filter(|_| cmd.selector == ServiceSelector::STORAGE_OPTICAL);
                    let u = if let Some(k) = ls {
                        k
                    } else if cmd.selector == ServiceSelector::STORAGE_OPTICAL {
                        if free.contains(&UnitKind::Optical) {
                            UnitKind::Optical
                        } else if free.contains(&UnitKind::Tape) {
                            UnitKind::Tape
                        } else {
                            UnitKind::Disk
                        }
                    } else {
                        UnitKind::Disk
                    };
                    let why = if ls.is_some() {
                        "the load-source unit (its RST entry carries the flag)"
                    } else {
                        "the selector's D-mode precedent"
                    };
                    (
                        u,
                        Some(format!(
                            "shared command {:#06x} on connection {} with {} units unbound: bound to {u:?} \
                             by {why} ({:#06x}/{:#06x})",
                            cmd.code, cmd.conn, free.len(), cmd.selector.service, cmd.selector.qualifier
                        )),
                    )
                }
            }
        };
        if !declared.contains(&unit) {
            return Err(format!(
                "{:#06x} on connection {} is a {unit:?} command and no such unit is attached",
                cmd.code, cmd.conn
            ));
        }
        let (ix, which) = self.fallback_index(unit)?;
        self.bindings.insert(cmd.conn, (unit, ix));
        // One ledger line per inferred binding: the kind's inference, the
        // index's, or both on one connection.
        let inferred: Vec<String> = [
            how,
            which.map(|w| format!("{:#06x} on connection {} whose open named no unit: {w}", cmd.code, cmd.conn)),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !inferred.is_empty() {
            self.unexplained.push(format!("step {}: {} -- an inference", cmd.step, inferred.join("; ")));
        }
        Ok((unit, ix))
    }
}

fn kind_name(kind: UnitKind) -> &'static str {
    match kind {
        UnitKind::Disk => "disk",
        UnitKind::Optical => "optical",
        UnitKind::Tape => "tape",
    }
}

// ------------------------------------------------------------- the skip mask

/// A decoded `0x2401`/`0x1401` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skip {
    /// `+0x04`: sector count = selected pages × 8.
    pub count: usize,
    /// `+0x08`: the first page of the masked range × 8.
    pub start: u64,
    /// `+0x0c..`: one byte per page.
    pub mask: Vec<u8>,
}

impl Skip {
    /// Decode the `0x0c + n` grammar.  Every failure is a halt reason: a mask
    /// byte outside `{0x00, 0xff}` is never built, so one would mean the decode
    /// is wrong.
    pub fn decode(cmd: &Command<'_>, data_bytes: usize) -> Result<Skip, String> {
        if data_bytes * SECTORS_PER_PAGE != PAGE_BYTES {
            return Err(format!(
                "the unit's {data_bytes} data bytes per sector do not make a {PAGE_BYTES}-byte \
                 page of {SECTORS_PER_PAGE} sectors, and the skip mask counts in pages"
            ));
        }
        let Some(len) = cmd.block_len().map(usize::from) else {
            return Err("the block is shorter than its length halfword".into());
        };
        if len <= block::SKIP_MASK {
            return Err(format!("the block length {len:#x} leaves no mask bytes"));
        }
        let n = len - block::SKIP_MASK;
        if n > 32 {
            return Err(format!("a {n}-byte skip mask: IoDdSkipMask holds at most 32"));
        }
        let Some(mask) = cmd.block.get(block::SKIP_MASK..block::SKIP_MASK + n) else {
            return Err(format!(
                "the block announces {len:#x} bytes and the descriptor carried only {:#x}",
                cmd.block.len()
            ));
        };
        if let Some((i, b)) = mask.iter().enumerate().find(|(_, b)| **b != MASK_IN && **b != MASK_OUT) {
            return Err(format!(
                "skip-mask byte {i} is {b:#04x}: only 0x00 and 0xff are ever built \
                 (addPageToIo stores 0xff), so the mask's semantics are not what we inferred"
            ));
        }
        let Some((count, start)) = run_of(cmd) else {
            return Err("the block is shorter than its count and start sector".into());
        };
        let selected = mask.iter().filter(|b| **b == MASK_IN).count();
        if count != selected * SECTORS_PER_PAGE {
            return Err(format!(
                "the block asks for {count} sector(s) and the mask selects {selected} page(s) = {} \
                 sector(s)",
                selected * SECTORS_PER_PAGE
            ));
        }
        Ok(Skip { count, start, mask: mask.to_vec() })
    }

    pub fn selected(&self) -> usize {
        self.mask.iter().filter(|b| **b == MASK_IN).count()
    }

    /// The page indices the I/O covers, in mask order — which is the order the
    /// DATA-OUT/DATA-IN is packed in.
    pub fn pages(&self) -> impl Iterator<Item = usize> + '_ {
        self.mask
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == MASK_IN)
            .map(|(i, _)| i)
    }
}

/// Decode a bit-per-sector skip block (`SkipGrain::Sector`): the start sector and
/// the selected offsets from it, high bit of mask byte 0 = offset 0.  The count
/// must equal the bits set.
pub fn sector_skip(cmd: &Command<'_>) -> Result<(u64, Vec<u64>), String> {
    let Some(len) = cmd.block_len().map(usize::from) else {
        return Err("the block is shorter than its length halfword".into());
    };
    if len <= block::SKIP_MASK {
        return Err(format!("the block length {len:#x} leaves no mask bytes"));
    }
    let n = len - block::SKIP_MASK;
    if n > 32 {
        return Err(format!("a {n}-byte skip mask: IoDdSkipMask holds at most 32"));
    }
    let Some(mask) = cmd.block.get(block::SKIP_MASK..block::SKIP_MASK + n) else {
        return Err(format!(
            "the block announces {len:#x} bytes and the descriptor carried only {:#x}",
            cmd.block.len()
        ));
    };
    let Some((count, start)) = run_of(cmd) else {
        return Err("the block is shorter than its count and start sector".into());
    };
    let offsets: Vec<u64> = (0..n * 8).filter(|i| mask[i / 8] & (0x80 >> (i % 8)) != 0).map(|i| i as u64).collect();
    if count != offsets.len() {
        return Err(format!(
            "the block asks for {count} sector(s) and the bit-per-sector mask selects {}",
            offsets.len()
        ));
    }
    Ok((start, offsets))
}

// ----------------------------------------------------------------- helpers

fn done() -> Outcome {
    Outcome::Complete { status: STATUS_STORAGE_CLEAN.value() }
}

/// A tape operational condition: category 2 with the extended code and the
/// residual in the reply blob.
fn exception(code: u8, residual: u32) -> Outcome {
    Outcome::CompleteWith {
        status: STATUS_TAPE_EXCEPTION.value(),
        reply: Reply::Blob(tape_exception_reply(code, residual)),
    }
}

fn halt(cmd: &Command<'_>, why: &str) -> Outcome {
    Outcome::Halt(format!(
        "storage IOA: {why} — command {:#06x} on service {:#06x}/{:#06x} (connection {}), \
         block {}{}",
        cmd.code,
        cmd.selector.service,
        cmd.selector.qualifier,
        cmd.conn,
        hex(cmd.block),
        if cmd.data_out.is_empty() {
            String::new()
        } else {
            format!(", {:#x} DATA-OUT byte(s)", cmd.data_out.len())
        }
    ))
}

/// `+0x04` count and `+0x08` start, the shape every storage data command shares.
fn run_of(cmd: &Command<'_>) -> Option<(usize, u64)> {
    Some((cmd.u32_at(block::COUNT)? as usize, cmd.u32_at(block::START)? as u64))
}

/// The guest's buffers cannot hold `need`: a fact about the request.
fn short(data_in: &DataIn<'_>, need: usize, what: &str) -> Option<Outcome> {
    let have = data_in.capacity();
    if have < need {
        return Some(Outcome::Decline(format!(
            "the DATA-IN offers {have:#x} bytes and {what} need {need:#x}"
        )));
    }
    None
}

/// Every read travels as TWO buffer lists — headers (`count × 8`) first, then
/// data (`count × 512`) — not one contiguous run of 520-byte sectors: the
/// contiguous layout puts a page's signature in the header buffer, which the
/// driver does not compare.
///
/// Returns `None` when both lists landed whole, and a halt when they did not:
/// the header list ends its buffers and the data list starts the next one, so a
/// short landing means the guest's buffer shape is not the two-list shape and
/// the answer would be silently wrong.  A capacity check alone cannot catch
/// that — one buffer big enough for both would pass it.
fn put_two_lists(
    data_in: &mut DataIn<'_>,
    headers: &[u8],
    data: &[u8],
    cmd: &Command<'_>,
) -> Option<Outcome> {
    let shape = data_in.segment_lens();
    let h = data_in.put(headers);
    data_in.next_segment();
    let d = data_in.put(data);
    if h == headers.len() && d == data.len() {
        return None;
    }
    Some(halt(
        cmd,
        &format!(
            "the DATA-IN buffers {shape:#x?} are not the two-list shape: {h:#x} of {:#x} header \
             bytes and {d:#x} of {:#x} data bytes landed",
            headers.len(),
            data.len()
        ),
    ))
}

fn sectors_wrong_size(
    s: &Sectors,
    count: usize,
    ix: usize,
    cmd: &Command<'_>,
    header_bytes: usize,
    data_bytes: usize,
) -> Option<Outcome> {
    if s.headers.len() == count * header_bytes && s.data.len() == count * data_bytes {
        return None;
    }
    Some(halt(
        cmd,
        &format!(
            "unit {ix} returned {:#x} header and {:#x} data bytes for {count} sector(s); \
             {:#x} + {:#x} were asked for: the device contract is broken",
            s.headers.len(),
            s.data.len(),
            count * header_bytes,
            count * data_bytes
        ),
    ))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Initialize { issued, due });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{block12, block_of, fake_command, Bench, FakeDisk, Shared, IN};

    /// `n` fake disks of `sectors` each on one controller, the i-th at address
    /// `0x0101 + i`, with a handle on every disk and on the controller.
    #[allow(clippy::type_complexity)]
    /// A bench over attached disks, each disk's handle, and the controller's.
    type DiskBench = (Bench, Vec<std::rc::Rc<std::cell::RefCell<FakeDisk>>>, std::rc::Rc<std::cell::RefCell<StorageIoa>>);

    fn disks_at(sectors: &[u64]) -> DiskBench {
        disks_at_with_load_source(sectors, 0)
    }

    /// Disks as `disks_at` attaches them, the one at `load_source` (index) the load source.
    fn disks_at_with_load_source(sectors: &[u64], load_source: usize) -> DiskBench {
        let mut ioa = StorageIoa::new().with_load_source_disk(load_source);
        let mut handles = Vec::new();
        for (i, n) in sectors.iter().enumerate() {
            let (d, h) = Shared::new(FakeDisk::new(*n));
            ioa = ioa.with_disk_at(0x0101 + i as u16, Box::new(d));
            handles.push(h);
        }
        let (shared, ioa) = Shared::new(ioa);
        (Bench::new(Box::new(shared)), handles, ioa)
    }

    /// One 520-byte sector whose header and data both start with `tag`.
    fn sector_tagged(tag: u8) -> Vec<u8> {
        let mut out = vec![0u8; 520];
        out[0..8].copy_from_slice(&[tag; 8]);
        out[8..12].copy_from_slice(&[tag, 0xda, 0x5d, tag]);
        out
    }

    #[test]
    fn the_trays_disc_is_in_the_state_and_a_state_without_trays_reads_as_every_tray_empty() {
        use solstice_formats::state::{Reader, Writer};
        let mut ioa = StorageIoa::new();
        *ioa.tray_mut(0) = Some(std::path::PathBuf::from("S2924_01.iso"));
        let mut w = Writer::new();
        ioa.save_state(&mut w).unwrap();
        let saved = w.into_bytes();
        let mut back = StorageIoa::new();
        let mut r = Reader::new(&saved, "storage");
        back.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(back.tray(0), Some(std::path::Path::new("S2924_01.iso")));
        // the trays are the state's last field: a state written before them ends without it
        let mut trays = Writer::new();
        trays.put(&ioa.trays);
        let older = &saved[..saved.len() - trays.into_bytes().len()];
        let mut back = StorageIoa::new();
        let mut r = Reader::new(older, "storage");
        back.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(back.tray(0), None);
    }

    #[test]
    fn two_disks_each_answer_the_connection_opened_with_their_own_address() {
        let (mut b, disks, ioa) = disks_at(&[0x100, 0x100]);
        let c1 = b.open_unit(ServiceSelector::STORAGE_DISK, 0x0001_c003, 0x0101);
        let c2 = b.open_unit(ServiceSelector::STORAGE_DISK, 0x0001_c004, 0x0102);
        // a write through each lands in its own image, at the same sector
        assert_eq!(b.ring(c1, &block12(code::WRITE_SECTORS, 1, 0x40), &sector_tagged(0x11), &[]).completed(), 0);
        assert_eq!(b.ring(c2, &block12(code::WRITE_SECTORS, 1, 0x40), &sector_tagged(0x22), &[]).completed(), 0);
        assert_eq!(disks[0].borrow().writes, vec![(0x40, 1)]);
        assert_eq!(disks[1].borrow().writes, vec![(0x40, 1)]);
        assert_eq!(&disks[0].borrow().sector(0x40)[0..8], &[0x11; 8]);
        assert_eq!(&disks[1].borrow().sector(0x40)[0..8], &[0x22; 8]);
        // a read through each returns its own data
        for (conn, tag) in [(c1, 0x11u8), (c2, 0x22)] {
            let a = b.ring(conn, &block12(code::READ_SECTORS_MOD, 1, 0x40), &[], &[(IN[0].0, 8), (IN[1].0, 512)]);
            assert_eq!(a.completed(), 0);
            assert_eq!(b.snapshot(0, 8), vec![tag; 8], "connection {conn}'s headers");
            assert_eq!(&b.snapshot(1, 4)[..], &[tag, 0xda, 0x5d, tag], "connection {conn}'s data");
        }
        assert_eq!(ioa.borrow().disk_ops, 4, "two writes and two reads, counted per kind");
        assert_eq!(ioa.borrow().disk_unit_ops, [2, 2], "and per unit");
        assert!(ioa.borrow().unexplained().is_empty(), "nothing was inferred");
    }

    /// The 0x1100 record's +0x0C is filler unless the unit is declared a microcode area (OS/400
    /// V1's stand-alone install reads the area's size there, in 512-byte blocks).
    #[test]
    fn read_dasd_parameters_answers_the_microcode_area_where_one_is_declared() {
        let (mut b, _disks, ioa) = disks_at(&[0x120]);
        let conn = b.open(ServiceSelector::STORAGE_DISK, 0x0001_c003);
        assert_eq!(b.ring(conn, &block12(code::READ_DASD_PARMS, 0, 0), &[], &[(IN[0].0, 0x18)]).completed(), 0);
        let before = b.snapshot(0, 0x18);
        ioa.borrow_mut().microcode_area_blocks = Some(0x100);
        assert_eq!(b.ring(conn, &block12(code::READ_DASD_PARMS, 0, 0), &[], &[(IN[0].0, 0x18)]).completed(), 0);
        let after = b.snapshot(0, 0x18);
        assert_eq!(&after[0x0C..0x10], &0x100u32.to_be_bytes());
        assert_ne!(&before[0x0C..0x10], &0x100u32.to_be_bytes(), "undeclared, the filler stands");
        assert_eq!((&after[..0x0C], &after[0x10..]), (&before[..0x0C], &before[0x10..]), "nothing else changes");
    }

    #[test]
    fn a_disk_only_command_on_a_connection_that_named_no_unit_goes_to_the_load_source() {
        let (mut b, disks, ioa) = disks_at(&[0x120, 0x340]);
        let conn = b.open(ServiceSelector::STORAGE_DISK, 0x0001_c003);
        let a = b.ring(conn, &block12(code::READ_DASD_PARMS, 0, 0), &[], &[(IN[0].0, 0x18)]);
        assert_eq!(a.completed(), 0);
        assert_eq!(&b.snapshot(0, 4), &0x120u32.to_be_bytes(), "the first disk's sector count");
        assert_eq!(b.ring(conn, &block12(code::WRITE_SECTORS, 1, 0x10), &sector_tagged(0x33), &[]).completed(), 0);
        assert_eq!(disks[0].borrow().writes, vec![(0x10, 1)]);
        assert!(disks[1].borrow().writes.is_empty());
        let ioa = ioa.borrow();
        assert_eq!(ioa.bindings.get(&conn), Some(&(UnitKind::Disk, 0)));
        assert_eq!(ioa.unexplained().len(), 1, "the fallback is ledgered once, at the binding");
        assert!(ioa.unexplained()[0].contains("load-source disk"), "{:?}", ioa.unexplained());
    }

    #[test]
    fn a_connection_that_named_no_unit_goes_to_the_flagged_load_source_not_the_first_disk() {
        let (mut b, disks, ioa) = disks_at_with_load_source(&[0x120, 0x340], 1);
        let conn = b.open(ServiceSelector::STORAGE_DISK, 0x0001_c003);
        let a = b.ring(conn, &block12(code::READ_DASD_PARMS, 0, 0), &[], &[(IN[0].0, 0x18)]);
        assert_eq!(a.completed(), 0);
        assert_eq!(&b.snapshot(0, 4), &0x340u32.to_be_bytes(), "the load source's sector count, unit 2's");
        assert_eq!(b.ring(conn, &block12(code::WRITE_SECTORS, 1, 0x10), &sector_tagged(0x33), &[]).completed(), 0);
        assert!(disks[0].borrow().writes.is_empty());
        assert_eq!(disks[1].borrow().writes, vec![(0x10, 1)]);
        assert_eq!(ioa.borrow().bindings.get(&conn), Some(&(UnitKind::Disk, 1)));
    }

    #[test]
    fn the_bind_note_names_the_unit_by_index_only_when_its_kind_has_several() {
        let mut one = StorageIoa::new().with_disk_at(0x0101, Box::new(FakeDisk::new(64)));
        let note = one.connection_opened(2, ServiceSelector::STORAGE_DISK, Some(0x0101));
        assert_eq!(note.as_deref(), Some("bound to the Disk unit by the open's unit address 0x0101"));
        let mut two = StorageIoa::new()
            .with_disk_at(0x0101, Box::new(FakeDisk::new(64)))
            .with_disk_at(0x0102, Box::new(FakeDisk::new(64)));
        let note = two.connection_opened(2, ServiceSelector::STORAGE_DISK, Some(0x0102));
        assert_eq!(note.as_deref(), Some("bound to Disk unit 1 by the open's unit address 0x0102"));
        assert_eq!(two.bindings.get(&2), Some(&(UnitKind::Disk, 1)));
    }

    #[test]
    fn a_shared_command_on_an_unbound_connection_with_two_disks_is_ledgered_once() {
        let mut ioa = StorageIoa::new()
            .with_disk_at(0x0101, Box::new(FakeDisk::new(64)))
            .with_disk_at(0x0102, Box::new(FakeDisk::new(64)))
            .with_optical(Box::new(solstice_devices::Optical6320::empty()));
        let blk = block_of("000c 0200 00000000 00000000");
        let c = fake_command(0x0200, &blk, &[], ServiceSelector::STORAGE_DISK);
        assert_eq!(ioa.unit_for(&c).unwrap(), (UnitKind::Disk, 0));
        assert_eq!(ioa.unexplained().len(), 1, "the kind's inference and the index's on one line: {:?}", ioa.unexplained());
        assert!(ioa.unexplained()[0].contains("precedent") && ioa.unexplained()[0].contains("load-source disk"));
    }

    #[test]
    fn two_optical_units_and_a_command_that_names_neither_halt_by_name() {
        let mut ioa = StorageIoa::new()
            .with_disk(Box::new(FakeDisk::new(64)))
            .with_optical(Box::new(solstice_devices::Optical6320::empty()))
            .with_optical(Box::new(solstice_devices::Optical6320::empty()));
        let blk = block_of("000c 0b00 00000000 00000000");
        let c = fake_command(code::READ_OPTICAL_PARMS, &blk, &[], ServiceSelector::STORAGE_OPTICAL);
        let err = ioa.unit_for(&c).unwrap_err();
        assert_eq!(err, "2 optical units are attached and no field of the request names one: not decoded");
        assert!(ioa.bindings.is_empty() && ioa.unexplained().is_empty(), "nothing bound, nothing inferred");
    }

    #[test]
    fn each_of_four_disks_reports_its_own_geometry() {
        let sizes = [0x100u64, 0x200, 0x300, 0x400];
        let (mut b, _disks, ioa) = disks_at(&sizes);
        for (i, n) in sizes.iter().enumerate() {
            let conn = b.open_unit(ServiceSelector::STORAGE_DISK, 0x0001_c003 + i as u32, 0x0101 + i as u16);
            let a = b.ring(conn, &block12(code::READ_DASD_PARMS, 0, 0), &[], &[(IN[0].0, 0x18)]);
            assert_eq!(a.completed(), 0);
            let r = b.snapshot(0, 0x18);
            assert_eq!(&r[0..4], &(*n as u32).to_be_bytes(), "disk {i}'s sector count");
            assert_eq!(&r[0x10..0x12], &[0x02, 0x08]);
        }
        assert_eq!(ioa.borrow().disk_sink(), "fake disk, 256 sectors\nfake disk, 512 sectors\nfake disk, 768 sectors\nfake disk, 1024 sectors");
    }

    #[test]
    fn each_disk_unit_holds_its_own_initialize_and_answers_its_own_progress_query() {
        let (mut b, _disks, ioa) = disks_at(&[0x100, 0x100]);
        let c1 = b.open_unit(ServiceSelector::STORAGE_DISK, 0x0001_c003, 0x0101);
        let c2 = b.open_unit(ServiceSelector::STORAGE_DISK, 0x0001_c004, 0x0102);
        let mut init = vec![0u8; 14];
        init[0x00..0x02].copy_from_slice(&0x000eu16.to_be_bytes());
        init[0x02..0x04].copy_from_slice(&code::INITIALIZE.to_be_bytes());
        init[0x0c] = 0x40;
        let a = b.ring(c1, &init, &[], &[]);
        assert!(a.halt.is_none() && a.status.is_none(), "the first unit's op-end is held");
        let first = ioa.borrow().initialize_in_flight(0).expect("the first unit's Initialize");
        assert!(ioa.borrow().initialize_in_flight(1).is_none(), "the second unit was not asked");
        // the second unit's query: no Initialize of its own, so no entry in progress
        let q = b.ring(c2, &block12(code::QUERY_CMD_STATUS, 0, 0), &[], &[(IN[0].0, QUERY_LEN as u16)]);
        assert_eq!(q.completed(), 0);
        assert_eq!(b.snapshot(0, QUERY_LEN), query_record(None).to_vec(), "the second unit reports none");
        // the second unit's own Initialize does not replace the first's
        let a = b.ring(c2, &init, &[], &[]);
        assert!(a.halt.is_none() && a.status.is_none());
        assert_eq!(ioa.borrow().initialize_in_flight(0), Some(first), "the first's record stays");
        assert!(ioa.borrow().initialize_in_flight(1).is_some());
        let q = b.ring(c1, &block12(code::QUERY_CMD_STATUS, 0, 0), &[], &[(IN[0].0, QUERY_LEN as u16)]);
        assert_eq!(q.completed(), 0);
        assert_eq!(b.snapshot(0, QUERY_LEN), query_record(Some(first.percent(b.step))).to_vec(), "the first unit's own record");
    }

    #[test]
    fn a_sector_written_before_an_initialize_reads_back_as_zeros() {
        let (mut b, disks, _ioa) = disks_at(&[0x100]);
        let c = b.open_unit(ServiceSelector::STORAGE_DISK, 0x0001_c003, 0x0101);
        assert_eq!(b.ring(c, &block12(code::WRITE_SECTORS, 1, 0x40), &sector_tagged(0x5a), &[]).completed(), 0);
        let init = block_of("000e 0f00 00000000 00000000 4000");
        let a = b.ring(c, &init, &[], &[]);
        assert!(a.halt.is_none() && a.status.is_none(), "the op-end is held");
        assert_eq!(disks[0].borrow().patterns, vec![(0, 0x100, 0)], "the whole unit cleared");
        let r = b.ring(c, &block12(code::READ_SECTORS_MOD, 1, 0x40), &[], &[(IN[0].0, 8), (IN[1].0, 512)]);
        assert_eq!(r.completed(), 0);
        assert_eq!(b.snapshot(0, 8), vec![0; 8], "the header");
        assert_eq!(b.snapshot(1, 512), vec![0; 512], "the data");
    }

    #[test]
    fn an_open_that_names_a_unit_binds_its_connection_there_and_then() {
        // MEASURED on V4R4: the disk's open carries 0101 at +0x0e, the tape's 0301
        // (bus-commands §11); the IOP's own carries ffff and a V4R5 D-IPL optical
        // open carried 0000.
        let mut ioa = StorageIoa::new()
            .with_disk_at(0x0101, Box::new(FakeDisk::new(64)))
            .with_optical(Box::new(solstice_devices::Optical6320::empty()))
            .with_tape(Box::new(solstice_devices::Tape6382::empty()))
            .with_unit_addresses(0x0201, 0x0301);
        let sel = ServiceSelector::STORAGE_OPTICAL;
        assert!(ioa.connection_opened(4, sel, Some(0x0301)).unwrap().contains("Tape"));
        assert_eq!(ioa.bindings.get(&4), Some(&(UnitKind::Tape, 0)));
        assert!(ioa.connection_opened(2, sel, Some(0x0101)).unwrap().contains("Disk"));
        assert_eq!(ioa.bindings.get(&2), Some(&(UnitKind::Disk, 0)));
        // no unit named: nothing bound, the first command decides
        assert!(ioa.connection_opened(5, sel, Some(0)).is_none());
        assert!(ioa.connection_opened(6, sel, None).is_none());
        // a unit this controller does not have: nothing bound
        assert!(ioa.connection_opened(7, sel, Some(0x0401)).is_none());
        assert!(!ioa.bindings.contains_key(&5) && !ioa.bindings.contains_key(&7));
    }

    #[test]
    fn a_shared_first_command_on_an_unnamed_connection_goes_to_the_load_source_unit() {
        let mut ioa = StorageIoa::new()
            .with_disk(Box::new(FakeDisk::new(64)))
            .with_optical(Box::new(solstice_devices::Optical6320::empty()))
            .with_tape(Box::new(solstice_devices::Tape6382::empty()))
            .with_load_source(UnitKind::Tape);
        let blk = block_of("000c 0200 00000000 00000000");
        let c = fake_command(0x0200, &blk, &[], ServiceSelector::STORAGE_OPTICAL);
        assert_eq!(ioa.unit_for(&c).unwrap(), (UnitKind::Tape, 0));
        let mut ioa2 = StorageIoa::new()
            .with_disk(Box::new(FakeDisk::new(64)))
            .with_optical(Box::new(solstice_devices::Optical6320::empty()))
            .with_tape(Box::new(solstice_devices::Tape6382::empty()));
        assert_eq!(ioa2.unit_for(&c).unwrap(), (UnitKind::Optical, 0), "the D-mode precedent without a load-source fact");
    }

    #[test]
    fn a_skip_mask_decodes_the_measured_two_of_eight_pages_request() {
        // On the wire:
        //   0014 2401 00000010 00008780 ff000000000000ff
        let blk = block_of("0014 2401 00000010 00008780 ff000000000000ff");
        let c = fake_command(0x2401, &blk, &[], ServiceSelector::STORAGE_DISK);
        let s = Skip::decode(&c, 512).unwrap();
        assert_eq!(s.count, 0x10, "+0x04: 2 pages x 8 sectors");
        assert_eq!(s.start, 0x8780, "+0x08: the first page of the range x 8");
        assert_eq!(s.mask.len(), 8, "0x14 - 0x0c = 8 mask bytes");
        assert_eq!(s.selected(), 2);
        assert_eq!(s.pages().collect::<Vec<_>>(), vec![0, 7]);
    }

    #[test]
    fn a_bit_per_sector_mask_decodes_the_measured_v2r3_request() {
        // On the wire (V2R3 MFIOP read): 000d 1401 00000002 0001cac3 90
        let blk = block_of("000d 1401 00000002 0001cac3 90");
        let c = fake_command(0x1401, &blk, &[], ServiceSelector::STORAGE_DISK);
        assert_eq!(sector_skip(&c).unwrap(), (0x1_cac3, vec![0, 3]));
        let blk = block_of("000d 1401 00000003 0001cac3 90");
        let c = fake_command(0x1401, &blk, &[], ServiceSelector::STORAGE_DISK);
        assert!(sector_skip(&c).unwrap_err().contains("selects 2"));
    }

    #[test]
    fn a_fifteen_of_fifteen_skip_mask_decodes_too() {
        // On the wire: 001b 2401 00000078 00028848 ff x15
        let mut hexs = String::from("001b 2401 00000078 00028848 ");
        hexs.push_str(&"ff".repeat(15));
        let blk = block_of(&hexs);
        let c = fake_command(0x2401, &blk, &[], ServiceSelector::STORAGE_DISK);
        let s = Skip::decode(&c, 512).unwrap();
        assert_eq!((s.count, s.start, s.selected()), (0x78, 0x2_8848, 15));
    }

    #[test]
    fn a_skip_mask_byte_that_is_neither_zero_nor_ff_refuses_the_inference() {
        let blk = block_of("0014 2401 00000010 00008780 ff0000000000000f");
        let c = fake_command(0x2401, &blk, &[], ServiceSelector::STORAGE_DISK);
        let why = Skip::decode(&c, 512).unwrap_err();
        assert!(why.contains("0x0f"), "{why}");
        assert!(why.contains("not what we inferred"), "{why}");
    }

    #[test]
    fn a_skip_mask_whose_count_disagrees_with_the_selection_is_refused() {
        // count says 8 sectors, the mask selects two pages = 16.
        let blk = block_of("0014 2401 00000008 00008780 ff000000000000ff");
        let c = fake_command(0x2401, &blk, &[], ServiceSelector::STORAGE_DISK);
        assert!(Skip::decode(&c, 512).unwrap_err().contains("selects 2 page(s)"));
    }

    #[test]
    fn an_initialize_percentage_walks_from_zero_to_ninety_nine() {
        let i = Initialize { issued: 1_000, due: 1_000 + 1_000_000 };
        assert_eq!(i.percent(1_000), 0);
        assert_eq!(i.percent(501_000), 50);
        assert_eq!(i.percent(9_999_999), 99, "the bar never paints 100 before the op-end");
        assert!(!i.over(1_000_500) && i.over(1_001_000));
    }

    #[test]
    fn the_controller_names_its_units_and_accepts_exactly_the_two_storage_services() {
        let ioa = StorageIoa::new().with_disk(Box::new(FakeDisk::new(64)));
        assert_eq!(ioa.name(), "storage IOA (1 disk unit(s), 0 optical unit(s), 0 tape unit(s))");
        assert!(ioa.accepts(ServiceSelector::STORAGE_DISK));
        assert!(ioa.accepts(ServiceSelector::STORAGE_OPTICAL));
        assert!(!ioa.accepts(ServiceSelector::WORKSTATION));
        assert!(!ioa.accepts(ServiceSelector::IOP_CONTROL));
    }
}
