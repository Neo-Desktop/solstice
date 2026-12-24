//! The System/38's diskette magazine drive as a machine directory keeps it: `storage/diskettes.json`
//! names, for each place that holds a diskette, the ImageDisk file (`.imd`) that diskette is.
//! The places are CPF's: a magazine's slots `M1.1`-`M1.10` and `M2.1`-`M2.10`, and the I/O slots
//! `S1`-`S3` (internally the drive's positions 1-23, the link loader's numbering).  The system
//! writes to the file itself; a file read-only on the host stops the run at its first write (the
//! drive has no write protect).  `storage/diskettes/` holds the diskettes made for the machine
//! ([`blank`]).
//!
//! `solstice media DIR --diskette load|eject` changes the file, on a stopped machine and on a
//! running one alike, and so does the QA runner's `diskette` lines; the boot reads it.

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use solstice_formats::ebcdic;
use solstice_formats::imd;
use solstice_formats::json;

/// The drive's state in the machine's `storage/`.
pub const DRIVE_FILE: &str = "diskettes.json";

/// The VOL1 label: the seventh 128-byte sector of cylinder 0 head 0; its volume ID, bytes 4-9.
const VOL1_AT: usize = 6 * 128;
const VOLUME: std::ops::Range<usize> = VOL1_AT + 4..VOL1_AT + 10;

/// A diskette in the drive: the position it is in and the file it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub position: u8,
    pub path: PathBuf,
}

/// The place position `position` (1-23) is: `M1.3`, `M2.3`, `S1`.
pub fn place(position: u8) -> String {
    match position {
        1..=20 => format!("M{}.{}", 1 + (position - 1) / 10, 1 + (position - 1) % 10),
        _ => format!("S{}", position.saturating_sub(20)),
    }
}

/// The position of the place `name` names (`M1.3`, `M2.3`, `S1`, with or without CPF's `*`).
pub fn position(name: &str) -> Option<u8> {
    let t = name.trim().trim_start_matches('*').to_ascii_uppercase();
    match t.split_once('.') {
        Some(("M1", n)) => n.parse::<u8>().ok().filter(|n| (1..=10).contains(n)),
        Some(("M2", n)) => n.parse::<u8>().ok().filter(|n| (1..=10).contains(n)).map(|n| n + 10),
        Some(_) => None,
        None => t.strip_prefix('S').and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=3).contains(n)).map(|n| n + 20),
    }
}

/// The diskettes the drive holds as `storage/diskettes.json` (in `storage`) names them, in
/// position order; none when there is no such file.  A relative path is the machine
/// directory's (the parent of `storage`).
pub fn held(storage: &Path) -> Result<Vec<Held>, String> {
    let file = storage.join(DRIVE_FILE);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let bad = |why: String| format!("{}: {why}", file.display());
    let v = json::parse(&text).map_err(|e| bad(e.to_string()))?;
    let o = v.as_object().ok_or_else(|| bad("not an object of places and files".to_string()))?;
    let base = storage.parent().unwrap_or(storage);
    let mut out = Vec::new();
    for (name, path) in o.iter() {
        let position = position(name).ok_or_else(|| bad(format!("{name}: not a place (M1.1-M1.10, M2.1-M2.10, S1-S3)")))?;
        let path = path.as_str().ok_or_else(|| bad(format!("{name}: its file is not a string")))?;
        out.push(Held { position, path: base.join(path) });
    }
    out.sort_by_key(|h| h.position);
    Ok(out)
}

/// `held` written as `storage/diskettes.json`, whole, through a temporary name beside it (a
/// relative path stays relative: the machine directory's).
pub fn save(storage: &Path, held: &[Held]) -> Result<(), String> {
    let mut sorted = held.to_vec();
    sorted.sort_by_key(|h| h.position);
    let mut o = json::Object::new();
    for h in &sorted {
        o.set(&place(h.position), h.path.display().to_string());
    }
    std::fs::create_dir_all(storage).map_err(|e| format!("{}: {e}", storage.display()))?;
    let to = storage.join(DRIVE_FILE);
    let tmp = storage.join(format!(".{DRIVE_FILE}.part{}", std::process::id()));
    std::fs::write(&tmp, json::Value::Object(o).dump_pretty(2) + "\n").map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &to).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", to.display())
    })
}

/// The drive's positions `positions` emptied and the files `put` placed (each at its
/// position; a relative path is the machine directory's), in `storage/diskettes.json`: what came
/// out.  Every file is read first, so a change
/// that cannot be made changes nothing.
pub fn change(storage: &Path, positions: RangeInclusive<u8>, put: &[(u8, PathBuf)]) -> Result<Vec<Held>, String> {
    let base = storage.parent().unwrap_or(storage);
    for (_, p) in put {
        read(&base.join(p))?;
        access(&base.join(p))?;
    }
    let (out, mut kept): (Vec<Held>, Vec<Held>) = held(storage)?.into_iter().partition(|h| positions.contains(&h.position));
    kept.extend(put.iter().map(|(position, path)| Held { position: *position, path: path.clone() }));
    save(storage, &kept)?;
    Ok(out)
}

