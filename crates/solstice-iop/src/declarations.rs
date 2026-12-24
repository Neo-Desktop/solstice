//! What the IOP asserts rather than derives: the RST resource table, the Read
//! VPD record, and the Read-DASD-Parameters record.
//!
//! The commands: `0x0332` (the resource scan table), `0x0330` (VPD), `0x1100`
//! (DASD parameters), `0x5c00` (optical parameters) and `0x7700` (query command
//! status).
//!
//! Two rules shape this module:
//!
//! * **The RST is GENERATED FROM THE TOPOLOGY**: a [`Resource`] is one thing, a
//!   [`Topology`] is a list of them, and the wire bytes are a function of it.
//! * **Every byte asserted rather than derived is a [`Declared`]** carrying its
//!   source string, and [`declarations`] prints the whole set.  A field the
//!   documents call undecoded is a declared ZERO whose source says so — never
//!   an invention.
//!
//! Nothing here can name a guest address: the replies are byte vectors, and
//! [`Topology::write_rst`] and friends reach the guest only through
//! [`DataIn`].

use solstice_bus::declared::Declared;
use solstice_bus::rrcb::DataIn;
use solstice_devices::traits::{DiskGeometry, OpticalGeometry};

// ---------------------------------------------------------------- EBCDIC

/// cp037 (EBCDIC), for the characters an RST entry actually carries: the
/// digits, the uppercase letters and the blank.
///
/// Byte values: model `"050"` = `f0f5f0`, model `"0FC"` = `f0c6c3`, CCIN `"266C"` =
/// `f2f6f6c3`, serial `"1000000"` = `f1f0f0f0f0f0f0`.  Anything outside this
/// set returns `None` rather than a guessed byte — an unencodable character in
/// a declared field is a mistake in the topology, not something to paper over.
pub fn cp037(c: char) -> Option<u8> {
    Some(match c {
        '0'..='9' => 0xf0 + (c as u8 - b'0'),
        'A'..='I' => 0xc1 + (c as u8 - b'A'),
        'J'..='R' => 0xd1 + (c as u8 - b'J'),
        'S'..='Z' => 0xe2 + (c as u8 - b'S'),
        ' ' => 0x40,
        _ => return None,
    })
}

/// Encode `s` into a fixed-width EBCDIC field, blank-padded (`0x40`) on the right.
pub fn cp037_field(s: &str, width: usize, field: &'static str, at: usize) -> Result<Vec<u8>, DeclarationError> {
    if s.chars().count() > width {
        return Err(DeclarationError::TooLong { field, at, got: s.chars().count(), max: width });
    }
    let mut out = Vec::with_capacity(width);
    for c in s.chars() {
        match cp037(c) {
            Some(b) => out.push(b),
            None => return Err(DeclarationError::NotEncodable { field, at, ch: c }),
        }
    }
    out.resize(width, 0x40);
    Ok(out)
}

// ---------------------------------------------------------------- errors

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclarationError {
    /// A character no cp037 table in this module covers.
    NotEncodable { field: &'static str, at: usize, ch: char },
    /// More characters than the wire field holds.
    TooLong { field: &'static str, at: usize, got: usize, max: usize },
    /// The guest's buffers cannot hold the reply.  All-or-nothing: an overflow
    /// drops every entry.
    BufferTooSmall { need: usize, have: usize },
    /// A geometry the wire field cannot express — the consumer reads the count
    /// with `lwa` and the size with `lha`, both SIGNED, so a value past the signed
    /// range would read back negative.
    OutOfRange { field: &'static str, got: u64, max: u64 },
}

impl core::fmt::Display for DeclarationError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            DeclarationError::NotEncodable { field, at, ch } => write!(
                f,
                "{field} of resource {at}: {ch:?} is not in the cp037 subset this IOP encodes"
            ),
            DeclarationError::TooLong { field, at, got, max } => {
                write!(f, "{field} of resource {at} is {got} characters, the wire field holds {max}")
            }
            DeclarationError::BufferTooSmall { need, have } => {
                write!(f, "the reply needs {need:#x} bytes, the guest's DATA-IN offers {have:#x}")
            }
            DeclarationError::OutOfRange { field, got, max } => {
                write!(f, "{field} is {got}, past the {max} the wire field can carry")
            }
        }
    }
}

// ------------------------------------------------------- declared constants

/// `entry+0x1c` bit `0x80`: the resource is operational.
pub const RST_FLAG_OPERATIONAL: Declared<u8> = Declared::new(
    0x80,
    "declared — entry+0x1c bit 0x80: the resource is operational",
);

/// `entry+0x1c` bit `0x20`: the resource's unit address is 32 bits wide -- the whole key
/// (`port/device/session` in its last three bytes under unit-address format 2); clear, the address
/// is the key's first 16 bits (format 1: port and device in its first two bytes).  The system
/// takes the width from here and the format from `entry+0x1d`; a real IOP sends a twinax device
/// as the 32-bit format-2 pair.
pub const RST_FLAG_WIDE: Declared<u8> = Declared::new(
    0x20,
    "required — entry+0x1c bit 0x20: a 32-bit unit address; V4R4 decodes a workstation device by it, not by entry+0x1d",
);

/// `entry+0x1c` bit `0x10`: the IPL / load-source bit.
pub const RST_FLAG_LOAD_SOURCE: Declared<u8> = Declared::new(
    0x10,
    "required — entry+0x1c bit 0x10, tested before a 6320 is taken as the primary load source",
);

/// `entry+0x1f` bit `0x80`: the resource's MEDIA CHANGED / re-recognize
/// indicator in a Resource-Alter entry.  The 6320's resource-alter keeps the
/// entry's last halfword and, with this bit set, marks the drive so that its next
/// action issues the `0x0300` Continue and the recognition reads; with it clear
/// the action ends with nothing to do.
pub const RST_FLAG_MEDIA_CHANGED_1F: Declared<u8> = Declared::new(
    0x80,
    "required — entry+0x1f bit 0x80 in a Resource-Alter entry makes the 6320 re-recognize its volume",
);

/// The entry a media-change ResAlt carries: the unit's own boot entry with
/// the re-recognize indicator set.
pub fn media_changed_entry(mut e: [u8; RST_ENTRY]) -> [u8; RST_ENTRY] {
    e[0x1f] |= RST_FLAG_MEDIA_CHANGED_1F.value();
    e
}

/// `entry+0x14`: the serial format byte that precedes the seven characters.  Zero
/// is the form whose seven EBCDIC characters the system shows as the serial's
/// sequence; the plant before it is not in the entry but in the resource's VPD
/// record ([`VPD_OFF_PLANT`]).
pub const RST_SERIAL_FORMAT: Declared<u8> = Declared::new(
    0x00,
    "declared — entry+0x14, the serial format byte before the seven serial characters; 0 is the form whose seven characters the system shows as the serial's sequence (the plant lives in the VPD record)",
);

/// `buf+0x02`: the halfword beside the entry count.
pub const RST_HEADER_RESERVED: Declared<u16> =
    Declared::new(0, "declared zero — buf+0x02, the halfword beside the entry count; not decoded");

/// Every entry byte outside the named fields.
pub const RST_ENTRY_FILLER: Declared<u8> = Declared::new(
    0,
    "declared zero — the resource-table entry bytes outside the named fields; not decoded",
);

/// The 20 bytes of the Read-DASD-Parameters record outside `+0x00` and `+0x10`.
pub const DASDPARMS_FILLER: Declared<u8> = Declared::new(
    0,
    "declared zero — the Read-DASD-Parameters bytes the 6607 driver never loads",
);

/// `0x5c00` record `+0x00`: the flags halfword.
pub const OPTICAL_PARMS_FLAGS: Declared<u16> = Declared::new(
    0,
    "declared zero — the 0x5c00 flags halfword; its bit meanings are not decoded",
);

/// `0x5c00` record `+0x0e`: the media-type bits.
pub const OPTICAL_TYPE_BITS: Declared<u8> = Declared::new(
    0x20,
    "declared — the 0x5c00 media-type bits; 0x20 maps to the drive's CD media type 0x20",
);

/// The op-end status every storage command completes with.
pub const STATUS_STORAGE_CLEAN: Declared<u32> = Declared::new(
    0,
    "required — the clean storage completion; 0x01000000 sends the 6607 driver down its error-and-retry path",
);

/// The op-end status of an optical read against a unit with no medium: top
/// byte 2 routes the answer to the guest's device-response decoder, which reads
/// the reply blob below.
pub const STATUS_OPTICAL_NOT_READY: Declared<u32> = Declared::new(
    0x0200_0000,
    "required — status category 2 routes the answer to the device-response decoder, the category that never fails the device",
);

/// Reply-blob byte 0 of that answer (`[cmd+0x2e9]`).
pub const OPTICAL_NOT_READY_KEY: Declared<u8> = Declared::new(
    0x02,
    "declared — reply byte 0: the SCSI NOT READY sense key, which the guest carries past as rc 0x2030",
);

/// Reply-blob byte 1 of that answer (`[cmd+0x2eb]`).
pub const OPTICAL_NOT_READY_CODE: Declared<u8> = Declared::new(
    0x3a,
    "declared — reply byte 1: SCSI MEDIUM NOT PRESENT (0x3a), which reaches only the extended status",
);

/// The 16-byte reply blob an optical read against an empty unit completes with:
/// byte 0 the key, byte 1 the code, every other byte zero.
pub fn optical_not_ready_reply() -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0] = OPTICAL_NOT_READY_KEY.value();
    b[1] = OPTICAL_NOT_READY_CODE.value();
    b
}

// ------------------------------------------------------------- the tape

