//! The 6320 optical unit: 2048-byte blocks over a disc image (ISO 9660 or
//! UDF), and a disc the operator can change while the machine runs.
//!
//! The command shapes are the controller's business; what is here is the unit:
//! how many blocks there are, what a block holds, and whether there is a disc at
//! all.
//!
//! **The unit carries one of the two ways a disc change reaches the guest.**
//! The LIC install's CPA2055 "load the next volume … 1=Continue" re-reads the
//! volume after the reply, and V4R4 to V5R1 learn of a change from the IOP's
//! `0x0381` Resource Alter (`solstice-iop::control`); a release that polls the
//! drive learns of it only from Report Status byte 0 bit `0x20`
//! ([`STATUS_NO_MEDIA`]) setting or clearing between two polls.  An operator's
//! change is one instant, so a disc goes in LOADING: the next Report Status sees
//! the empty drive ([`OpticalUnit::report_status`]), any other command the disc
//! ([`OpticalUnit::finish_loading`]).
//!
//! The things a change moves:
//!
//! * the bytes a `0x1001` read serves — the ISO itself, never a declaration;
//! * the block count `0x5c00` Read Optical Parameters reports at record+0x02
//!   (DERIVED: file size / block size);
//! * byte 0 of the `0x0200` Report Status record: bit `0x01` "media in the
//!   device", which the guest's get-parameters copies into the drive's state,
//!   while there is a disc, and bit `0x20` "no media" while there is none.
//!
//! The rest of the status record is a DECLARATION (`01000000` with a disc,
//! `20000000` without): its other consumers are not decoded, so every other bit
//! is zero and stays zero until one of them is.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use solstice_formats::disc;

use crate::traits::{OpticalGeometry, OpticalUnit, StorageUnit, UnitKind, STATUS_LEN};

/// DECLARED, and the ISO 9660 logical block size besides.
pub const BLOCK_SIZE: usize = 2048;

/// The primary volume descriptor lives at LBA 16 (ISO 9660).
pub const PVD_LBA: u64 = 16;

/// Media present, byte 0 bit `0x01`.
pub const STATUS_MEDIA_PRESENT: u8 = 0x01;

/// DECLARED: no media, byte 0 bit `0x20`.  Set while the drive is empty; a polling
/// guest takes it setting or clearing as a disc change.
pub const STATUS_NO_MEDIA: u8 = 0x20;

/// A 6320 optical drive.
#[derive(Debug)]
pub struct Optical6320 {
    path: Option<PathBuf>,
    media: Option<File>,
    blocks: u64,
    block_size: usize,
    /// The `0x0200` record; bits `0x01` and `0x20` of byte 0 are derived.  A disc
    /// in the tray with [`STATUS_NO_MEDIA`] still set is LOADING: the operator put it
    /// in, and the next Report Status is still to see the empty drive.
    status: [u8; STATUS_LEN],
    /// The volume identifier, for traces — `B2924_01` and friends.
    volume: Option<String>,
}

impl Default for Optical6320 {
    fn default() -> Self {
        Optical6320::empty()
    }
}

impl Optical6320 {
    /// A drive with no disc in it.
    pub fn empty() -> Optical6320 {
        Optical6320 {
            path: None,
            media: None,
            blocks: 0,
            block_size: BLOCK_SIZE,
            status: [STATUS_NO_MEDIA, 0, 0, 0],
            volume: None,
        }
    }

    /// A drive with a disc in it at boot.
    pub fn with_media(path: &Path) -> io::Result<Optical6320> {
        let mut d = Optical6320::empty();
        d.insert(Some(path))?;
        Ok(d)
    }

