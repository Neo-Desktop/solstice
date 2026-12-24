//! What a storage unit is, from the controller's side.

use std::io;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    /// A 6607 disk: 520-byte sectors, 8 header bytes then 512 of data.
    Disk,
    /// A 6320 optical drive: 2048-byte blocks over an ISO image.
    Optical,
    /// A 6382 tape unit: variable-length records and tape marks over a SIMH
    /// `.tap` image, read and written in sequence from a position.
    Tape,
}

// the state file (`solstice_formats::state`): the variant's index, in this order
solstice_formats::state_enum!(UnitKind { Disk, Optical, Tape });

/// The length of the `0x0200` Report Status record.
pub const STATUS_LEN: usize = 4;

/// Every unit, whatever it is.
pub trait StorageUnit {
    fn kind(&self) -> UnitKind;
    /// The four bytes `0x0200` Report Status answers with.
    fn status(&self) -> [u8; STATUS_LEN];
    /// For traces and the topology report.
    fn describe(&self) -> String;

    /// The unit's state, for the machine's state file: its position and what it holds that a
    /// unit rebuilt from the declaration would not; a medium or image only by reference.  A unit
    /// that does not say how is refused by name.
    fn save_state(&self, _w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        Err(solstice_formats::state::StateError::new(format!("the unit '{}' cannot be saved", self.describe())))
    }

    /// The state [`StorageUnit::save_state`] wrote, read over a unit built as the saved one was.
    fn load_state(&mut self, _r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        Err(solstice_formats::state::StateError::new(format!("the unit '{}' cannot be loaded", self.describe())))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskGeometry {
    pub sectors: u64,
    /// 520 = 8 + 512 (the header carries the tags).
    pub sector_size: usize,
    pub header_bytes: usize,
}

impl DiskGeometry {
    pub fn data_bytes(&self) -> usize {
        self.sector_size - self.header_bytes
    }
}

/// A run of sectors, de-interleaved the way the reply wants them: all the
/// headers, then all the data (the two-buffer-list form).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Sectors {
    pub headers: Vec<u8>,
    pub data: Vec<u8>,
}

pub trait DiskUnit: StorageUnit {
    /// A snapshot was taken: an image-backed unit starts a new generation at its next write.
    fn snapshot_epoch(&mut self) {}