/// The op-end status of a tape command that met an operational condition —
/// a tape mark, a short block, an empty drive: top byte 2 routes the answer to
/// the guest's handling of operational conditions, which reads reply-blob byte 0
/// to tell which.
pub const STATUS_TAPE_EXCEPTION: Declared<u32> = Declared::new(
    0x0200_0000,
    "required — the guest's tape driver dispatches on status byte 0; category 2 is its operational-conditions path, which reads reply byte 0",
);

/// Category-2 extended codes (reply-blob byte 0): the condition the guest's
/// tape driver acts on, each named by the outcome the guest reports for it.
pub const TAPE_EXC_NOT_READY: Declared<u8> = Declared::new(
    0x02,
    "required — the guest reports device not ready: the answer to a data command with no cartridge",
);
pub const TAPE_EXC_SHORT_BLOCK: Declared<u8> = Declared::new(
    0x05,
    "required — an incorrect-length read, which the read's suppress modifier 0x04 accepts; the residual at blob+4 gives the length (5 = short, inferred)",
);
pub const TAPE_EXC_LONG_BLOCK: Declared<u8> = Declared::new(
    0x06,
    "required — decoded: incorrect length with the count forced to 0xffffffff (6 = long, inferred)",
);
pub const TAPE_EXC_TAPE_MARK: Declared<u8> = Declared::new(
    0x83,
    "required — a tape mark: the guest takes the block length from the residual, then reads the EOF/EOV label",
);
pub const TAPE_EXC_END_OF_TAPE: Declared<u8> = Declared::new(
    0x85,
    "required — end of tape, which every guest write path tests",
);
pub const TAPE_EXC_WRITE_PROTECTED: Declared<u8> = Declared::new(
    0x88,
    "required — a write-protected cartridge: writing the volume header ends in the guest's write-protected intervention",
);
pub const TAPE_EXC_END_OF_DATA: Declared<u8> = Declared::new(
    0x89,
    "declared — inferred: the condition the guest's file and positioning paths treat as blank tape / end of recorded data",
);

/// Report Status (`0x0200`, tape form) byte 0 bits: the only ones the guest's
/// ready and check-tape paths read.
pub const TAPE_STATUS_NOT_READY: Declared<u8> = Declared::new(
    0x20,
    "required — both the ready and the check-tape paths report device not ready on it; inferred to be the no-cartridge bit",
);
pub const TAPE_STATUS_AT_BOT: Declared<u8> = Declared::new(
    0x04,
    "declared — inferred the load point: check-tape reports not-at-load-point when it is clear and success when it is set, and ready rewinds first when it is clear; set only at the load point (measured on V4R4)",
);
pub const TAPE_STATUS_WRITE_PROTECTED: Declared<u8> = Declared::new(
    0x01,
    "required — the write-protect bit: the guest copies it into its tape parameters and tests it before a write",
);

/// The `0x0a00` Read Tape Parameters record: `0x12` bytes, `+0` u16 density,
/// `+4` u16 cartridge-density bitmap, `+7` flags, `+0x11` write-protect.
pub const TAPE_PARMS_LEN: usize = 0x12;
/// `+0`: a density the guest translates from bits per inch (0x2710 -> code
/// 0x2000) unless `+7` bit 0x40 is set.
pub const TAPE_PARMS_DENSITY: Declared<u16> = Declared::new(
    0x0200,
    "required — the 6380 writes one density, *QIC2GB (0x0200 in OS/400's density codes; it also reads *QIC525 and *QIC1000); reported as a density code so the drive names each cartridge at its own write format",
);

/// `+7` of the Read Tape Parameters record: bit 0x40 says `+0` is already a
/// density code (the guest translates bits-per-inch otherwise).
pub const TAPE_PARMS_FLAGS: Declared<u8> = Declared::new(
    0x40,
    "required — without bit 0x40 the guest translates +0 from bits per inch; 0x0200 is a density code, not a bpi",
);

/// `+4` of the Read Tape Parameters record: the cartridge-density bitmap.  The
/// guest ANDs it with the unit's write-format field to choose a write density;
/// the initialize path refuses a cartridge whose density is not one the drive
/// writes.  Reporting the 6380's own write density says the loaded cartridge is
/// *QIC2GB media, which the drive can initialize and write.
pub const TAPE_PARMS_CART_DENSITY: Declared<u16> = Declared::new(
    0x0200,
    "required — the guest ANDs +4 with the unit's write-format field; a cartridge density in the drive's write set (*QIC2GB, 0x0200) is what the initialize path accepts",
);

/// The Report Status record of a tape unit from its state: no cartridge is not
/// ready (0x20); a loaded cartridge reports the load point (0x04) and its
/// write protection (0x01).
pub fn tape_status_record(present: bool, at_bot: bool, write_protected: bool) -> [u8; 4] {
    let mut b = [0u8; 4];
    if !present {
        b[0] |= TAPE_STATUS_NOT_READY.value();
    } else {
        if at_bot {
            b[0] |= TAPE_STATUS_AT_BOT.value();
        }
        if write_protected {
            b[0] |= TAPE_STATUS_WRITE_PROTECTED.value();
        }
    }
    b
}

/// The quarter-inch write format a tape unit reports in its Read Tape Parameters record, as
/// OS/400's density code (+0, and the cartridge-density bit at +4).  The codes are the ones the
/// IOP's own tape program translates for MODE SELECT: 4000 *QIC24, 2000 *QIC120, 0800 *QIC525,
/// 0400 *QIC1000, 0200 *QIC2GB, 0100 *QIC3040.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TapeDensity {
    /// *QIC525: the 6378's (a 525 MB quarter-inch drive).  OS/400 V3R2's tape density table
    /// (`CHGTAPF` / `INZTAP` / `DUPTAP`) gives the 6378 write and read density `*QIC525`
    /// (`0x0800`), and the MFIOP's tape program gives its Read VPD write formats `*QIC120 |
    /// *QIC525` (`0x2800`) and read formats `*QIC24 | *QIC120 | *QIC525` (`0x6800`).
    Qic525,
    /// *QIC1000: the 6343's (a 1.2 GB quarter-inch drive).  The CISC OS refuses to initialize
    /// a cartridge whose density bit is not one its device type writes, so a 6343 must not
    /// report the 6380's *QIC2GB.
    Qic1000,
    /// *QIC2GB: the 6380's, [`TAPE_PARMS_DENSITY`] (the RISC tape and every unit not otherwise named).
    #[default]
    Qic2Gb,
}

impl TapeDensity {
    /// OS/400's density code.
    pub fn code(self) -> u16 {
        match self {
            TapeDensity::Qic525 => 0x0800,
            TapeDensity::Qic1000 => 0x0400,
            TapeDensity::Qic2Gb => TAPE_PARMS_DENSITY.value(),
        }
    }

    /// The write-format field of the unit's VPD record ([`VPD_OFF_TAPE_WRITE_FORMAT`]): the
    /// density codes it writes.
    pub fn write_formats(self) -> u16 {
        match self {
            TapeDensity::Qic525 => 0x2000 | 0x0800,
            TapeDensity::Qic1000 => self.code(),
            TapeDensity::Qic2Gb => TAPE_VPD_WRITE_FORMATS.value(),
        }
    }

    /// The read-format field of the unit's VPD record ([`VPD_OFF_TAPE_READ_FORMAT`]): the
    /// densities it reads.  A 6378 reads *QIC24, *QIC120 and *QIC525 (4000 | 2000 | 0800); a
    /// 6343 reads *QIC120, *QIC525 and *QIC1000 (2000 | 0800 | 0400).
    pub fn read_formats(self) -> u16 {
        match self {
            TapeDensity::Qic525 => 0x4000 | 0x2000 | 0x0800,
            TapeDensity::Qic1000 => 0x2000 | 0x0800 | 0x0400,
            TapeDensity::Qic2Gb => TAPE_VPD_READ_FORMATS.value(),
        }
    }

    /// The Read VPD record of a CISC MFIOP tape unit of type `ccin`: the format-2 record with
    /// its density sets for a 6378 or a 6343, whose sets are known (INZTAP refuses the cartridge
    /// while the unit's VPD names no write format); the generic record for any other type, as
    /// before (the 6335 is a declared type whose formats have no source).
    pub fn vpd_record_of_type(ccin: &str) -> VpdRecord {
        match TapeDensity::of_type(ccin) {
            TapeDensity::Qic525 => VpdRecord::TapeUnit(TapeDensity::Qic525),
            TapeDensity::Qic1000 => VpdRecord::TapeUnit(TapeDensity::Qic1000),
            TapeDensity::Qic2Gb => VpdRecord::Generic,
        }
    }

    /// The write format of a tape unit by its type (CCIN): a 6378 writes *QIC525, a 6343 writes
    /// *QIC1000, and any other keeps the 6380's *QIC2GB, as before.
    pub fn of_type(ccin: &str) -> TapeDensity {
        match ccin {
            "6378" => TapeDensity::Qic525,
            "6343" => TapeDensity::Qic1000,
            _ => TapeDensity::Qic2Gb,
        }
    }
}

/// The Read Tape Parameters record of a tape unit that writes `density`.
pub fn tape_parms_record(write_protected: bool, density: TapeDensity) -> [u8; TAPE_PARMS_LEN] {
    let mut r = [0u8; TAPE_PARMS_LEN];
    r[0..2].copy_from_slice(&density.code().to_be_bytes());
    r[4..6].copy_from_slice(&density.code().to_be_bytes());
    r[7] = TAPE_PARMS_FLAGS.value();
    r[0x11] = u8::from(write_protected);
    r
}

