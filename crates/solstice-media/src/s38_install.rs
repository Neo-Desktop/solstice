//! The System/38's installation diskette, built from the CPF distribution tape: what CPF's own
//! SAVSYS writes for the alternate IPL, made before there is a system to write it.
//!
//! The alternate IPL (`boot --ipl 52`) loads the diskette in magazine position 1 through the
//! 72MD: its labels, then the first file, the load/dump stream of the genesis object (QGENESIST,
//! type X'19C1', whose templates make the first process, the user profile and the program
//! QINITT), and from that program the second file, the installer QINSTALL (type X'0201'), which
//! loads QSYS from the tape and runs the install.  Both objects are on the distribution tape,
//! in the save of QSYS that is its second file, each a load/dump stream of its own that begins
//! on a 512-byte boundary with X'FFFFFFFF' and the object's 30-character name.
//!
//! The diskette is laid out as the one SAVSYS writes (as read from one):
//!
//! * IBM's 2D format with 1K data sectors: cylinder 0 head 0 26 x 128 (the labels), cylinder 0
//!   head 1 26 x 256, cylinders 1-76 8 x 1024 on both heads (load/dump reads 1K sectors only);
//!   1,255,168 bytes;
//! * the label track: sectors 1-4 and 6 blank (80 blanks, 48 zeros), 5 `ERMAP`, 7 `VOL1` of
//!   volume `SAV` owned by `IBMSYSTEM38` with its `M`, `3` and `W` markers, 8 and 9 the `HDR1`
//!   of the two files `QFILE1.Q001` and `QFILE1.Q002`, 10-26 and every sector of head 1 the
//!   `DDR1` deleted-data record of an empty label slot;
//! * cylinder 1 the first file (the genesis object, which fits it), cylinder 2 on the second;
//!   every data sector neither file reaches holds the byte the diskette's initialization
//!   leaves, X'B7'.

use solstice_formats::ebcdic;
use solstice_formats::sna;

/// The label track's sector size and count.
const LABEL_SECTOR: usize = 128;
const LABEL_SECTORS: usize = 26;
/// Cylinder 0 head 1: 26 x 256.
const SIDE1_SECTOR: usize = 256;
/// The data cylinders: 1-76, 8 x 1024 a head.
const DATA_SECTOR: usize = 1024;
const DATA_PER_TRACK: usize = 8;
const DATA_CYLINDERS: usize = 76;
/// The byte an initialized, unwritten data sector holds.
const UNWRITTEN: u8 = 0xB7;
/// The volume id, its owner, and the two files.
const VOLUME: &str = "SAV";
const OWNER: &str = "IBMSYSTEM38";
const FILES: [&str; 2] = ["QFILE1.Q001", "QFILE1.Q002"];

/// The image's size in bytes.
pub const SIZE: usize = LABEL_SECTORS * LABEL_SECTOR + LABEL_SECTORS * SIDE1_SECTOR + DATA_CYLINDERS * 2 * DATA_PER_TRACK * DATA_SECTOR;

/// The two objects the diskette carries, by name, in the order of its files.
pub const OBJECTS: [&str; 2] = ["QGENESIST", "QINSTALL"];

/// A built diskette and what went onto it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Built {
    pub bytes: Vec<u8>,
    /// The two streams' lengths, in the order of [`OBJECTS`].
    pub streams: [usize; 2],
    /// How many objects the tape's save of QSYS holds.
    pub objects: usize,
}

// ---- the tape -------------------------------------------------------------------------------