    /// The disk as it stands kept in its image's snapshot table under `name` (or `name-2`,
    /// `name-3`, ... when the table has that name already): the name it took, or `None` when
    /// the unit keeps none -- no image, a raw one, or one it does not write (an overlay's).
    fn snapshot_image(&mut self, _name: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// The snapshot `name` dropped from the image's table, the clusters only it held released
    /// (a snapshot that failed partway undone, a package that is gone collected).  A unit that
    /// keeps none has none to drop.
    fn snapshot_drop(&mut self, _name: &str) -> Result<(), String> {
        Ok(())
    }

    /// Why the image's snapshot table cannot be changed now -- the image is only read, under
    /// the debugger's overlay -- or `None` when it can (or the unit keeps none).
    fn snapshot_table_fixed(&self) -> Option<String> {
        None
    }

    /// The names in the image's snapshot table, for a unit that keeps snapshots there.
    fn snapshot_names(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// The bytes of guest data the image's snapshots hold that the disk as it stands does not:
    /// what the snapshot table pins in the host file.  `None` for a unit that keeps none.
    fn snapshot_pinned(&mut self) -> Option<u64> {
        None
    }

    /// The bytes of guest data only the image's snapshots `names` hold -- neither the disk as it
    /// stands nor another snapshot does: what dropping them would release.  `None` for a unit
    /// that keeps none.
    fn snapshot_pinned_by(&mut self, _names: &[String]) -> Option<u64> {
        None
    }

    /// Writes go to `overlay` from now on and the image is never written again (the
    /// debugger's checkpoints, [`crate::cow`]); refused, saying why, by a unit with no image
    /// it writes through or of another size.
    fn attach_overlay(&mut self, _overlay: crate::cow::Overlay) -> Result<(), String> {
        Err("the unit has no image to overlay".to_string())
    }

    /// The images `init --from` wrote for the resume about to be read, each the disk the
    /// snapshot kept or carried (the resume's manifest has checked that each still is) with the
    /// image the state names for that disk: a unit over one of them takes the state's disk
    /// only when the state names that image for it.
    fn resume_on(&mut self, _made: &[(std::path::PathBuf, String)]) {}

    /// The path the unit's saved state names its image by: the image it stands on, or -- a
    /// resumed unit on an image `init --from` wrote -- the one the state it was read from named.
    fn state_image(&self) -> Option<String> {
        None
    }

    /// The image the unit reads and writes, when it has one.
    fn image_path(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// The overlay taken off again (a checkpoint's first save failing partway): writes go to
    /// the image as before.  Returns it, when one was attached.
    fn detach_overlay(&mut self) -> Option<crate::cow::Overlay> {
        None
    }

    fn geometry(&self) -> DiskGeometry;
    fn read(&mut self, start: u64, count: usize) -> io::Result<Sectors>;
    fn write(&mut self, start: u64, sectors: &Sectors) -> io::Result<()>;
    /// `0x2101` Write Pattern Byte / `0x0500` Format: fill with one byte.
    fn write_pattern(&mut self, start: u64, count: usize, byte: u8) -> io::Result<()>;
    /// Write with skip mask (`0x2401` / `0x2481`).
    ///
    /// The shape is NOT one mask byte per sector: the mask is one byte **per
    /// PAGE of 8 sectors** starting at page `start / 8` — `0xff` = the page is in
    /// the I/O, `0x00` = skipped — and the DATA-OUT carries **only the selected
    /// pages, packed in mask order** (`count * 8` header bytes then `count * 512`
    /// data bytes, where `count = selected_pages * 8`).  A caller that passes the
    /// unpacked buffer would write the wrong sectors from the wrong offsets.
    ///
    /// Anything else — a mask byte that is neither `0x00` nor `0xff`, a packed
    /// buffer that is not exactly `selected * 8` whole sectors — is a shape we
    /// have not decoded, and this returns `InvalidData` rather than performing a
    /// partial write: never answer a request we cannot decode.
    fn write_skip_mask(&mut self, start: u64, mask: &[u8], packed: &Sectors) -> io::Result<()> {
        let g = self.geometry();
        let per_page = 4096 / g.data_bytes().max(1);
        if mask.is_empty() || mask.len() > 32 || per_page == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("skip mask of {} byte(s) is outside 1..=32", mask.len()),
            ));
        }
        if let Some(bad) = mask.iter().find(|m| **m != 0x00 && **m != 0xff) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("undecoded skip-mask byte {bad:#04x}: only 0x00 and 0xff are decoded"),
            ));
        }
        let selected: Vec<usize> = mask.iter().enumerate().filter(|(_, m)| **m == 0xff).map(|(i, _)| i).collect();
        let want = selected.len() * per_page;
        if packed.headers.len() != want * g.header_bytes || packed.data.len() != want * g.data_bytes() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "skip-write DATA-OUT is {}+{} bytes for {} selected page(s); {} sector(s) need {}+{}",
                    packed.headers.len(),
                    packed.data.len(),
                    selected.len(),
                    want,
                    want * g.header_bytes,
                    want * g.data_bytes()
                ),
            ));
        }
        for (nth, page) in selected.iter().enumerate() {
            let h = nth * per_page * g.header_bytes;
            let d = nth * per_page * g.data_bytes();
            self.write(
                start + (*page * per_page) as u64,
                &Sectors {
                    headers: packed.headers[h..h + per_page * g.header_bytes].to_vec(),
                    data: packed.data[d..d + per_page * g.data_bytes()].to_vec(),
                },
            )?;
        }
        Ok(())
    }

    /// `0x2101` Write Pattern Byte and `0x0500` Format use `count == 0` to mean
    /// "from `start` to the end of the unit".
    /// Resolving it is the CONTROLLER's block decode; this helper is here so
    /// both spell it the same way.
    fn pattern_count(&self, start: u64, count: u64) -> usize {
        if count == 0 {
            self.geometry().sectors.saturating_sub(start) as usize
        } else {
            count as usize
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpticalGeometry {
    pub blocks: u64,
    /// 2048.
    pub block_size: usize,
    pub media_present: bool,
}

pub trait OpticalUnit: StorageUnit {
    fn geometry(&self) -> OpticalGeometry;
    fn read(&mut self, lba: u64, count: usize) -> io::Result<Vec<u8>>;
    /// Change the disc.  Nothing is pushed at the guest: the LIC finds out the
    /// next time it asks, which is what a real drive does.
    fn mount(&mut self, path: Option<&std::path::Path>) -> io::Result<()>;
    /// The disc image in the drive, when there is one: what the tray carries out on an eject
    /// the guest commands, to carry back in on its load.
    fn medium(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// The `0x0200` record to answer with; answering may advance the unit's state.
    fn report_status(&mut self) -> [u8; STATUS_LEN] {
        self.status()
    }
    /// Any command other than Report Status: a disc that was loading is in.
    fn finish_loading(&mut self) {}
}

/// What the tape unit tells the controller about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapeGeometry {
    /// The longest block the drive writes: 28,672 bytes (56 x 512) on the
    /// 6382-001, MEASURED as the largest block on a save tape it wrote.
    pub max_block: usize,
    pub media_present: bool,
    pub write_protected: bool,
}

/// What one read did.  The unit reports; whether a short or long block is an
/// error is the controller's call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapeRead {
    /// A data record, and the tape is now past it.  `overlength` is `None`
    /// when `data` is the whole record, or `Some(true length)` when the record
    /// was longer than the caller's `max` and `data` is its first `max` bytes.
    Block { data: Vec<u8>, overlength: Option<usize> },
    /// A tape mark was read and passed over.
    Mark,
    /// Reading forward at the end of data: nothing was read, nothing moved.
    EndOfData,
    /// Reading backward at the beginning of tape: nothing was read, nothing moved.
    BeginningOfTape,
    /// No cartridge in the drive.
    NoMedia,
}

/// Why a space stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceStop {
    /// All `count` were spaced.
    Done,
    /// Spacing BLOCKS met a tape mark.  The tape is past the mark in the
    /// direction of travel (after it going forward, before it going backward),
    /// and the mark is not in `spaced`.
    MarkHit,
    /// Spacing forward reached the end of data.
    EndOfData,
    /// Spacing backward reached the beginning of tape.
    BeginningOfTape,
}