/// A category-2 reply blob: the extended code at byte 0, the residual count
/// (big-endian) at bytes 4..8, the rest zero.
pub fn tape_exception_reply(code: u8, residual: u32) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0] = code;
    b[4..8].copy_from_slice(&residual.to_be_bytes());
    b
}

/// How long a `0x0f00` Initialize holds its op-end.
pub const DASD_INIT_HOLD_STEPS: Declared<u64> = Declared::new(
    1_500_000,
    "declared — how long a 0x0f00 Initialize holds its op-end; a real 6607 takes about 16 minutes by DST's estimate",
);

/// `0x7700` entry `+0x01`: the command codes a progress poll may ask about.
/// One entry each, because the guest's poller matches the entry against the
/// command it holds in progress, which is `0x21` while a pattern write is
/// recorded and `0x0f` otherwise.
pub const QUERY_ENTRY_CODES: Declared<[u8; 2]> = Declared::new(
    [0x0f, 0x21],
    "declared — one progress entry per command the guest's poller may hold in progress",
);

/// `0x7700` entry `+0x02`: the state byte that means "in progress".
pub const QUERY_STATE_IN_PROGRESS: Declared<u8> = Declared::new(
    2,
    "required — progress state 2, the only state whose percentage the guest reads",
);

/// The generic VPD record's format discriminator, `[vpd+0x18]`.
pub const VPD_FORMAT: Declared<u8> = Declared::new(
    0,
    "declared — the generic VPD record's format byte; the guest accepts 0, 2 or 3, and 0 leaves every enroller at its constructor's defaults",
);

/// The tape unit's VPD record format, `[vpd+0x18]`.
pub const TAPE_VPD_FORMAT: Declared<u8> = Declared::new(
    2,
    "required — the guest takes a tape unit's capability byte and write/read density fields from its VPD only for formats 2 and 3 (format 3 adds a keyword table this record does not carry); with format 0 both density fields stay 0xFFFF, and OS/400's tape open rejects every density bit (measured on V4R4)",
);

/// The body length's value on its own, because [`Declared::value`] is not a
/// `const fn` and [`VPD_RECORD_LEN`] has to be a constant.
const VPD_BODY: u16 = 0x0026;

/// The VPD record's body length, `[vpd+0x1a]`; the gate is `>= 0x10` and the
/// guest copies exactly `0x1a + this`.
pub const VPD_BODY_LEN: Declared<u16> = Declared::new(
    VPD_BODY,
    "declared — the VPD record's body length: total 0x1a + 0x26 = 0x40",
);

/// Everything else in the VPD record.
pub const VPD_FILLER: Declared<u8> = Declared::new(
    0,
    "declared zero — every other VPD record byte; not decoded",
);

/// Every declaration this crate can hand the guest, with its source — the
/// run banner's table.
pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("RST_FLAG_OPERATIONAL", format!("{:#04x}", RST_FLAG_OPERATIONAL.value()), RST_FLAG_OPERATIONAL.source),
        ("RST_FLAG_LOAD_SOURCE", format!("{:#04x}", RST_FLAG_LOAD_SOURCE.value()), RST_FLAG_LOAD_SOURCE.source),
        ("RST_FLAG_WIDE", format!("{:#04x}", RST_FLAG_WIDE.value()), RST_FLAG_WIDE.source),
        ("RST_FLAG_MEDIA_CHANGED_1F", format!("{:#04x}", RST_FLAG_MEDIA_CHANGED_1F.value()), RST_FLAG_MEDIA_CHANGED_1F.source),
        ("RST_SERIAL_FORMAT", format!("{:#04x}", RST_SERIAL_FORMAT.value()), RST_SERIAL_FORMAT.source),
        ("RST_HEADER_RESERVED", format!("{:#06x}", RST_HEADER_RESERVED.value()), RST_HEADER_RESERVED.source),
        ("RST_ENTRY_FILLER", format!("{:#04x}", RST_ENTRY_FILLER.value()), RST_ENTRY_FILLER.source),
        ("DASDPARMS_FILLER", format!("{:#04x}", DASDPARMS_FILLER.value()), DASDPARMS_FILLER.source),
        ("OPTICAL_PARMS_FLAGS", format!("{:#06x}", OPTICAL_PARMS_FLAGS.value()), OPTICAL_PARMS_FLAGS.source),
        ("OPTICAL_TYPE_BITS", format!("{:#04x}", OPTICAL_TYPE_BITS.value()), OPTICAL_TYPE_BITS.source),
        ("OPTICAL_INQUIRY_DEVICE_TYPE", format!("{:#04x}", OPTICAL_INQUIRY_DEVICE_TYPE.value()), OPTICAL_INQUIRY_DEVICE_TYPE.source),
        ("OPTICAL_INQUIRY_REMOVABLE", format!("{:#04x}", OPTICAL_INQUIRY_REMOVABLE.value()), OPTICAL_INQUIRY_REMOVABLE.source),
        ("OPTICAL_INQUIRY_VERSION", format!("{:#04x}", OPTICAL_INQUIRY_VERSION.value()), OPTICAL_INQUIRY_VERSION.source),
        ("OPTICAL_INQUIRY_RESPONSE_FORMAT", format!("{:#04x}", OPTICAL_INQUIRY_RESPONSE_FORMAT.value()), OPTICAL_INQUIRY_RESPONSE_FORMAT.source),
        ("OPTICAL_INQUIRY_VENDOR", String::from_utf8_lossy(&OPTICAL_INQUIRY_VENDOR.value()).into_owned(), OPTICAL_INQUIRY_VENDOR.source),
        ("OPTICAL_INQUIRY_PRODUCT", String::from_utf8_lossy(&OPTICAL_INQUIRY_PRODUCT.value()).into_owned(), OPTICAL_INQUIRY_PRODUCT.source),
        ("OPTICAL_INQUIRY_REVISION", String::from_utf8_lossy(&OPTICAL_INQUIRY_REVISION.value()).into_owned(), OPTICAL_INQUIRY_REVISION.source),
        ("STATUS_STORAGE_CLEAN", format!("{:#010x}", STATUS_STORAGE_CLEAN.value()), STATUS_STORAGE_CLEAN.source),
        ("STATUS_OPTICAL_NOT_READY", format!("{:#010x}", STATUS_OPTICAL_NOT_READY.value()), STATUS_OPTICAL_NOT_READY.source),
        ("OPTICAL_NOT_READY_KEY", format!("{:#04x}", OPTICAL_NOT_READY_KEY.value()), OPTICAL_NOT_READY_KEY.source),
        ("OPTICAL_NOT_READY_CODE", format!("{:#04x}", OPTICAL_NOT_READY_CODE.value()), OPTICAL_NOT_READY_CODE.source),
        ("DASD_INIT_HOLD_STEPS", format!("{}", DASD_INIT_HOLD_STEPS.value()), DASD_INIT_HOLD_STEPS.source),
        ("STATUS_TAPE_EXCEPTION", format!("{:#010x}", STATUS_TAPE_EXCEPTION.value()), STATUS_TAPE_EXCEPTION.source),
        ("TAPE_EXC_NOT_READY", format!("{:#04x}", TAPE_EXC_NOT_READY.value()), TAPE_EXC_NOT_READY.source),
        ("TAPE_EXC_SHORT_BLOCK", format!("{:#04x}", TAPE_EXC_SHORT_BLOCK.value()), TAPE_EXC_SHORT_BLOCK.source),
        ("TAPE_EXC_LONG_BLOCK", format!("{:#04x}", TAPE_EXC_LONG_BLOCK.value()), TAPE_EXC_LONG_BLOCK.source),
        ("TAPE_EXC_TAPE_MARK", format!("{:#04x}", TAPE_EXC_TAPE_MARK.value()), TAPE_EXC_TAPE_MARK.source),
        ("TAPE_EXC_END_OF_TAPE", format!("{:#04x}", TAPE_EXC_END_OF_TAPE.value()), TAPE_EXC_END_OF_TAPE.source),
        ("TAPE_EXC_WRITE_PROTECTED", format!("{:#04x}", TAPE_EXC_WRITE_PROTECTED.value()), TAPE_EXC_WRITE_PROTECTED.source),
        ("TAPE_EXC_END_OF_DATA", format!("{:#04x}", TAPE_EXC_END_OF_DATA.value()), TAPE_EXC_END_OF_DATA.source),
        ("TAPE_STATUS_NOT_READY", format!("{:#04x}", TAPE_STATUS_NOT_READY.value()), TAPE_STATUS_NOT_READY.source),
        ("TAPE_STATUS_AT_BOT", format!("{:#04x}", TAPE_STATUS_AT_BOT.value()), TAPE_STATUS_AT_BOT.source),
        ("TAPE_STATUS_WRITE_PROTECTED", format!("{:#04x}", TAPE_STATUS_WRITE_PROTECTED.value()), TAPE_STATUS_WRITE_PROTECTED.source),
        ("TAPE_PARMS_DENSITY", format!("{:#06x}", TAPE_PARMS_DENSITY.value()), TAPE_PARMS_DENSITY.source),
        ("TAPE_PARMS_FLAGS", format!("{:#04x}", TAPE_PARMS_FLAGS.value()), TAPE_PARMS_FLAGS.source),
        ("TAPE_PARMS_CART_DENSITY", format!("{:#06x}", TAPE_PARMS_CART_DENSITY.value()), TAPE_PARMS_CART_DENSITY.source),
        ("QUERY_ENTRY_CODES", format!("{:?}", QUERY_ENTRY_CODES.value()), QUERY_ENTRY_CODES.source),
        ("QUERY_STATE_IN_PROGRESS", format!("{}", QUERY_STATE_IN_PROGRESS.value()), QUERY_STATE_IN_PROGRESS.source),
        ("VPD_FORMAT", format!("{:#04x}", VPD_FORMAT.value()), VPD_FORMAT.source),
        ("VPD_BODY_LEN", format!("{:#06x}", VPD_BODY_LEN.value()), VPD_BODY_LEN.source),
        ("VPD_FILLER", format!("{:#04x}", VPD_FILLER.value()), VPD_FILLER.source),
        ("TAPE_VPD_FORMAT", format!("{:#04x}", TAPE_VPD_FORMAT.value()), TAPE_VPD_FORMAT.source),
        ("TAPE_VPD_CAPABILITY", format!("{:#04x}", TAPE_VPD_CAPABILITY.value()), TAPE_VPD_CAPABILITY.source),
        ("TAPE_VPD_CAPABILITY_LOW", format!("{:#04x}", TAPE_VPD_CAPABILITY_LOW.value()), TAPE_VPD_CAPABILITY_LOW.source),
        ("TAPE_VPD_WRITE_FORMATS", format!("{:#06x}", TAPE_VPD_WRITE_FORMATS.value()), TAPE_VPD_WRITE_FORMATS.source),
        ("TAPE_VPD_READ_FORMATS", format!("{:#06x}", TAPE_VPD_READ_FORMATS.value()), TAPE_VPD_READ_FORMATS.source),
        ("LAN_2723_PART_NUMBER", LAN_2723_PART_NUMBER.value().to_string(), LAN_2723_PART_NUMBER.source),
    ]
}