/// A SIMH tape image's records in order: `None` a tape mark, `Some` a record's bytes.  Either
/// framing is read -- SIMH's, a pad byte after an odd-length record, or none -- each record
/// telling by the length word that closes it.
pub fn tape_records(tap: &[u8]) -> Result<Vec<Option<&[u8]>>, String> {
    let word = |at: usize| tap.get(at..at + 4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(w) = word(at) {
        if w == 0 {
            out.push(None);
            at += 4;
            continue;
        }
        if w == 0xFFFF_FFFF {
            break;
        }
        let n = (w & 0x00FF_FFFF) as usize;
        let data = tap.get(at + 4..at + 4 + n).ok_or_else(|| format!("a record of {n} bytes at {at:#x} runs past the end of the tape image"))?;
        // the closing word: after the data, or after the pad byte SIMH puts after odd data
        let close = [at + 4 + n, at + 4 + n + (n & 1)].into_iter().find(|&c| word(c) == Some(w)).ok_or_else(|| {
            format!("the record of {n} bytes at {at:#x} is not closed by its length word: not a SIMH tape image")
        })?;
        out.push(Some(data));
        at = close + 4;
    }
    Ok(out)
}

/// A save tape's block as the load/dump stream holds it: expanded when it is SNA-compressed
/// into whole 512-byte pages, as it is itself otherwise.
pub fn block(record: &[u8]) -> Vec<u8> {
    match sna::expand(record) {
        Some(d) if !d.is_empty() && d.len() % 512 == 0 => d,
        _ => record.to_vec(),
    }
}

/// The save of QSYS: the distribution tape's second file, its data records (not its 80-byte
/// labels) between the fourth and fifth tape marks, each block expanded, laid end to end.
pub fn qsys_save(tap: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut marks = 0;
    for r in tape_records(tap)? {
        match r {
            None => {
                marks += 1;
                if marks > 4 {
                    break;
                }
            }
            Some(data) if marks == 4 && data.len() != 80 => out.extend_from_slice(&block(data)),
            Some(_) => {}
        }
    }
    if marks < 4 {
        return Err(format!("the tape has {marks} tape mark(s) and no second file: not a CPF distribution tape"));
    }
    if out.is_empty() {
        return Err("the tape's second file holds no data records".to_string());
    }
    Ok(out)
}

/// Whether `b` is a character of an object's name: a letter, a digit, `$`, `#` or `@`; `first`
/// allows nothing more, the rest a blank, `.` and `_` too.
fn name_byte(b: u8, first: bool) -> bool {
    matches!(b, 0xC1..=0xE9 | 0xF0..=0xF9 | 0x5B | 0x7B | 0x7C) || (!first && matches!(b, 0x40 | 0x4B | 0x6D))
}

/// The objects of a save's stream: each begins on a 512-byte boundary with X'FFFFFFFF' and its
/// 30-character name; (offset, name) in order.
pub fn objects(save: &[u8]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for at in (0..save.len()).step_by(512) {
        let Some(head) = save.get(at..at + 34) else { break };
        if head[..4] == [0xFF; 4] && name_byte(head[4], true) && head[5..34].iter().all(|&b| name_byte(b, false)) {
            out.push((at, ebcdic::cp037_decode(&head[4..34]).trim().to_string()));
        }
    }
    out
}

/// The load/dump stream of the object `name` in `save`: from its start to the next object's.
pub fn object_stream<'a>(save: &'a [u8], objs: &[(usize, String)], name: &str) -> Option<&'a [u8]> {
    let i = objs.iter().position(|(_, n)| n == name)?;
    let end = objs.get(i + 1).map_or(save.len(), |(o, _)| *o);
    Some(&save[objs[i].0..end])
}

// ---- the diskette ---------------------------------------------------------------------------

fn ebc(text: &str, n: usize) -> Vec<u8> {
    let mut b = ebcdic::cp037_encode(text).unwrap_or_default();
    b.resize(n, 0x40);
    b
}

/// A data sector's address as the labels write it, `CCHRR`, from its index `k` counted from
/// cylinder 1 head 0 sector 1.
fn address(k: usize) -> String {
    format!("{:02}{}{:02}", 1 + k / (2 * DATA_PER_TRACK), (k / DATA_PER_TRACK) % 2, k % DATA_PER_TRACK + 1)
}