    /// Is this a disc image?  An ISO 9660 volume descriptor or a UDF volume
    /// recognition sequence at LBA 16, and a whole number of 2 KB blocks.  The
    /// check is the drive's, because the drive is the only place both paths —
    /// boot media and a hot swap — go through, and the message it produces ("is
    /// it still compressed?") is the one the operator needs.  The volume found
    /// is the disc's.
    pub fn is_disc(path: &Path) -> io::Result<disc::Volume> {
        let size = std::fs::metadata(path)?.len();
        let Some(volume) = disc::volume(&mut File::open(path)?)? else {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!(
                    "{}: no ISO 9660 or UDF volume descriptor at LBA 16 (is it still compressed?)",
                    path.display()
                ),
            ));
        };
        if size % BLOCK_SIZE as u64 != 0 {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("{}: size {size} is not a whole number of {BLOCK_SIZE}-byte blocks", path.display()),
            ));
        }
        Ok(volume)
    }

    /// The volume identifier (ISO 9660 or UDF) — `B2924_01` on the second
    /// install volume.
    pub fn volume_id(&self) -> Option<&str> {
        self.volume.as_deref()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// True while there is a disc in the drive.
    pub fn media_present(&self) -> bool {
        self.status[0] & STATUS_MEDIA_PRESENT != 0
    }

    /// True while a disc is in the tray and the next Report Status is still to see the
    /// empty drive ([`OpticalUnit::mount`]).
    pub fn loading(&self) -> bool {
        self.media.is_some() && !self.media_present()
    }

    /// Put `path` in the drive, or empty it: the bytes, the block count, the volume and
    /// byte 0 of the status, at once.  A refused file leaves the drive empty.
    fn insert(&mut self, path: Option<&Path>) -> io::Result<()> {
        // Close the old handle first, whatever happens next: the disc is out of
        // the drive the moment the operator asks for it.
        self.media = None;
        self.path = None;
        self.volume = None;
        self.blocks = 0;
        self.status[0] = (self.status[0] & !STATUS_MEDIA_PRESENT) | STATUS_NO_MEDIA;
        let Some(path) = path else {
            return Ok(()); // eject
        };
        let volume = Optical6320::is_disc(path)?;
        let size = std::fs::metadata(path)?.len();
        let f = File::open(path)?;
        self.volume = Some(volume.id);
        self.blocks = size / self.block_size.max(1) as u64;
        self.media = Some(f);
        self.path = Some(path.to_path_buf());
        self.status[0] = (self.status[0] & !STATUS_NO_MEDIA) | STATUS_MEDIA_PRESENT;
        Ok(())
    }
}

fn read_padded(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match f.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    for b in &mut buf[got..] {
        *b = 0;
    }
    Ok(got)
}

impl StorageUnit for Optical6320 {
    fn kind(&self) -> UnitKind {
        UnitKind::Optical
    }

    fn status(&self) -> [u8; STATUS_LEN] {
        self.status
    }

    fn describe(&self) -> String {
        match &self.path {
            Some(p) => format!(
                "6320 optical unit, {} (volume {}), {} blocks x {} B{}",
                p.display(),
                self.volume.as_deref().unwrap_or("?"),
                self.blocks,
                self.block_size,
                if self.loading() { " (loading)" } else { "" }
            ),
            None => "6320 optical unit, no media".to_string(),
        }
    }

    /// The disc by path (a disc changed since is re-opened from it), and the drive's status.
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        w.put(&self.path);
        w.u64(self.blocks);
        w.put(&self.block_size);
        w.put(&self.status);
        w.put(&self.volume);
        Ok(())
    }

    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let path: Option<std::path::PathBuf> = r.get()?;
        if path != self.path || (path.is_some() && self.media.is_none()) {
            self.insert(path.as_deref())
                .map_err(|e| r.error(&format!("the disc {:?} the state names cannot be opened: {e}", path)))?;
        }
        let blocks = r.u64()?;
        if blocks != self.blocks {
            return Err(r.error(&format!("the disc {:?} has {} blocks, {blocks} when it was saved", path, self.blocks)));
        }
        self.block_size = r.get()?;
        self.status = r.get()?;
        if self.media.is_none() {
            // an empty drive says no media, whatever the state holds
            self.status[0] = (self.status[0] & !STATUS_MEDIA_PRESENT) | STATUS_NO_MEDIA;
        }
        self.volume = r.get()?;
        Ok(())
    }
}