// ------------------------------------------------------------- the topology

/// One resource-table entry: the table sizes as `n*32+4`.
pub const RST_ENTRY: usize = 32;
/// The header before the first entry.
pub const RST_HEADER: usize = 4;

/// Field offsets inside one 32-byte RST entry.
pub mod rst_off {
    /// u32: the resource key / address; the guest derives the level from the
    /// leading `0xFF` bytes.
    pub const KEY: usize = 0x00;
    /// u32: the IOP-local resource name.  The guest copies these four bytes into
    /// the 8-byte local name of the Read VPD it issues for the resource (the
    /// name's low word; the high word is zero) -- the one field of that request
    /// that tells one resource's VPD read from another's.
    pub const LOCAL_NAME: usize = 0x04;
    /// u32: the CCIN, in EBCDIC.
    pub const CCIN: usize = 0x08;
    /// 3 EBCDIC characters: the model.
    pub const MODEL: usize = 0x0d;
    /// u8: the serial format byte.
    pub const SERIAL_FORMAT: usize = 0x14;
    /// 7 EBCDIC characters: the serial's sequential part.
    pub const SERIAL: usize = 0x15;
    /// u8: the flag byte.
    pub const FLAGS: usize = 0x1c;
    /// u8: `(unit-address format & 7) << 5`.
    pub const UAFMT: usize = 0x1d;
}

/// The shift that puts the unit-address format in `entry+0x1d`.
pub const UAFMT_SHIFT: u32 = 5;

/// One resource the IOP reports — a card, a controller or a unit.
///
/// The whole entry is a DECLARATION: which resources an IOP reports is chosen,
/// not decoded.  What is NOT a declaration is the shape: the offsets are the ones
/// the guest's consumers read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Resource {
    /// `entry+0x00`.
    pub key: u32,
    /// `entry+0x08`, 4 EBCDIC characters — `"6607"`, `"266C"`, `"6320"`.
    pub ccin: String,
    /// `entry+0x0d`, 3 EBCDIC characters.  Load-bearing: `"002"` on the IOP
    /// entry hangs the console path.  Empty leaves the field zero, which DST
    /// renders as `***`.
    pub model: String,
    /// `entry+0x15`, 7 EBCDIC characters, optionally after a two-character plant
    /// and a dash (`"10-4000000"`, as the system shows a serial): the sequence goes
    /// to the entry, the plant to the resource's VPD record ([`serial_parts`],
    /// [`VpdRecord::card`]).  Empty leaves the format byte and the field zero.
    pub serial: String,
    /// `entry+0x1c` bit `0x80`.
    pub operational: bool,
    /// `entry+0x1c` bit `0x10` — the bit the guest tests before taking a 6320 as
    /// the primary load source.
    pub load_source: bool,
    /// `entry+0x1d >> 5`: 2 = port/device/session (the console), 0 = storage.
    pub unit_address_format: u8,
    /// `entry+0x1c` bit `0x20` ([`RST_FLAG_WIDE`]): the unit address is 32 bits.
    pub wide: bool,
    /// Which VPD record the IOP answers this resource's Read VPD with.
    pub vpd: VpdRecord,
}

/// The VPD record a resource's Read VPD is answered with.  Every record has the
/// same `0x40`-byte shape ([`VPD_RECORD_LEN`]); the kinds differ in the format
/// byte and in the fields that format lets the resource's enroller read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VpdRecord {
    /// Format 0: the framing and nothing else (every resource but the tape unit).
    #[default]
    Generic,
    /// Format 2 with the tape unit's capability byte and its write and read
    /// density sets, those of a unit that writes the given density
    /// ([`TapeDensity::write_formats`], [`TapeDensity::read_formats`]) -- the fields the
    /// guest takes from a tape unit's VPD for formats 2 and 3 (format 3 additionally
    /// carries a keyword table this record does not).
    TapeUnit(TapeDensity),
    /// Format 0 with the card's part number (`+0x1c`, [`VPD_OFF_PART_NUMBER`])
    /// and its serial's plant (`+0x2a`, [`VPD_OFF_PLANT`]) -- the fields the LAN
    /// adapter and its port take from a format-0 record whose body is at least
    /// `0x10` long: the guest copies them into the resource, which WRKHDWRSC then
    /// shows as the part number and the serial's plant.  Either left `None`
    /// stays zero.
    Card { part_number: Option<&'static str>, plant: Option<[u8; 2]> },
}

impl VpdRecord {
    /// The record of a card of type `ccin` whose serial is `serial`: its declared
    /// part number ([`card_part_number`]) and the plant the serial names, if it
    /// names one ([`serial_parts`]; a plant the entry refuses is left out here).
    pub fn card(ccin: &str, serial: &str) -> VpdRecord {
        VpdRecord::Card {
            part_number: card_part_number(ccin).map(|d| d.value()),
            plant: serial_parts(serial, 0).ok().and_then(|(plant, _)| plant),
        }
    }
}

impl Resource {
    /// A storage resource: unit-address format 0, operational, not the load
    /// source.
    pub fn storage(key: u32, ccin: &str, model: &str, serial: &str) -> Resource {
        Resource {
            key,
            ccin: ccin.into(),
            model: model.into(),
            serial: serial.into(),
            operational: true,
            load_source: false,
            unit_address_format: 0,
            wide: false,
            vpd: VpdRecord::Generic,
        }
    }

    /// The flag byte this resource contributes to `entry+0x1c`.
    pub fn flags(&self) -> u8 {
        let mut f = RST_ENTRY_FILLER.value();
        if self.operational {
            f |= RST_FLAG_OPERATIONAL.value();
        }
        if self.load_source {
            f |= RST_FLAG_LOAD_SOURCE.value();
        }
        if self.wide {
            f |= RST_FLAG_WIDE.value();
        }
        f
    }

    /// The 32 bytes of this entry.
    pub fn entry(&self, at: usize) -> Result<[u8; RST_ENTRY], DeclarationError> {
        let mut e = [RST_ENTRY_FILLER.value(); RST_ENTRY];
        e[rst_off::KEY..rst_off::KEY + 4].copy_from_slice(&self.key.to_be_bytes());
        // The local name is the key: the one value every entry carries, and the
        // one the host names a unit by.  The guest echoes it in the resource's
        // Read VPD, which is how `vpd_reply` picks the record.
        e[rst_off::LOCAL_NAME..rst_off::LOCAL_NAME + 4].copy_from_slice(&self.key.to_be_bytes());
        if !self.ccin.is_empty() {
            let c = cp037_field(&self.ccin, 4, "CCIN", at)?;
            e[rst_off::CCIN..rst_off::CCIN + 4].copy_from_slice(&c);
        }
        if !self.model.is_empty() {
            let m = cp037_field(&self.model, 3, "model", at)?;
            e[rst_off::MODEL..rst_off::MODEL + 3].copy_from_slice(&m);
        }
        if !self.serial.is_empty() {
            let (_, sequence) = serial_parts(&self.serial, at)?;
            let s = cp037_field(sequence, 7, "serial", at)?;
            e[rst_off::SERIAL_FORMAT] = RST_SERIAL_FORMAT.value();
            e[rst_off::SERIAL..rst_off::SERIAL + 7].copy_from_slice(&s);
        }
        e[rst_off::FLAGS] = self.flags();
        e[rst_off::UAFMT] = (self.unit_address_format & 7) << UAFMT_SHIFT;
        Ok(e)
    }
}

/// A declared serial split into its plant, encoded for the VPD record, and its
/// sequence: `"10-4000000"` is plant `"10"` and sequence `"4000000"`; a serial with
/// no dash names no plant.  A plant is exactly two characters.
pub fn serial_parts(serial: &str, at: usize) -> Result<(Option<[u8; 2]>, &str), DeclarationError> {
    let Some((plant, sequence)) = serial.split_once('-') else {
        return Ok((None, serial));
    };
    let got = plant.chars().count();
    if got != 2 {
        return Err(DeclarationError::TooLong { field: "plant", at, got, max: 2 });
    }
    if sequence.is_empty() {
        return Err(DeclarationError::TooLong { field: "serial's sequence after its plant", at, got: 0, max: 7 });
    }
    let p = cp037_field(plant, 2, "plant", at)?;
    Ok((Some([p[0], p[1]]), sequence))
}