/// The byte offset of data sector `k`.
fn data_offset(k: usize) -> usize {
    LABEL_SECTORS * LABEL_SECTOR + LABEL_SECTORS * SIDE1_SECTOR + k * DATA_SECTOR
}

/// A file's HDR1 label: its name, block length 1024, its extent from data sector `first`
/// over `sectors` sectors (BOE, the physical record code 3 = 1024, EOE), flag `U`, `E`, the
/// creation date, the record length, the expiration 999999, the EOD after the extent, and the
/// owner.
fn hdr1(name: &str, first: usize, sectors: usize, created: &str) -> Vec<u8> {
    let mut l = ebc("", LABEL_SECTOR);
    let put = |l: &mut Vec<u8>, at: usize, text: &str| l[at..at + text.len()].copy_from_slice(&ebc(text, text.len()));
    put(&mut l, 0, "HDR1");
    put(&mut l, 5, name);
    put(&mut l, 22, "01024");
    put(&mut l, 28, &address(first));
    put(&mut l, 33, "3");
    put(&mut l, 34, &address(first + sectors - 1));
    put(&mut l, 39, "U");
    put(&mut l, 43, "E");
    put(&mut l, 47, created);
    put(&mut l, 53, "1024");
    put(&mut l, 66, "999999");
    put(&mut l, 74, &address(first + sectors));
    put(&mut l, 95, OWNER);
    l
}

/// The diskette: `genesis` on cylinder 1 and `installer` from cylinder 2, under the labels;
/// `created` is the creation date the HDR1s carry, `YYMMDD`.
pub fn build(genesis: &[u8], installer: &[u8], created: &str) -> Result<Vec<u8>, String> {
    if created.len() != 6 || !created.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("the creation date {created:?} is not YYMMDD"));
    }
    let sectors = |n: usize| (n + DATA_SECTOR - 1) / DATA_SECTOR;
    let (g, i) = (sectors(genesis.len()), sectors(installer.len()));
    if g > 2 * DATA_PER_TRACK {
        return Err(format!("the genesis object's stream ({} bytes) does not fit cylinder 1", genesis.len()));
    }
    let installer_first = 2 * DATA_PER_TRACK;
    if installer_first + i > DATA_CYLINDERS * 2 * DATA_PER_TRACK {
        return Err(format!("the installer's stream ({} bytes) does not fit cylinders 2-76", installer.len()));
    }
    let mut img = vec![0u8; SIZE];
    // the label track
    let mut blank = ebc("", 80);
    blank.resize(LABEL_SECTOR, 0);
    let ddr1 = ebc("DDR1", LABEL_SECTOR);
    for s in 1..=LABEL_SECTORS {
        let at = (s - 1) * LABEL_SECTOR;
        let sector = match s {
            5 => ebc("ERMAP", LABEL_SECTOR),
            7 => {
                let mut v = ebc("VOL1", LABEL_SECTOR);
                v[4..4 + VOLUME.len()].copy_from_slice(&ebc(VOLUME, VOLUME.len()));
                v[24..24 + OWNER.len()].copy_from_slice(&ebc(OWNER, OWNER.len()));
                v[71] = 0xD4; // M
                v[75] = 0xF3; // 3
                v[79] = 0xE6; // W
                v
            }
            8 => hdr1(FILES[0], 0, g, created),
            9 => hdr1(FILES[1], installer_first, i, created),
            1..=4 | 6 => blank.clone(),
            _ => ddr1.clone(),
        };
        img[at..at + LABEL_SECTOR].copy_from_slice(&sector);
    }
    // cylinder 0 head 1: the deleted-data record twice a sector
    let side1 = LABEL_SECTORS * LABEL_SECTOR;
    for s in 0..LABEL_SECTORS {
        let at = side1 + s * SIDE1_SECTOR;
        img[at..at + LABEL_SECTOR].copy_from_slice(&ddr1);
        img[at + LABEL_SECTOR..at + SIDE1_SECTOR].copy_from_slice(&ddr1);
    }
    // the data cylinders: initialized, then the two streams
    let data = data_offset(0);
    img[data..].fill(UNWRITTEN);
    for (first, stream) in [(0, genesis), (installer_first, installer)] {
        let at = data_offset(first);
        let n = sectors(stream.len()) * DATA_SECTOR;
        img[at..at + n].fill(0);
        img[at..at + stream.len()].copy_from_slice(stream);
    }
    Ok(img)
}