impl OpticalUnit for Optical6320 {
    fn geometry(&self) -> OpticalGeometry {
        OpticalGeometry {
            blocks: self.blocks,
            block_size: self.block_size,
            media_present: self.media_present(),
        }
    }

    /// `count` blocks from `lba`.  A read that runs off the end of the image is
    /// ZERO-PADDED, not refused; a read with no disc in the drive is refused.
    fn read(&mut self, lba: u64, count: usize) -> io::Result<Vec<u8>> {
        let need = count * self.block_size;
        let f = self.media.as_mut().ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                format!("6320 optical read of {count} block(s) at LBA {lba:#x}: no media in the drive"),
            )
        })?;
        let mut buf = vec![0u8; need];
        f.seek(SeekFrom::Start(lba * self.block_size as u64))?;
        read_padded(f, &mut buf)?;
        Ok(buf)
    }

    /// The operator's change.  An eject empties the drive; a disc goes in LOADING: the
    /// next Report Status sees the empty drive, any other command the disc.
    fn mount(&mut self, path: Option<&Path>) -> io::Result<()> {
        self.insert(path)?;
        if path.is_some() {
            self.status[0] = (self.status[0] & !STATUS_MEDIA_PRESENT) | STATUS_NO_MEDIA;
        }
        Ok(())
    }

    fn medium(&self) -> Option<PathBuf> {
        self.path.clone()
    }

    /// The record as answered; a loading disc is in from the next command on.
    fn report_status(&mut self) -> [u8; STATUS_LEN] {
        let st = self.status;
        self.finish_loading();
        st
    }

    fn finish_loading(&mut self) {
        if self.loading() {
            self.status[0] = (self.status[0] & !STATUS_NO_MEDIA) | STATUS_MEDIA_PRESENT;
        }
    }
}