/// Everything this IOP reports to a `0x0332` Resource Scan Table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Topology {
    pub resources: Vec<Resource>,
}

impl Topology {
    pub fn new(resources: Vec<Resource>) -> Topology {
        Topology { resources }
    }

    pub fn with(mut self, r: Resource) -> Topology {
        self.resources.push(r);
        self
    }

    /// The resource count — what the guest reads at `buf+0x00`.
    pub fn entry_count(&self) -> usize {
        self.resources.len()
    }

    /// The optical UNIT's entry (level 3: CCIN `6320`, and the key's second
    /// byte is not the `0xFF` a controller-level key carries — the level selects
    /// what gets built: `0x02FF0000` is the 6320 controller, `0x02010000` the unit
    /// OPT01 hangs off).  `None` when the topology declares no 6320 unit — then
    /// there is no OPT01 to report a media change for.
    pub fn optical_unit(&self) -> Option<&Resource> {
        self.resources
            .iter()
            .find(|r| r.ccin == "6320" && (r.key >> 16) & 0xff != 0xff)
    }

    /// The resource declared with `key` — the way the host names a unit whose
    /// CCIN may be blank (a 9401-150 reports its tape unit with no type, only a
    /// model): the key is the one field every entry carries.
    pub fn unit_with_key(&self, key: u32) -> Option<&Resource> {
        self.resources.iter().find(|r| r.key == key)
    }

    /// `4 + 32·n`, the size the guest's own block word announces.
    pub fn reply_len(&self) -> usize {
        RST_HEADER + RST_ENTRY * self.entry_count()
    }

    /// The whole `0x0332` payload.
    ///
    /// `buf+0x00` is a **little-endian** halfword: the guest reads it that way, in
    /// a machine that is big-endian everywhere else.
    pub fn rst_reply(&self) -> Result<Vec<u8>, DeclarationError> {
        let n = self.entry_count();
        let mut out = Vec::with_capacity(self.reply_len());
        out.extend_from_slice(&(n as u16).to_le_bytes());
        out.extend_from_slice(&RST_HEADER_RESERVED.value().to_be_bytes());
        for (i, r) in self.resources.iter().enumerate() {
            out.extend_from_slice(&r.entry(i)?);
        }
        Ok(out)
    }

    /// DMA the reply into the guest's `0x4800` buffers, scatter-gathered across
    /// every segment in order (the buffer is ONE guest allocation described as one
    /// descriptor per page segment).
    ///
    /// All-or-nothing: if the segments cannot hold `4 + 32·n`, nothing is
    /// written and the caller declines.
    pub fn write_rst(&self, data_in: &mut DataIn<'_>) -> Result<usize, DeclarationError> {
        let payload = self.rst_reply()?;
        let have = data_in.capacity();
        if have < payload.len() {
            return Err(DeclarationError::BufferTooSmall { need: payload.len(), have });
        }
        Ok(data_in.put(&payload))
    }
}

// ------------------------------------------------------------- DASD parms

/// `0x1100`'s record length (the descriptor is `0x18` bytes).
pub const DASDPARMS_LEN: usize = 0x18;

/// Field offsets inside it: the only two fields the guest's driver loads.
pub mod dasdparms_off {
    /// s32, read with `lwa` and shifted right 3 into 4 KiB pages.
    pub const SECTORS: usize = 0x00;
    /// s16, read with `lha`; the driver accepts `0x208` (520) or `0x20a` (522).
    pub const SECTOR_SIZE: usize = 0x10;
}

/// The Read-DASD-Parameters reply, DERIVED from the unit's geometry.  Only the
/// 20 filler bytes are a declaration.
pub fn dasd_parms_record(g: DiskGeometry) -> Result<[u8; DASDPARMS_LEN], DeclarationError> {
    if g.sectors > i32::MAX as u64 {
        return Err(DeclarationError::OutOfRange {
            field: "the sector count (read with lwa, signed)",
            got: g.sectors,
            max: i32::MAX as u64,
        });
    }
    if g.sector_size > i16::MAX as usize {
        return Err(DeclarationError::OutOfRange {
            field: "the sector size (read with lha, signed)",
            got: g.sector_size as u64,
            max: i16::MAX as u64,
        });
    }
    let mut rec = [DASDPARMS_FILLER.value(); DASDPARMS_LEN];
    let s = dasdparms_off::SECTORS;
    rec[s..s + 4].copy_from_slice(&(g.sectors as u32).to_be_bytes());
    let z = dasdparms_off::SECTOR_SIZE;
    rec[z..z + 2].copy_from_slice(&(g.sector_size as u16).to_be_bytes());
    Ok(rec)
}

// ---------------------------------------------------------- optical parms

/// The `0x5c00` record's length.
pub const OPTICAL_PARMS_LEN: usize = 0x3e;

/// Field offsets inside it.
pub mod optical_parms_off {
    /// u16 flags.
    pub const FLAGS: usize = 0x00;
    /// u32 media size in blocks → the drive's media size (`[cmd+0x300]`).
    pub const BLOCKS: usize = 0x02;
    /// u16 block size → the drive's block size (`[cmd+0x304]`).
    pub const BLOCK_SIZE: usize = 0x0a;
    /// u8 media-type bits → the drive's media type (`[cmd+0x310]`).
    pub const TYPE_BITS: usize = 0x0e;
}

/// The Read-Optical-Parameters reply: blocks and block size DERIVED from the
/// drive's geometry, flags and type bits declared.
pub fn optical_parms_record(g: OpticalGeometry) -> Result<[u8; OPTICAL_PARMS_LEN], DeclarationError> {
    if g.blocks > u32::MAX as u64 {
        return Err(DeclarationError::OutOfRange {
            field: "the media size in blocks",
            got: g.blocks,
            max: u32::MAX as u64,
        });
    }
    if g.block_size > u16::MAX as usize {
        return Err(DeclarationError::OutOfRange {
            field: "the optical block size",
            got: g.block_size as u64,
            max: u16::MAX as u64,
        });
    }
    let mut rec = [0u8; OPTICAL_PARMS_LEN];
    let f = optical_parms_off::FLAGS;
    rec[f..f + 2].copy_from_slice(&OPTICAL_PARMS_FLAGS.value().to_be_bytes());
    let b = optical_parms_off::BLOCKS;
    rec[b..b + 4].copy_from_slice(&(g.blocks as u32).to_be_bytes());
    let z = optical_parms_off::BLOCK_SIZE;
    rec[z..z + 2].copy_from_slice(&(g.block_size as u16).to_be_bytes());
    rec[optical_parms_off::TYPE_BITS] = OPTICAL_TYPE_BITS.value();
    Ok(rec)
}

// ------------------------------------------------------- optical inquiry

/// The standard INQUIRY data the drive answers a pass-through INQUIRY with: the 36-byte
/// form (SCSI Primary Commands, standard INQUIRY data).
pub const OPTICAL_INQUIRY_LEN: usize = 36;

/// Field offsets inside it (SPC).
pub mod optical_inquiry_off {
    /// The peripheral qualifier (top three bits) and device type.
    pub const DEVICE_TYPE: usize = 0x00;
    /// Bit `0x80`: the medium is removable.
    pub const REMOVABLE: usize = 0x01;
    pub const VERSION: usize = 0x02;
    pub const RESPONSE_FORMAT: usize = 0x03;
    /// The bytes that follow this one: the record's length less 5.
    pub const ADDITIONAL_LENGTH: usize = 0x04;
    /// 8 ASCII bytes, blank-padded.
    pub const VENDOR: usize = 0x08;
    /// 16 ASCII bytes, blank-padded.
    pub const PRODUCT: usize = 0x10;
    /// 4 ASCII bytes.
    pub const REVISION: usize = 0x20;
}

pub const OPTICAL_INQUIRY_DEVICE_TYPE: Declared<u8> = Declared::new(
    0x05,
    "required — SPC peripheral device type 5, a CD/DVD device, with qualifier 0: the unit is connected",
);
pub const OPTICAL_INQUIRY_REMOVABLE: Declared<u8> = Declared::new(
    0x80,
    "required — the SPC removable-medium bit: the disc can be changed",
);
pub const OPTICAL_INQUIRY_VERSION: Declared<u8> = Declared::new(
    0x02,
    "declared — SCSI-2: the drive claims no later standard",
);
pub const OPTICAL_INQUIRY_RESPONSE_FORMAT: Declared<u8> = Declared::new(
    0x02,
    "required — SPC response data format 2, the layout this record has",
);
pub const OPTICAL_INQUIRY_VENDOR: Declared<[u8; 8]> = Declared::new(
    *b"IBM     ",
    "declared — the T10 vendor identification of the feature's maker: 8 ASCII bytes, blank-padded; nothing the guest does is known to depend on it",
);
pub const OPTICAL_INQUIRY_PRODUCT: Declared<[u8; 16]> = Declared::new(
    *b"6320            ",
    "declared — the unit's type as its product identification; nothing the guest does is known to depend on it",
);
pub const OPTICAL_INQUIRY_REVISION: Declared<[u8; 4]> = Declared::new(
    *b"0001",
    "declared — the product revision level; nothing the guest does is known to depend on it",
);