/// A diskette file read: its raw image and its volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diskette {
    /// The VOL1 label's volume ID, blanks trimmed; empty when the image has none.
    pub volume: String,
    pub raw: Vec<u8>,
}

/// The diskette the ImageDisk file `from` is.  Refused when it is not one.
pub fn read(from: &Path) -> Result<Diskette, String> {
    let bytes = std::fs::read(from).map_err(|e| format!("{}: {e}", from.display()))?;
    if !imd::is_imd(&bytes) {
        return Err(format!("{}: not an ImageDisk file (a diskette is given as its .imd file)", from.display()));
    }
    let raw = imd::to_raw(&bytes).map_err(|e| format!("{}: {e}", from.display()))?;
    Ok(Diskette { volume: volume(&raw), raw })
}

/// Whether the system may write a diskette's file, as the drive finds it at the load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// It opens for writing, and its directory takes a new file (the temporary copy a write
    /// that grows the file is made through).
    Writable,
    /// It does not open for writing (its permissions, its owner, an ACL, a read-only mount):
    /// the system reads it, and its first write stops the run.
    ReadOnly,
}

/// Whether the file `path` opens for writing, found by opening it so (nothing is written).
/// Refused when it opens neither way, or when it is writable and its directory takes no new
/// file: a write that grows it could not be made safely there.
pub fn access(path: &Path) -> Result<Access, String> {
    if std::fs::OpenOptions::new().read(true).write(true).open(path).is_err() {
        return std::fs::File::open(path).map(|_| Access::ReadOnly).map_err(|e| format!("{}: {e}", path.display()));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let probe = path.with_file_name(format!(".{name}.probe{}", std::process::id()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            Ok(Access::Writable)
        }
        Err(e) => Err(format!(
            "{}: writable, but its directory takes no new file ({e}), and a write that grows the file is made through a copy beside it: move it to a directory you can write, or make it read-only to use it as it is",
            path.display()
        )),
    }
}

/// The volume ID the raw image's VOL1 label carries (the drive reads it there too), blanks
/// trimmed: empty when the image is too short for one, or when what is there is not a label's
/// text (a diskette never initialized holds X'00' bytes there).
pub fn volume(raw: &[u8]) -> String {
    let v = raw.get(VOLUME).map(ebcdic::cp037_decode).unwrap_or_default().trim().to_string();
    if v.chars().all(|c| c.is_ascii_graphic() && c != '/' && c != '\\') {
        v
    } else {
        String::new()
    }
}

/// A blank diskette in `format` written to `to` (refused when `to` exists): every sector zeros,
/// stored in full, so every write to it is in place; `stamp` is the header's date and time
/// (`DD/MM/YYYY HH:MM:SS`).
pub fn blank(to: &Path, format: imd::Format, stamp: &str) -> Result<(), String> {
    if to.exists() {
        return Err(format!("{}: already exists", to.display()));
    }
    let header = format!("IMD 1.18: {stamp}\r\nA blank IBM diskette, format {format}\r\n");
    std::fs::write(to, imd::blank(format, &header).encode()).map_err(|e| format!("{}: {e}", to.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A blank 2D diskette whose VOL1 label names `vol`, as an ImageDisk file.
    fn labeled(vol: &str) -> Vec<u8> {
        let mut img = imd::blank(imd::Format::TwoD512, "IMD 1.18: 01/01/2026 00:00:00\r\n");
        let mut s7 = vec![0x40; 128];
        s7[..4].copy_from_slice(&ebcdic::cp037_encode("VOL1").unwrap());
        s7[4..10].copy_from_slice(&ebcdic::cp037_encode(&format!("{vol:<6}")).unwrap());
        img.write_sector(0, 0, 7, &s7).unwrap();
        img.encode()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("solstice-s38-diskette-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("storage")).unwrap();
        dir
    }

    #[test]
    fn places_are_named_as_cpf_names_them() {
        for (p, name) in [(1, "M1.1"), (10, "M1.10"), (13, "M2.3"), (20, "M2.10"), (21, "S1"), (23, "S3")] {
            assert_eq!(place(p), name);
            assert_eq!(position(name), Some(p));
        }
        assert_eq!(position("*m2.3"), Some(13));
        for bad in ["M1", "M1.0", "M1.11", "M3.1", "S4", "S0", "x"] {
            assert_eq!(position(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_drive_file_names_each_place_and_its_file_and_a_change_replaces_only_its_places() {
        let dir = scratch("drive");
        let storage = dir.join("storage");
        assert_eq!(held(&storage).unwrap(), [], "no file: an empty drive");
        for v in ["SLV1A", "SLV1B", "SLV2A", "SAV"] {
            std::fs::write(dir.join(format!("{v}.imd")), labeled(v)).unwrap();
        }
        let put = [(1, dir.join("SLV1A.imd")), (2, dir.join("SLV1B.imd")), (11, dir.join("SLV2A.imd"))];
        assert_eq!(change(&storage, 1..=20, &put).unwrap(), []);
        let text = std::fs::read_to_string(storage.join(DRIVE_FILE)).unwrap();
        assert!(text.contains("\"M1.1\"") && text.contains("\"M2.1\""), "{text}");
        let out = change(&storage, 1..=10, &[(21, dir.join("SAV.imd"))]).unwrap();
        assert_eq!(out.iter().map(|h| h.position).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(held(&storage).unwrap().iter().map(|h| h.position).collect::<Vec<_>>(), [11, 21]);
        // a file that is not a diskette changes nothing
        std::fs::write(dir.join("raw.img"), vec![0u8; 512_512]).unwrap();
        assert!(change(&storage, 11..=11, &[(11, dir.join("raw.img"))]).unwrap_err().contains("not an ImageDisk file"));
        assert_eq!(held(&storage).unwrap().len(), 2);
        // a relative path is the machine directory's
        std::fs::write(storage.join(DRIVE_FILE), "{\"S2\": \"SAV.imd\"}").unwrap();
        assert_eq!(held(&storage).unwrap(), [Held { position: 22, path: dir.join("SAV.imd") }]);
        std::fs::write(storage.join(DRIVE_FILE), "{\"M9\": \"SAV.imd\"}").unwrap();
        assert!(held(&storage).unwrap_err().contains("not a place"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_diskette_is_read_from_its_imagedisk_file_with_its_volume() {
        let dir = scratch("read");
        std::fs::write(dir.join("a.imd"), labeled("SLV1A")).unwrap();
        let d = read(&dir.join("a.imd")).unwrap();
        assert_eq!((d.volume.as_str(), d.raw.len()), ("SLV1A", 1_177_344));
        assert!(read(&dir.join("none.imd")).is_err());
        std::fs::write(dir.join("b.imd"), b"IMD 1.18: broken").unwrap();
        assert!(read(&dir.join("b.imd")).is_err(), "a file that opens as ImageDisk and is not one");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A blank is never initialized: no label, as SAVSYS's INZDKT wants it.
    #[test]
    fn a_blank_diskette_is_made_in_its_format_and_has_no_label() {
        let dir = scratch("blank");
        let to = dir.join("blank.imd");
        blank(&to, imd::Format::TwoD1K, "01/01/2026 00:00:00").unwrap();
        let d = read(&to).unwrap();
        assert_eq!((d.raw.len(), d.volume.as_str()), (1_255_168, ""));
        assert!(blank(&to, imd::Format::One, "01/01/2026 00:00:00").unwrap_err().contains("already exists"));
        let mut slash = d.raw.clone();
        slash[VOLUME].copy_from_slice(&ebcdic::cp037_encode("A/B   ").unwrap());
        assert_eq!(volume(&slash), "", "a volume that is not a file name is no label");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file that opens for writing is writable when its directory takes a new file, and refused
    /// when it does not; one that does not open for writing is read-only.  The permission bits
    /// that make it so are the host's to set (`solstice_host::fs::set_mode`): a host that keeps
    /// none checks the writable file and the missing one only.
    #[test]
    fn a_files_access_is_found_by_opening_it() {
        use solstice_host::fs::set_mode;
        let dir = scratch("access");
        let f = dir.join("d.imd");
        blank(&f, imd::Format::One, "01/01/2026 00:00:00").unwrap();
        assert_eq!(access(&f).unwrap(), Access::Writable);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "the probe leaves nothing behind");
        if set_mode(&f, 0o444).is_ok() {
            assert_eq!(access(&f).unwrap(), Access::ReadOnly);
            set_mode(&f, 0o644).unwrap();
            set_mode(&dir, 0o555).unwrap();
            let refused = access(&f);
            set_mode(&dir, 0o755).unwrap();
            // root writes anywhere: the refusal holds for anyone else
            match refused {
                Ok(_) => eprintln!("the directory took a new file regardless (running as root?)"),
                Err(e) => assert!(e.contains("its directory takes no new file"), "{e}"),
            }
        }
        assert!(access(&dir.join("none.imd")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