// ------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("solstice-{tag}-{}-{nanos}-{n}.iso", std::process::id()))
    }

    /// The smallest ISO 9660 image the disc check accepts: `blocks` 2 KB blocks with a
    /// primary volume descriptor at LBA 16.  Block `fill` is filled with its
    /// own index byte so a read can name the block it got.
    fn fake_iso(path: &Path, blocks: u64, volume: &str) {
        let mut f = File::create(path).unwrap();
        for i in 0..blocks {
            let mut b = vec![(i & 0xff) as u8; BLOCK_SIZE];
            if i == PVD_LBA {
                b[0] = 1;
                b[1..6].copy_from_slice(b"CD001");
                let mut id = [b' '; 32];
                id[..volume.len()].copy_from_slice(volume.as_bytes());
                b[40..72].copy_from_slice(&id);
            }
            f.write_all(&b).unwrap();
        }
    }

    #[test]
    fn an_empty_drive_reports_media_absent_zero_blocks_and_refuses_a_read() {
        let mut d = Optical6320::empty();
        assert_eq!(d.kind(), UnitKind::Optical);
        assert_eq!(d.status(), [STATUS_NO_MEDIA, 0, 0, 0], "byte 0 bit 0x20: no media");
        let g = d.geometry();
        assert!(!g.media_present);
        assert_eq!(g.blocks, 0);
        assert_eq!(g.block_size, 2048);
        assert_eq!(d.read(0x10, 1).unwrap_err().kind(), ErrorKind::NotFound);
        assert!(d.describe().contains("no media"));
    }

    #[test]
    fn the_block_count_is_the_file_size_over_2048_and_the_status_bit_says_media_present() {
        let path = temp_path("blocks");
        fake_iso(&path, 20, "B2924_01");
        let d = Optical6320::with_media(&path).unwrap();
        assert_eq!(d.geometry().blocks, 20);
        assert_eq!(fs::metadata(&path).unwrap().len() / 2048, 20);
        assert_eq!(d.status(), [0x01, 0, 0, 0]);
        assert!(d.geometry().media_present);
        assert_eq!(d.volume_id(), Some("B2924_01"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_udf_disc_loads_and_is_named_by_its_primary_volume_descriptor() {
        let path = temp_path("udf");
        fs::write(&path, disc::udf_image(300, "UDFVOL01")).unwrap();
        let mut d = Optical6320::empty();
        d.mount(Some(&path)).unwrap();
        d.finish_loading();
        assert!(d.geometry().media_present);
        assert_eq!(d.geometry().blocks, 300);
        assert_eq!(d.volume_id(), Some("UDFVOL01"));
        assert_eq!(&d.read(17, 1).unwrap()[1..6], b"NSR03", "the bytes served are the image's");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_read_serves_the_iso_bytes_at_lba_times_2048() {
        let path = temp_path("read");
        fake_iso(&path, 20, "I_BASE_01");
        let mut d = Optical6320::with_media(&path).unwrap();
        let b = d.read(3, 2).unwrap();
        assert_eq!(b.len(), 2 * 2048);
        assert_eq!(b[0], 3, "block 3");
        assert_eq!(b[2048], 4, "block 4 follows it in one buffer");
        // the descriptor the LIC's readDirectory actually asks for
        let pvd = d.read(PVD_LBA, 1).unwrap();
        assert_eq!(&pvd[1..6], b"CD001");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_read_past_the_end_of_the_disc_is_zero_padded_rather_than_an_error() {
        let path = temp_path("past-end");
        fake_iso(&path, 20, "SHORT");
        let mut d = Optical6320::with_media(&path).unwrap();
        let b = d.read(19, 3).unwrap(); // one real block, two past the end
        assert_eq!(b.len(), 3 * 2048);
        assert_eq!(b[0], 19);
        assert_eq!(&b[2048..], vec![0u8; 2 * 2048].as_slice());
        // and a read entirely beyond it is all zeros, still not an error
        assert_eq!(d.read(1000, 1).unwrap(), vec![0u8; 2048]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn mounting_a_second_disc_changes_the_block_count_the_volume_and_the_bytes_read_back() {
        let first = temp_path("vol1");
        let second = temp_path("vol2");
        fake_iso(&first, 20, "I_BASE_01");
        fake_iso(&second, 40, "B2924_01");

        let mut d = Optical6320::with_media(&first).unwrap();
        assert_eq!(d.geometry().blocks, 20);
        assert_eq!(d.volume_id(), Some("I_BASE_01"));

        d.mount(Some(&second)).unwrap();
        d.finish_loading();
        assert_eq!(d.geometry().blocks, 40, "the new disc's size, not the old one's");
        assert_eq!(d.volume_id(), Some("B2924_01"));
        assert!(d.geometry().media_present);
        assert_eq!(d.read(30, 1).unwrap()[0], 30, "a block only the new disc has");
        let _ = fs::remove_file(&first);
        let _ = fs::remove_file(&second);
    }

    #[test]
    fn an_ejected_drive_reports_media_absent_zero_blocks_and_refuses_a_read() {
        let path = temp_path("eject");
        fake_iso(&path, 20, "I_BASE_01");
        let mut d = Optical6320::with_media(&path).unwrap();
        assert!(d.media_present());

        d.mount(None).unwrap();
        assert!(!d.media_present());
        assert_eq!(d.status()[0] & 0x01, 0, "bit 0x01 of byte 0 is the decoded consumer's flag");
        assert_eq!(d.report_status(), [STATUS_NO_MEDIA, 0, 0, 0], "and every Report Status says no media");
        assert_eq!(d.report_status(), [STATUS_NO_MEDIA, 0, 0, 0]);
        assert_eq!(d.geometry().blocks, 0);
        assert!(d.path().is_none());
        assert_eq!(d.read(0x10, 1).unwrap_err().kind(), ErrorKind::NotFound);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_disc_put_in_over_another_shows_the_next_report_status_the_empty_drive_once() {
        let first = temp_path("swap1");
        let second = temp_path("swap2");
        fake_iso(&first, 20, "B2924_01");
        fake_iso(&second, 40, "B2924_02");
        let mut d = Optical6320::with_media(&first).unwrap();
        assert_eq!(d.report_status(), [STATUS_MEDIA_PRESENT, 0, 0, 0]);

        d.mount(Some(&second)).unwrap();
        assert!(d.loading(), "the new disc is in the tray, not yet in the drive");
        assert_eq!(d.volume_id(), Some("B2924_02"), "the new disc is in the tray");
        assert_eq!(d.report_status(), [STATUS_NO_MEDIA, 0, 0, 0], "the change passes through the empty drive");
        assert!(!d.loading());
        assert_eq!(d.report_status(), [STATUS_MEDIA_PRESENT, 0, 0, 0], "and the next one finds the new disc");
        assert_eq!(d.geometry().blocks, 40);
        assert_eq!(d.read(30, 1).unwrap()[0], 30);
        let _ = fs::remove_file(&first);
        let _ = fs::remove_file(&second);
    }

    #[test]
    fn finish_loading_puts_a_loading_disc_in() {
        let first = temp_path("swap3");
        let second = temp_path("swap4");
        fake_iso(&first, 20, "B2924_01");
        fake_iso(&second, 40, "B2924_02");
        let mut d = Optical6320::with_media(&first).unwrap();
        d.mount(Some(&second)).unwrap();
        d.finish_loading();
        assert!(d.geometry().media_present);
        assert_eq!(d.report_status(), [STATUS_MEDIA_PRESENT, 0, 0, 0], "no empty drive left to show");
        let _ = fs::remove_file(&first);
        let _ = fs::remove_file(&second);
    }

    #[test]
    fn a_disc_put_into_an_empty_drive_loads_too() {
        // an eject and a load between two polls: the poll after them still sees the change
        let path = temp_path("into-empty");
        fake_iso(&path, 20, "B2924_01");
        let mut d = Optical6320::empty();
        d.mount(Some(&path)).unwrap();
        assert!(d.loading());
        assert_eq!(d.report_status(), [STATUS_NO_MEDIA, 0, 0, 0]);
        assert_eq!(d.report_status(), [STATUS_MEDIA_PRESENT, 0, 0, 0]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn an_eject_while_loading_leaves_the_drive_empty() {
        let first = temp_path("ejl1");
        let second = temp_path("ejl2");
        fake_iso(&first, 20, "B2924_01");
        fake_iso(&second, 40, "B2924_02");
        let mut d = Optical6320::with_media(&first).unwrap();
        d.mount(Some(&second)).unwrap();
        d.mount(None).unwrap();
        assert!(!d.loading());
        assert_eq!(d.report_status(), [STATUS_NO_MEDIA, 0, 0, 0]);
        assert_eq!(d.report_status(), [STATUS_NO_MEDIA, 0, 0, 0]);
        let _ = fs::remove_file(&first);
        let _ = fs::remove_file(&second);
    }

    #[test]
    fn two_loads_before_a_poll_show_the_empty_drive_once_then_the_second_disc() {
        let first = temp_path("two1");
        let second = temp_path("two2");
        let third = temp_path("two3");
        fake_iso(&first, 20, "B2924_01");
        fake_iso(&second, 40, "B2924_02");
        fake_iso(&third, 30, "D2924_01");
        let mut d = Optical6320::with_media(&first).unwrap();
        d.mount(Some(&second)).unwrap();
        d.mount(Some(&third)).unwrap();
        assert_eq!(d.report_status(), [STATUS_NO_MEDIA, 0, 0, 0]);
        assert_eq!(d.report_status(), [STATUS_MEDIA_PRESENT, 0, 0, 0]);
        assert_eq!(d.volume_id(), Some("D2924_01"));
        assert_eq!(d.geometry().blocks, 30);
        for p in [first, second, third] {
            let _ = fs::remove_file(p);
        }
    }

    #[test]
    fn a_refused_file_over_another_disc_leaves_the_drive_empty_and_not_loading() {
        let first = temp_path("ref1");
        let bad = temp_path("ref-bad");
        fake_iso(&first, 20, "B2924_01");
        File::create(&bad).unwrap().write_all(&[0u8; 64 * 1024]).unwrap();
        let mut d = Optical6320::with_media(&first).unwrap();
        assert_eq!(d.mount(Some(&bad)).unwrap_err().kind(), ErrorKind::InvalidData);
        assert!(!d.loading());
        assert_eq!(d.report_status(), [STATUS_NO_MEDIA, 0, 0, 0]);
        let _ = fs::remove_file(&first);
        let _ = fs::remove_file(&bad);
    }

    #[test]
    fn a_loading_drive_is_still_loading_after_a_save_and_a_load() {
        use solstice_formats::state::{Reader, Writer};
        let first = temp_path("state1");
        let second = temp_path("state2");
        fake_iso(&first, 20, "B2924_01");
        fake_iso(&second, 40, "B2924_02");
        let mut d = Optical6320::with_media(&first).unwrap();
        d.mount(Some(&second)).unwrap();
        let mut w = Writer::new();
        d.save_state(&mut w).unwrap();
        let saved = w.into_bytes();

        let mut back = Optical6320::with_media(&first).unwrap();
        let mut r = Reader::new(&saved, "optical");
        back.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert!(back.loading());
        assert_eq!(back.report_status(), [STATUS_NO_MEDIA, 0, 0, 0]);
        assert_eq!(back.report_status(), [STATUS_MEDIA_PRESENT, 0, 0, 0]);
        assert_eq!(back.volume_id(), Some("B2924_02"));
        let _ = fs::remove_file(&first);
        let _ = fs::remove_file(&second);
    }

    #[test]
    fn an_empty_drive_saved_before_it_said_no_media_says_it_once_loaded() {
        use solstice_formats::state::{Reader, Writer};
        // the empty drive's state as it was saved: no path, no blocks, a zero status
        let mut w = Writer::new();
        w.put(&None::<PathBuf>);
        w.u64(0);
        w.put(&BLOCK_SIZE);
        w.put(&[0u8; 4]);
        w.put(&None::<String>);
        let saved = w.into_bytes();
        let mut d = Optical6320::empty();
        let mut r = Reader::new(&saved, "optical");
        d.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(d.status(), [STATUS_NO_MEDIA, 0, 0, 0]);
    }

    #[test]
    fn a_file_without_an_iso_9660_or_udf_descriptor_is_refused_and_the_drive_stays_empty() {
        let path = temp_path("not-iso");
        File::create(&path).unwrap().write_all(&[0u8; 64 * 1024]).unwrap();
        let mut d = Optical6320::empty();
        let e = d.mount(Some(&path)).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidData);
        assert!(e.to_string().contains("still compressed"), "{e}");
        assert!(!d.media_present(), "a refused mount leaves the drive empty");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn an_image_that_is_not_a_whole_number_of_2048_byte_blocks_is_refused() {
        let path = temp_path("ragged");
        fake_iso(&path, 20, "RAGGED");
        // a truncated download: the descriptor is there, the tail is not
        let f = File::options().write(true).open(&path).unwrap();
        f.set_len(20 * 2048 - 7).unwrap();
        drop(f);
        let e = Optical6320::with_media(&path).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidData);
        assert!(e.to_string().contains("whole number"), "{e}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_missing_file_is_an_error_and_not_a_silently_empty_drive() {
        let mut d = Optical6320::empty();
        let missing = temp_path("absent");
        assert_eq!(d.mount(Some(&missing)).unwrap_err().kind(), ErrorKind::NotFound);
        assert!(!d.media_present());
    }
}