/// What one space did: how many blocks (or tape marks) it passed, and why it stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapeSpace {
    pub spaced: u64,
    pub stop: SpaceStop,
}

/// A sequential tape unit.  The position is a RECORD index: 0 is the
/// beginning of tape, and `records()` is the end of data.  A data record and a
/// tape mark each count as one record.
pub trait TapeUnit: StorageUnit {
    fn geometry(&self) -> TapeGeometry;
    /// Change the cartridge; `None` unloads.  Nothing is pushed at the guest:
    /// the LIC finds out the next time it asks, as with the optical.
    fn mount(&mut self, path: Option<&std::path::Path>) -> io::Result<()>;
    /// Read the record at the position and move past it; at most `max` bytes
    /// of a data record are returned.
    fn read_forward(&mut self, max: usize) -> io::Result<TapeRead>;
    /// Read the record before the position and move back over it.
    fn read_backward(&mut self, max: usize) -> io::Result<TapeRead>;
    /// Space `count` blocks (`files == false`) or tape marks (`files == true`),
    /// forward when positive and backward when negative.
    fn space(&mut self, count: i64, files: bool) -> io::Result<TapeSpace>;
    fn space_to_end_of_data(&mut self) -> io::Result<()>;
    fn rewind(&mut self) -> io::Result<()>;
    /// Rewind and eject: the drive is left with no cartridge.
    fn unload(&mut self) -> io::Result<()>;
    /// Write a data record at the position: everything from the position on is lost.
    fn write_block(&mut self, data: &[u8]) -> io::Result<()>;
    /// Write a tape mark at the position: everything from the position on is lost.
    fn write_mark(&mut self) -> io::Result<()>;
    /// Erase from the position to the end of the tape.
    fn erase(&mut self) -> io::Result<()>;
    fn position(&self) -> u64;
    fn records(&self) -> u64;
    fn at_bot(&self) -> bool;
    fn at_eod(&self) -> bool;
    fn write_protected(&self) -> bool;
    fn media_present(&self) -> bool;
    /// The six-character volume id from a VOL1 label at record 0, if there is one.
    fn volume(&self) -> Option<&str>;
}

// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(DiskGeometry { sectors, sector_size, header_bytes });