/// The drive's standard INQUIRY data; the additional length is DERIVED from the length.
pub fn optical_inquiry_record() -> [u8; OPTICAL_INQUIRY_LEN] {
    use optical_inquiry_off as o;
    let mut rec = [0u8; OPTICAL_INQUIRY_LEN];
    rec[o::DEVICE_TYPE] = OPTICAL_INQUIRY_DEVICE_TYPE.value();
    rec[o::REMOVABLE] = OPTICAL_INQUIRY_REMOVABLE.value();
    rec[o::VERSION] = OPTICAL_INQUIRY_VERSION.value();
    rec[o::RESPONSE_FORMAT] = OPTICAL_INQUIRY_RESPONSE_FORMAT.value();
    rec[o::ADDITIONAL_LENGTH] = (OPTICAL_INQUIRY_LEN - o::ADDITIONAL_LENGTH - 1) as u8;
    rec[o::VENDOR..o::VENDOR + 8].copy_from_slice(&OPTICAL_INQUIRY_VENDOR.value());
    rec[o::PRODUCT..o::PRODUCT + 16].copy_from_slice(&OPTICAL_INQUIRY_PRODUCT.value());
    rec[o::REVISION..o::REVISION + 4].copy_from_slice(&OPTICAL_INQUIRY_REVISION.value());
    rec
}

// --------------------------------------------------------- query cmd status

/// `0x7700`'s record length (`[req+0x88] = 0x4c`).
pub const QUERY_LEN: usize = 0x4c;
/// `rec+0x03`: the entry count, clamped to 3 by the consumer; 0 = state 6,
/// nothing in progress.
pub const QUERY_OFF_COUNT: usize = 0x03;
/// The first entry.
pub const QUERY_OFF_ENTRIES: usize = 0x08;
/// One entry.
pub const QUERY_ENTRY: usize = 24;

/// The progress record.  `percent` is `None` when nothing is in flight, which
/// is the all-zero record the driver reads as state 6.
pub fn query_record(percent: Option<u8>) -> [u8; QUERY_LEN] {
    let mut rec = [0u8; QUERY_LEN];
    let Some(pct) = percent else { return rec };
    let codes = QUERY_ENTRY_CODES.value();
    rec[QUERY_OFF_COUNT] = codes.len() as u8;
    for (i, code) in codes.iter().enumerate() {
        let e = QUERY_OFF_ENTRIES + QUERY_ENTRY * i;
        rec[e + 0x01] = *code;
        rec[e + 0x02] = QUERY_STATE_IN_PROGRESS.value();
        rec[e + 0x03] = pct.min(99);
    }
    rec
}

// ------------------------------------------------------------------- VPD

/// The `0x0330` record's own length: `0x1a + [vpd+0x1a]`.
pub const VPD_RECORD_LEN: usize = 0x1a + VPD_BODY as usize;
/// The parser is handed **buffer+4**: a record written at buffer+0 lands four
/// bytes low.
pub const VPD_RECORD_AT: usize = 4;
/// `[vpd+0x18]`, the format discriminator.
pub const VPD_OFF_FORMAT: usize = 0x18;
/// `[vpd+0x1a]`, the body length; the gate is `>= 0x10`.
pub const VPD_OFF_BODY_LEN: usize = 0x1a;

/// The only VPD content ever supplied as a declaration: four bytes, then a
/// `0x40`-byte record whose format byte is 0 and whose body length is `0x26`.
///
/// There is NO standing VPD declaration: the reply is off by default.  This is
/// the record that satisfies the two decoded gates and nothing more; every other
/// byte is [`VPD_FILLER`].
/// Record `+0x3a`: the tape unit's capability byte (bits the guest reads:
/// 0x08 streaming mode, 0x10 media-change detection, 0x40 compaction in the
/// device, 0x80 compression in the IOP).
pub const VPD_OFF_TAPE_CAPABILITY: usize = 0x3a;
/// Record `+0x3b`: the capability field's low byte (no reader of its own is
/// known).
pub const VPD_OFF_TAPE_CAPABILITY_LOW: usize = 0x3b;
/// Record `+0x3c`: the tape unit's WRITE-format field, the density codes it
/// writes (the guest ANDs a requested density with it, and OS/400 reads it back
/// as the unit's write-density bitmap).
pub const VPD_OFF_TAPE_WRITE_FORMAT: usize = 0x3c;
/// Record `+0x3e`: the tape unit's READ-format field, the density codes it
/// reads (OS/400's read-density bitmap).
pub const VPD_OFF_TAPE_READ_FORMAT: usize = 0x3e;

/// Record `+0x1c`, 12 EBCDIC characters: a card's part number.  In a format-0
/// record the system copies it into the resource when it is neither all blanks
/// nor all zeros, and shows it as the resource's part number.
pub const VPD_OFF_PART_NUMBER: usize = 0x1c;
/// The part number's width.
pub const VPD_PART_NUMBER_LEN: usize = 12;
/// Record `+0x2a`, 2 EBCDIC characters: the plant of the resource's serial, which
/// the system shows before the entry's seven characters (`10-4000000`).  The
/// halfword before it, `+0x28`, is not decoded and stays zero.
pub const VPD_OFF_PLANT: usize = 0x2a;

/// The 2723's part number, for the adapter and its port alike: 99G9681,
/// zero-filled to the field's twelve characters as the card sends it.
pub const LAN_2723_PART_NUMBER: Declared<&'static str> = Declared::new(
    "0000099G9681",
    "declared — the 2723's part number, 99G9681 zero-filled to twelve characters, on the adapter and its port alike (WRKHDWRSC option 7, the DSPHDWRSC outfile)",
);

/// The part number a card of type `ccin` reports in its VPD record; `None` for a
/// card whose VPD is not declared, whose record carries none.
pub fn card_part_number(ccin: &str) -> Option<Declared<&'static str>> {
    match ccin {
        "2723" => Some(LAN_2723_PART_NUMBER),
        _ => None,
    }
}

/// The tape unit's capability byte: the guest's own default for a tape unit
/// (streaming mode and media-change detection), with compaction in the device
/// and compression in the IOP off -- the unit does neither.
pub const TAPE_VPD_CAPABILITY: Declared<u8> = Declared::new(
    0x18,
    "declared — the guest's default capability byte for a tape unit (0x08 streaming mode | 0x10 media-change detection); 0x40 compaction in the device and 0x80 compression in the IOP stay off, the unit does neither",
);
pub const TAPE_VPD_CAPABILITY_LOW: Declared<u8> = Declared::new(
    0,
    "declared zero — the capability field's low byte, the guest's default; no reader of it is known",
);

/// The densities the tape unit declares it writes and reads, as OS/400's
/// density codes (0x0200 *QIC2GB, 0x0400 *QIC1000, 0x0800 *QIC525): the 6380's
/// write and read sets.  Only the tape unit's record carries them.
pub const TAPE_VPD_WRITE_FORMATS: Declared<u16> = Declared::new(
    0x0200,
    "required — OS/400's density table gives the 6380 one WRITE density, 0x0200 (*QIC2GB); its tape open rejects a density bit the table does not name for the device",
);
pub const TAPE_VPD_READ_FORMATS: Declared<u16> = Declared::new(
    0x0e00,
    "required — OS/400's density table gives the 6380 READ densities as 0x0e00 (*QIC525 | *QIC1000 | *QIC2GB)",
);