/// The diskette from the distribution tape `tap`: the two objects lifted from its save of QSYS
/// and laid out by [`build`].
pub fn from_tape(tap: &[u8], created: &str) -> Result<Built, String> {
    let save = qsys_save(tap)?;
    let objs = objects(&save);
    let mut streams = [&save[..0]; 2];
    for (k, name) in OBJECTS.iter().enumerate() {
        streams[k] = object_stream(&save, &objs, name).ok_or_else(|| format!("{name} is not among the {} objects of the tape's save of QSYS", objs.len()))?;
    }
    let bytes = build(streams[0], streams[1], created)?;
    Ok(Built { bytes, streams: [streams[0].len(), streams[1].len()], objects: objs.len() })
}

/// The diskette from the tape image at `tap_path`, written to `out` as its ImageDisk file
/// (whole, through a temporary name beside it; `stamp` is the file header's date and time,
/// `DD/MM/YYYY HH:MM:SS`): what went onto it.
pub fn write_from_tape(tap_path: &std::path::Path, out: &std::path::Path, created: &str, stamp: &str) -> Result<Built, String> {
    let tap = std::fs::read(tap_path).map_err(|e| format!("{}: {e}", tap_path.display()))?;
    let built = from_tape(&tap, created)?;
    let header = format!("IMD 1.18: {stamp}\r\nThe System/38's installation diskette, made from {}\r\n", tap_path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
    let file = solstice_formats::imd::from_raw(solstice_formats::imd::Format::TwoD1K, &built.bytes, &header)?.encode();
    let tmp = out.with_extension(format!("part{}", std::process::id()));
    std::fs::write(&tmp, &file).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", out.display())
    })?;
    Ok(built)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(s: &str) -> Vec<u8> {
        ebcdic::cp037_encode(s).unwrap()
    }

    /// An object as the save holds it: X'FFFFFFFF', the 30-character name, then its bytes, on
    /// 512-byte pages.
    fn object(name: &str, body: &[u8]) -> Vec<u8> {
        let mut o = vec![0xFF; 4];
        o.extend(ebc(name, 30));
        o.extend_from_slice(body);
        o.resize((o.len() + 511) / 512 * 512, 0);
        o
    }

    /// A tape of a record, then the framing under test.
    fn tap(records: &[Option<&[u8]>], padded: bool) -> Vec<u8> {
        let mut t = Vec::new();
        for r in records {
            match r {
                None => t.extend_from_slice(&[0; 4]),
                Some(d) => {
                    let w = (d.len() as u32).to_le_bytes();
                    t.extend_from_slice(&w);
                    t.extend_from_slice(d);
                    if padded && d.len() % 2 == 1 {
                        t.push(0);
                    }
                    t.extend_from_slice(&w);
                }
            }
        }
        t.extend_from_slice(&[0xFF; 4]);
        t
    }

    #[test]
    fn a_tape_image_is_read_in_either_framing() {
        let recs: [Option<&[u8]>; 4] = [Some(b"abc"), None, Some(b"de"), Some(b"f")];
        for padded in [false, true] {
            let image = tap(&recs, padded);
            assert_eq!(tape_records(&image).unwrap(), recs.to_vec(), "padded {padded}");
        }
        assert!(tape_records(&[9, 0, 0, 0, 1, 2]).unwrap_err().contains("past the end"));
        assert!(tape_records(&[1, 0, 0, 0, 1, 2, 0, 0, 0]).unwrap_err().contains("not closed"));
    }

    #[test]
    fn a_compressed_block_of_whole_pages_is_expanded_and_another_left_alone() {
        // 8 x (63 copies of X'C1', then one literal X'C1') = 512 bytes
        let page: Vec<u8> = [0xFF, 0xC1, 0x01, 0xC1].repeat(8);
        assert_eq!(block(&page), vec![0xC1; 512]);
        assert_eq!(block(b"raw bytes"), b"raw bytes".to_vec(), "not compressed: as it is");
        assert_eq!(block(&[0xC2, 0xC1]), vec![0xC2, 0xC1], "compressed, but not to whole pages: as it is");
    }

    #[test]
    fn the_objects_of_a_save_are_found_on_their_pages_and_lifted_whole() {
        let a = object("QGENESIST", &[1; 700]);
        let b = object("QINSTALL", &[2; 100]);
        let c = object("Z.LAST_ONE", &[3; 10]);
        let save = [a.clone(), b.clone(), c.clone()].concat();
        let objs = objects(&save);
        assert_eq!(objs, [(0, "QGENESIST".to_string()), (1024, "QINSTALL".to_string()), (1536, "Z.LAST_ONE".to_string())]);
        assert_eq!(object_stream(&save, &objs, "QGENESIST"), Some(&a[..]));
        assert_eq!(object_stream(&save, &objs, "Z.LAST_ONE"), Some(&c[..]), "the last runs to the end");
        assert_eq!(object_stream(&save, &objs, "NOPE"), None);
        let mut off = save.clone();
        off.insert(0, 0);
        assert!(objects(&off).is_empty(), "an object off its page boundary is not one");
    }

    #[test]
    fn the_diskette_carries_the_labels_and_the_two_files_where_savsys_puts_them() {
        let genesis = vec![0x11; 9000];
        let installer = vec![0x22; 20_000];
        let img = build(&genesis, &installer, "261027").unwrap();
        assert_eq!(img.len(), SIZE);
        let sector = |s: usize| &img[(s - 1) * 128..s * 128];
        assert_eq!(&sector(1)[..80], &e(&" ".repeat(80))[..]);
        assert_eq!(&sector(1)[80..], &[0u8; 48][..]);
        assert_eq!(sector(5), &ebc("ERMAP", 128)[..]);
        let vol1 = sector(7);
        assert_eq!(&vol1[..7], &e("VOL1SAV")[..]);
        assert_eq!(&vol1[24..35], &e("IBMSYSTEM38")[..]);
        assert_eq!((vol1[71], vol1[75], vol1[79]), (0xD4, 0xF3, 0xE6));
        let text = |b: &[u8]| ebcdic::cp037_decode(b);
        assert_eq!(text(sector(8)).trim_end(), "HDR1 QFILE1.Q001      01024 01001301101U   E   2610271024         999999  01102                IBMSYSTEM38");
        assert_eq!(text(sector(9)).trim_end(), "HDR1 QFILE1.Q002      01024 02001303004U   E   2610271024         999999  03005                IBMSYSTEM38");
        assert_eq!(sector(10), &ebc("DDR1", 128)[..]);
        assert_eq!(sector(26), &ebc("DDR1", 128)[..]);
        let side1 = &img[26 * 128..26 * 128 + 256];
        assert_eq!(side1, &[ebc("DDR1", 128), ebc("DDR1", 128)].concat()[..]);
        let data = 26 * 128 + 26 * 256;
        assert_eq!(&img[data..data + 9000], &genesis[..]);
        assert!(img[data + 9000..data + 9 * 1024].iter().all(|&b| b == 0), "the stream's last sector is padded with zeros");
        assert!(img[data + 9 * 1024..data + 16 * 1024].iter().all(|&b| b == UNWRITTEN), "cylinder 1's rest as initialized");
        let cyl2 = data + 16 * 1024;
        assert_eq!(&img[cyl2..cyl2 + 20_000], &installer[..]);
        assert!(img[cyl2 + 20 * 1024..].iter().all(|&b| b == UNWRITTEN));
        assert!(build(&genesis, &installer, "2026").unwrap_err().contains("YYMMDD"));
        assert!(build(&vec![0; 17 * 1024], &installer, "261027").unwrap_err().contains("fit cylinder 1"));
        assert!(build(&genesis, &vec![0; 76 * 16 * 1024], "261027").unwrap_err().contains("fit cylinders 2-76"));
    }

    #[test]
    fn a_tape_with_the_two_objects_makes_the_diskette() {
        let hdr = vec![0x40; 80];
        let a = object("QGENESIST", &[1; 100]);
        let b = object("QINSTALL", &[2; 600]);
        // the volume and file labels, file 1, its trailer labels, file 2's labels, file 2 (the save)
        let records: Vec<Option<&[u8]>> = vec![Some(&hdr), None, Some(b"file 1"), None, Some(&hdr), None, Some(&hdr), None, Some(&a), Some(&b), None];
        let built = from_tape(&tap(&records, true), "261027").unwrap();
        assert_eq!((built.streams, built.objects), ([512, 1024], 2));
        let data = 26 * 128 + 26 * 256;
        assert_eq!(&built.bytes[data..data + 512], &a[..]);
        assert_eq!(&built.bytes[data + 16 * 1024..data + 17 * 1024], &b[..]);
        let short: Vec<Option<&[u8]>> = vec![Some(&hdr), None, Some(b"x"), None];
        assert!(from_tape(&tap(&short, true), "261027").unwrap_err().contains("no second file"));
        let other: Vec<Option<&[u8]>> = vec![Some(&hdr), None, Some(b"x"), None, Some(&hdr), None, Some(&hdr), None, Some(&a), None];
        assert!(from_tape(&tap(&other, true), "261027").unwrap_err().contains("QINSTALL is not among the 1 objects"));
    }

    /// The diskette built from a distribution tape against the one SAVSYS wrote on an installed
    /// system: `SOLSTICE_CPF_TAPE` names the tape, `SOLSTICE_S38_SAVSYS_DISKETTE` the diskette
    /// image, and the test prints where they differ.
    #[test]
    #[ignore = "needs SOLSTICE_CPF_TAPE and SOLSTICE_S38_SAVSYS_DISKETTE"]
    fn the_built_diskette_against_the_one_savsys_wrote() {
        let (Ok(tape), Ok(disk)) = (std::env::var("SOLSTICE_CPF_TAPE"), std::env::var("SOLSTICE_S38_SAVSYS_DISKETTE")) else {
            eprintln!("SOLSTICE_CPF_TAPE and SOLSTICE_S38_SAVSYS_DISKETTE not set: skipped");
            return;
        };
        let want = std::fs::read(&disk).unwrap();
        let created = ebcdic::cp037_decode(&want[7 * 128 + 47..7 * 128 + 53]);
        let built = from_tape(&std::fs::read(&tape).unwrap(), &created).unwrap();
        if let Ok(out) = std::env::var("SOLSTICE_S38_BUILT_OUT") {
            std::fs::write(out, &built.bytes).unwrap();
        }
        assert_eq!(built.bytes.len(), want.len());
        let label = 26 * 128 + 26 * 256;
        let differ = |lo: usize, hi: usize| built.bytes[lo..hi].iter().zip(&want[lo..hi]).filter(|(a, b)| a != b).count();
        eprintln!("streams {:?} of {} objects; bytes differing: labels {}, cylinder 1 {}, cylinders 2-15 {}, cylinders 16-76 {}", built.streams, built.objects, differ(0, label), differ(label, label + 16 * 1024), differ(label + 16 * 1024, label + 15 * 16 * 1024), differ(label + 15 * 16 * 1024, SIZE));
        assert_eq!(differ(0, label), 0, "the labels are IBM's");
    }
}