/// The VPD reply for one resource: `requested` bytes, the record of `kind`
/// four bytes in.
pub fn vpd_reply(requested: usize, kind: VpdRecord) -> Vec<u8> {
    let mut out = vec![VPD_FILLER.value(); VPD_RECORD_AT + VPD_RECORD_LEN];
    match kind {
        VpdRecord::Generic => out[VPD_RECORD_AT + VPD_OFF_FORMAT] = VPD_FORMAT.value(),
        VpdRecord::TapeUnit(density) => {
            out[VPD_RECORD_AT + VPD_OFF_FORMAT] = TAPE_VPD_FORMAT.value();
            out[VPD_RECORD_AT + VPD_OFF_TAPE_CAPABILITY] = TAPE_VPD_CAPABILITY.value();
            out[VPD_RECORD_AT + VPD_OFF_TAPE_CAPABILITY_LOW] = TAPE_VPD_CAPABILITY_LOW.value();
            for (off, v) in [
                (VPD_OFF_TAPE_WRITE_FORMAT, density.write_formats()),
                (VPD_OFF_TAPE_READ_FORMAT, density.read_formats()),
            ] {
                let at = VPD_RECORD_AT + off;
                out[at..at + 2].copy_from_slice(&v.to_be_bytes());
            }
        }
        VpdRecord::Card { part_number, plant } => {
            out[VPD_RECORD_AT + VPD_OFF_FORMAT] = VPD_FORMAT.value();
            if let Some(part) = part_number {
                let p = cp037_field(part, VPD_PART_NUMBER_LEN, "part number", 0)
                    .expect("a declared part number is cp037 digits and letters, at most 12");
                let at = VPD_RECORD_AT + VPD_OFF_PART_NUMBER;
                out[at..at + p.len()].copy_from_slice(&p);
            }
            if let Some(plant) = plant {
                let at = VPD_RECORD_AT + VPD_OFF_PLANT;
                out[at..at + 2].copy_from_slice(&plant);
            }
        }
    }
    let b = VPD_RECORD_AT + VPD_OFF_BODY_LEN;
    out[b..b + 2].copy_from_slice(&VPD_BODY_LEN.value().to_be_bytes());
    // The guest's buffer is uninitialised heap; zeroing all of what it
    // asked for is more defined than leaving the tail as it was.  The record
    // itself is never truncated: a short buffer is the caller's to decline.
    if requested > out.len() {
        out.resize(requested, VPD_FILLER.value());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The declared topology's fields, byte for byte.
    #[test]
    fn cp037_matches_the_measured_model_ccin_and_serial_bytes() {
        assert_eq!(cp037_field("050", 3, "model", 0).unwrap(), vec![0xf0, 0xf5, 0xf0]);
        assert_eq!(cp037_field("0FC", 3, "model", 0).unwrap(), vec![0xf0, 0xc6, 0xc3]);
        assert_eq!(cp037_field("001", 3, "model", 0).unwrap(), vec![0xf0, 0xf0, 0xf1]);
        assert_eq!(cp037_field("6607", 4, "CCIN", 0).unwrap(), vec![0xf6, 0xf6, 0xf0, 0xf7]);
        assert_eq!(cp037_field("266C", 4, "CCIN", 0).unwrap(), vec![0xf2, 0xf6, 0xf6, 0xc3]);
        assert_eq!(cp037_field("6320", 4, "CCIN", 0).unwrap(), vec![0xf6, 0xf3, 0xf2, 0xf0]);
        assert_eq!(cp037_field("3477", 4, "CCIN", 0).unwrap(), vec![0xf3, 0xf4, 0xf7, 0xf7]);
        assert_eq!(
            cp037_field("1000000", 7, "serial", 0).unwrap(),
            vec![0xf1, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0]
        );
        // The letter ranges have holes at I/J and R/S; walk one of each.
        assert_eq!(cp037('A'), Some(0xc1));
        assert_eq!(cp037('I'), Some(0xc9));
        assert_eq!(cp037('J'), Some(0xd1));
        assert_eq!(cp037('R'), Some(0xd9));
        assert_eq!(cp037('S'), Some(0xe2));
        assert_eq!(cp037('Z'), Some(0xe9));
        assert_eq!(cp037(' '), Some(0x40));
    }

    #[test]
    fn a_character_outside_the_encoded_subset_is_refused_not_guessed() {
        assert_eq!(cp037('c'), None);
        assert_eq!(
            cp037_field("60-7", 4, "CCIN", 2),
            Err(DeclarationError::NotEncodable { field: "CCIN", at: 2, ch: '-' })
        );
        assert_eq!(
            cp037_field("12345678", 7, "serial", 1),
            Err(DeclarationError::TooLong { field: "serial", at: 1, got: 8, max: 7 })
        );
    }

    #[test]
    fn a_short_field_is_blank_padded_to_the_wire_width() {
        assert_eq!(cp037_field("50", 3, "model", 0).unwrap(), vec![0xf5, 0xf0, 0x40]);
    }

    fn two_disks() -> Topology {
        // A 6607 controller then a 6607 unit, the unit being the load source.
        Topology::new(vec![
            Resource::storage(0x01ff_0000, "6607", "050", "1000000"),
            Resource {
                load_source: true,
                ..Resource::storage(0x0101_0000, "6607", "050", "1000001")
            },
        ])
    }

    #[test]
    fn the_rst_header_counts_the_entries_little_endian_and_the_entries_are_32_bytes() {
        let t = two_disks();
        let r = t.rst_reply().unwrap();
        assert_eq!(r.len(), 4 + 2 * 32, "4 + 32*n");
        // buf+0x00 u16 LE: the resource count.
        assert_eq!(&r[0..2], &[0x02, 0x00]);
        // buf+0x02: declared zero.
        assert_eq!(&r[2..4], &[0x00, 0x00]);
    }

    #[test]
    fn an_rst_entry_carries_key_ccin_model_serial_flags_and_uafmt_at_the_measured_offsets() {
        let t = two_disks();
        let r = t.rst_reply().unwrap();
        let e = &r[4 + 32..4 + 64]; // the second entry: the unit
        assert_eq!(&e[0x00..0x04], &0x0101_0000u32.to_be_bytes()); // +0x00 key
        assert_eq!(&e[0x04..0x08], &0x0101_0000u32.to_be_bytes()); // +0x04 local name = the key
        assert_eq!(&e[0x08..0x0c], &[0xf6, 0xf6, 0xf0, 0xf7]); // +0x08 CCIN "6607"
        assert_eq!(&e[0x0c..0x0d], &[0x00]); // +0x0c is not a field
        assert_eq!(&e[0x0d..0x10], &[0xf0, 0xf5, 0xf0]); // +0x0d..0x10 model "050"
        assert_eq!(e[0x14], 0x00); // +0x14 serial format byte
        assert_eq!(&e[0x15..0x1c], &[0xf1, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0xf1]); // "1000001"
        assert_eq!(e[0x1c], 0x90); // +0x1c 0x80 operational | 0x10 load source
        assert_eq!(e[0x1d], 0x00); // +0x1d uafmt 0 (storage) << 5
    }

    #[test]
    fn the_load_source_bit_is_on_exactly_the_resource_that_declares_it() {
        let r = two_disks().rst_reply().unwrap();
        assert_eq!(r[4 + 0x1c], 0x80, "the controller is operational, not a load source");
        assert_eq!(r[4 + 32 + 0x1c], 0x90, "the unit carries the IPL bit too");
    }

    #[test]
    fn a_32_bit_unit_address_sets_the_width_bit_beside_operational() {
        // A twinax device as a real IOP reports it: port 1, device 2 in the key's last three
        // bytes, format 2, the 32-bit width -- +0x1c/+0x1d = a0 40.
        let t = Topology::new(vec![Resource {
            unit_address_format: 2,
            wide: true,
            ..Resource::storage(0x0001_0200, "3179", "002", "")
        }]);
        let r = t.rst_reply().unwrap();
        assert_eq!(&r[4 + 0x1c..4 + 0x1e], &[0xa0, 0x40]);
    }

    #[test]
    fn the_console_unit_address_format_lands_in_the_top_three_bits() {
        let t = Topology::new(vec![Resource {
            unit_address_format: 2, // port/device/session
            ..Resource::storage(0x00ff_0000, "266C", "001", "")
        }]);
        let r = t.rst_reply().unwrap();
        assert_eq!(r[4 + 0x1d], 2 << 5);
        // An empty serial leaves the format byte zero as well.
        assert_eq!(r[4 + 0x14], 0x00);
        assert_eq!(&r[4 + 0x15..4 + 0x1c], &[0u8; 7]);
    }

    #[test]
    fn an_unencodable_topology_field_names_the_resource_that_carries_it() {
        let t = Topology::new(vec![
            Resource::storage(1, "6607", "050", "1000000"),
            Resource::storage(2, "660x", "050", "1000001"),
        ]);
        assert_eq!(
            t.rst_reply(),
            Err(DeclarationError::NotEncodable { field: "CCIN", at: 1, ch: 'x' })
        );
    }

    #[test]
    fn the_dasd_parameters_record_is_derived_from_the_geometry() {
        // +0x00 s32 sector count, +0x10 s16 sector size; the other 20 bytes are
        // read nowhere in the driver.
        let g = DiskGeometry { sectors: 0x7d_0000, sector_size: 520, header_bytes: 8 };
        let r = dasd_parms_record(g).unwrap();
        assert_eq!(r.len(), 0x18);
        assert_eq!(&r[0x00..0x04], &[0x00, 0x7d, 0x00, 0x00]);
        assert_eq!(&r[0x10..0x12], &[0x02, 0x08]); // 520 = 0x208, what the driver accepts
        assert!(r[0x04..0x10].iter().all(|b| *b == 0));
        assert!(r[0x12..0x18].iter().all(|b| *b == 0));
    }

    #[test]
    fn a_disk_too_big_for_the_signed_field_is_refused_rather_than_truncated() {
        let g = DiskGeometry { sectors: 0x9000_0000, sector_size: 520, header_bytes: 8 };
        assert!(matches!(dasd_parms_record(g), Err(DeclarationError::OutOfRange { .. })));
    }

    #[test]
    fn the_optical_parameters_record_carries_blocks_size_and_type_bits() {
        // +0x2 blocks, +0xa block size, +0xe type bits.
        let g = OpticalGeometry { blocks: 0x0004_0000, block_size: 2048, media_present: true };
        let r = optical_parms_record(g).unwrap();
        assert_eq!(r.len(), 0x3e);
        assert_eq!(&r[0x00..0x02], &[0x00, 0x00]);
        assert_eq!(&r[0x02..0x06], &[0x00, 0x04, 0x00, 0x00]);
        assert_eq!(&r[0x0a..0x0c], &[0x08, 0x00]); // 2048
        assert_eq!(r[0x0e], 0x20);
        assert!(r[0x0f..].iter().all(|b| *b == 0), "+0x0f..0x3d are not decoded");
    }

    #[test]
    fn an_idle_query_record_is_all_zero_and_a_held_one_carries_both_command_codes() {
        let idle = query_record(None);
        assert_eq!(idle.len(), 0x4c);
        assert!(idle.iter().all(|b| *b == 0), "rec+0x03 = 0 is state 6, nothing in progress");

        let busy = query_record(Some(42));
        assert_eq!(busy[0x03], 2, "two entries");
        // entry+0x01 command, +0x02 state 2 = in progress, +0x03 percentage.
        assert_eq!(&busy[0x08..0x0c], &[0x00, 0x0f, 0x02, 42]);
        assert_eq!(&busy[0x20..0x24], &[0x00, 0x21, 0x02, 42]);
        assert_eq!(&busy[0x10..0x14], &[0u8; 4], "entry+0x08/+0x0a SRCs stay zero");
    }

    #[test]
    fn the_query_percentage_never_reaches_a_hundred() {
        assert_eq!(query_record(Some(255))[0x0b], 99);
    }

    #[test]
    fn the_generic_vpd_record_sits_four_bytes_in_and_satisfies_both_decoded_gates() {
        let v = vpd_reply(0x64, VpdRecord::Generic);
        assert_eq!(v.len(), 0x64, "the buffer the block's +0x10 asked for");
        assert_eq!(&v[0..4], &[0, 0, 0, 0], "the parser is handed buffer+4");
        assert_eq!(v[4 + 0x18], 0, "[vpd+0x18] format discriminator");
        assert_eq!(&v[4 + 0x1a..4 + 0x1c], &[0x00, 0x26], "[vpd+0x1a] body length, gate >= 0x10");
        // total = 0x1a + 0x26 = 0x40, which is what the guest copies.
        assert_eq!(VPD_RECORD_LEN, 0x40);
        // Nothing else: the generic record is the framing.
        for (i, b) in v.iter().enumerate().skip(4 + 0x1c) {
            assert_eq!(*b, 0, "byte {i:#x} of the reply");
        }
    }

    #[test]
    fn the_tape_units_vpd_record_is_format_2_with_its_capability_byte_and_density_sets() {
        let v = vpd_reply(0x258, VpdRecord::TapeUnit(TapeDensity::Qic2Gb));
        assert_eq!(v.len(), 0x258);
        assert_eq!(v[4 + 0x18], 2, "format 2: the enroller copies +0x3a..+0x3f and walks no keywords");
        assert_eq!(&v[4 + 0x1a..4 + 0x1c], &[0x00, 0x26]);
        assert_eq!(v[4 + 0x3a], 0x18, "+0x3a capability: streaming | media-change detection");
        assert_eq!(v[4 + 0x3b], 0, "+0x3b capability low byte");
        assert_eq!(&v[4 + 0x3c..4 + 0x3e], &[0x02, 0x00], "+0x3c write formats: *QIC2GB");
        assert_eq!(&v[4 + 0x3e..4 + 0x40], &[0x0e, 0x00], "+0x3e read formats: *QIC525|*QIC1000|*QIC2GB");
        let tape = 4 + 0x3a..4 + 0x40;
        for (i, b) in v.iter().enumerate().skip(4 + 0x1c) {
            if !tape.contains(&i) {
                assert_eq!(*b, 0, "byte {i:#x} of the reply");
            }
        }

        assert_eq!(TapeDensity::of_type("6378"), TapeDensity::Qic525);
        assert_eq!(TapeDensity::vpd_record_of_type("6378"), VpdRecord::TapeUnit(TapeDensity::Qic525));
        let p = tape_parms_record(false, TapeDensity::of_type("6378"));
        assert_eq!(&p[0..2], &[0x08, 0x00], "+0 density: *QIC525");
        assert_eq!(&p[4..6], &[0x08, 0x00], "+4 cartridge density: *QIC525");
        assert_eq!(p[7], 0x40, "+7 density-code flag");
        let v6378 = vpd_reply(0x44, TapeDensity::vpd_record_of_type("6378"));
        assert_eq!(v6378[4 + 0x18], 2, "format 2");
        assert_eq!(v6378[4 + 0x3a], 0x18);
        assert_eq!(&v6378[4 + 0x3c..4 + 0x3e], &[0x28, 0x00], "+0x3c write formats: *QIC120|*QIC525");
        assert_eq!(&v6378[4 + 0x3e..4 + 0x40], &[0x68, 0x00], "+0x3e read formats: *QIC24|*QIC120|*QIC525");
    }

    #[test]
    fn a_resources_local_name_is_its_key_and_selects_its_record() {
        let mut tape = Resource::storage(0x0301_0000, "6380", "001", "3000001");
        tape.vpd = VpdRecord::TapeUnit(TapeDensity::Qic2Gb);
        let t = two_disks().with(tape);
        let r = t.rst_reply().unwrap();
        let e = &r[4 + 2 * 32..4 + 3 * 32];
        assert_eq!(&e[0x04..0x08], &0x0301_0000u32.to_be_bytes(), "+0x04 local name = the key");
        assert_eq!(t.unit_with_key(0x0301_0000).map(|r| r.vpd), Some(VpdRecord::TapeUnit(TapeDensity::Qic2Gb)));
        assert_eq!(t.unit_with_key(0x0101_0000).map(|r| r.vpd), Some(VpdRecord::Generic));
    }

    #[test]
    fn a_cards_vpd_record_is_the_generic_one_with_its_part_number_and_plant() {
        let card = VpdRecord::Card { part_number: Some(LAN_2723_PART_NUMBER.value()), plant: Some([0xf1, 0xf0]) };
        let v = vpd_reply(0x64, card);
        let g = vpd_reply(0x64, VpdRecord::Generic);
        assert_eq!(v.len(), 0x64);
        assert_eq!(v[4 + 0x18], 0, "a format-0 record");
        // "0000099G9681": eleven digits and a G, the twelve characters of +0x1c.
        assert_eq!(
            &v[4 + 0x1c..4 + 0x28],
            &[0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0xf9, 0xf9, 0xc7, 0xf9, 0xf6, 0xf8, 0xf1]
        );
        assert_eq!(&v[4 + 0x28..4 + 0x2a], &[0, 0], "+0x28 is not decoded");
        assert_eq!(&v[4 + 0x2a..4 + 0x2c], &[0xf1, 0xf0], "+0x2a the plant, \"10\"");
        for (i, (a, b)) in v.iter().zip(&g).enumerate() {
            if !(4 + 0x1c..4 + 0x2c).contains(&i) {
                assert_eq!(a, b, "byte {i:#x}: the rest is the generic record");
            }
        }
        let nothing = VpdRecord::Card { part_number: None, plant: None };
        assert_eq!(vpd_reply(0x64, nothing), g, "nothing declared: the generic record");
        assert_eq!(card_part_number("2723").map(|d| d.value()), Some("0000099G9681"));
        assert_eq!(card_part_number("6607"), None, "a card whose VPD is not declared");
    }

    #[test]
    fn a_lan_units_record_is_its_cards_and_its_name_is_its_key_like_every_others() {
        let mut adapter = Resource::storage(0xE0FF_FFFF, "2723", "001", "10-4000000");
        adapter.vpd = VpdRecord::card("2723", "10-4000000");
        let mut port = Resource::storage(0xE000_0000, "2723", "001", "4000000");
        port.vpd = VpdRecord::card("2723", "4000000");
        let t = two_disks().with(adapter).with(port);
        let r = t.rst_reply().unwrap();
        for (i, key) in [0x01ff_0000u32, 0x0101_0000, 0xE0FF_FFFF, 0xE000_0000].iter().enumerate() {
            let e = &r[4 + i * 32..4 + (i + 1) * 32];
            assert_eq!(&e[0x04..0x08], &key.to_be_bytes(), "entry {i}: +0x04 local name = the key");
        }
        let lan = VpdRecord::Card { part_number: Some("0000099G9681"), plant: Some([0xf1, 0xf0]) };
        assert_eq!(t.unit_with_key(0xE0FF_FFFF).map(|r| r.vpd), Some(lan));
        let no_plant = VpdRecord::Card { part_number: Some("0000099G9681"), plant: None };
        assert_eq!(t.unit_with_key(0xE000_0000).map(|r| r.vpd), Some(no_plant), "no plant declared");
        assert_eq!(t.unit_with_key(0x0101_0000).map(|r| r.vpd), Some(VpdRecord::Generic));
    }

    #[test]
    fn a_serials_plant_goes_to_the_vpd_record_and_its_sequence_to_the_entry() {
        let e = Resource::storage(0xE0FF_FFFF, "2723", "001", "10-4000000").entry(0).unwrap();
        assert_eq!(e[0x14], RST_SERIAL_FORMAT.value(), "the format byte, whatever the plant");
        assert_eq!(&e[0x15..0x1c], &[0xf4, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0]);
        assert_eq!(e, Resource::storage(0xE0FF_FFFF, "2723", "001", "4000000").entry(0).unwrap());
        assert_eq!(serial_parts("10-4000000", 0), Ok((Some([0xf1, 0xf0]), "4000000")));
        assert_eq!(serial_parts("1000001", 0), Ok((None, "1000001")));
        assert_eq!(
            VpdRecord::card("2723", "10-4000000"),
            VpdRecord::Card { part_number: Some("0000099G9681"), plant: Some([0xf1, 0xf0]) }
        );
        assert_eq!(VpdRecord::card("6607", "1000001"), VpdRecord::Card { part_number: None, plant: None });
    }

    #[test]
    fn a_plant_that_is_not_two_characters_is_refused_by_name() {
        for (serial, want) in [
            ("1-4000000", "plant of resource 3 is 1 characters, the wire field holds 2"),
            ("100-4000000", "plant of resource 3 is 3 characters, the wire field holds 2"),
            ("1a-4000000", "plant of resource 3: 'a' is not"),
        ] {
            let err = Resource::storage(1, "2723", "001", serial).entry(3).unwrap_err().to_string();
            assert!(err.contains(want), "{serial}: {err}");
            let VpdRecord::Card { plant, .. } = VpdRecord::card("2723", serial) else {
                panic!("a card's record")
            };
            assert_eq!(plant, None, "{serial}: the record carries no plant the entry refuses");
        }
        assert!(Resource::storage(1, "2723", "001", "10-").entry(3).is_err(), "a plant with no sequence");
        let err = Resource::storage(1, "2723", "001", "10-40000000").entry(3).unwrap_err();
        assert_eq!(err, DeclarationError::TooLong { field: "serial", at: 3, got: 8, max: 7 });
    }

    #[test]
    fn every_declaration_this_crate_exposes_carries_a_source() {
        let d = declarations();
        assert!(d.len() >= 15);
        for (name, value, source) in &d {
            assert!(!name.is_empty());
            assert!(!value.is_empty(), "{name} renders no value");
            assert!(!source.trim().is_empty(), "{name} declares a value with no source");
            assert!(
                source.starts_with("declared")
                    || source.starts_with("required")
                    || source.starts_with("unjustified"),
                "{name}'s source does not say what kind of claim it is: {source}"
            );
        }
    }
}
