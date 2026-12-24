//! A composed test reel: one standard-labeled file, `TEXT`, of 80-byte fixed-block records
//! holding lines of text in code page 037, written in the container the output name gives:
//! AWSTAPE for `.aws` ([`solstice_formats::tape`]), SIMH's `.tap` otherwise.  Nothing on it is
//! the system's.  It is the runner's own medium for proving that a guest reads a container
//! through its tape unit (`media NAME = built text-tape aws` in a pack; `solstice media
//! mk-text-tape OUT.aws` by hand).
//!
//! The labels are the standard tape labels a System/38 or an AS/400 reads (the layout the
//! systems' own save tapes carry): `VOL1` with the volume serial at columns 5-10 and the owner
//! at 38-51; `HDR1` with the file identifier at 5-21, the volume at 22-27, the section,
//! sequence and generation numbers, the creation date as ` yyddd` and the block count; `HDR2`
//! with the record format `F`, the block length and the record length; a tape mark; the data
//! blocks; a tape mark; `EOF1` and `EOF2` (the header labels again, the block count filled in);
//! and two tape marks.

use std::path::Path;

use solstice_formats::ebcdic;
use solstice_formats::tape as aws;

/// The volume serial, the file identifier and the owner the reel is labeled with.
pub const VOLUME: &str = "SOLTXT";
pub const FILE_ID: &str = "TEXT";
pub const OWNER: &str = "SOLSTICE";

/// The record and block lengths HDR2 declares: fixed 80-byte records, 100 to a block.
pub const RECORD: usize = 80;
pub const BLOCK: usize = 8000;

/// The lines the runner's reel carries.
pub fn default_lines() -> Vec<String> {
    ["SOLSTICE TEXT TAPE RECORD 1 OF 3", "THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG", "SOLSTICE TEXT TAPE RECORD 3 OF 3, THE LAST"]
        .map(String::from)
        .to_vec()
}

/// What `write` made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub bytes: usize,
    pub records: usize,
    pub blocks: usize,
    /// AWSTAPE, else SIMH.
    pub aws: bool,
}

/// An 80-byte label from its text, blank-padded, in code page 037.
fn label(text: &str) -> Result<Vec<u8>, String> {
    ebcdic::cp037_encode(&format!("{text:<80}")).map_err(|c| format!("the label {text:?} holds {c:?}, which code page 037 has not"))
}

/// The file's records: each line blank-padded to 80 bytes.
fn records(lines: &[String]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(lines.len() * RECORD);
    for l in lines {
        if l.chars().count() > RECORD {
            return Err(format!("the line {l:?} is longer than a record ({RECORD} characters)"));
        }
        out.extend(ebcdic::cp037_encode(&format!("{l:<80}")).map_err(|c| format!("the line {l:?} holds {c:?}, which code page 037 has not"))?);
    }
    Ok(out)
}

/// The image: the labeled file of `lines`, created ` yyddd` (`created`), in AWSTAPE form when
/// `aws`.  The records go `BLOCK / RECORD` to a block, the last block short.
pub fn image(lines: &[String], created: &str, aws: bool) -> Result<Vec<u8>, String> {
    if lines.is_empty() {
        return Err("no lines: a tape file of no records".to_string());
    }
    let data = records(lines)?;
    let blocks: Vec<&[u8]> = data.chunks(BLOCK).collect();
    let header = |tag: &str, count: usize| format!("{tag}{FILE_ID:<17}{VOLUME:<6}00010001000100{created:>6}{:>6}0{count:06}{OWNER:<13}", "99999");
    let vol1 = label(&format!("VOL1{VOLUME:<6}0{:26}{OWNER:<14}", ""))?;
    let hdr1 = label(&header("HDR1", 0))?;
    let hdr2 = label(&format!("HDR2F{BLOCK:05}{RECORD:05}30"))?;
    let eof1 = label(&header("EOF1", blocks.len()))?;
    let eof2 = label(&format!("EOF2F{BLOCK:05}{RECORD:05}30"))?;
    fn put(aws: bool, t: &mut Vec<u8>, prev: &mut u16, data: &[u8]) {
        if aws {
            t.extend_from_slice(&aws::Header::encode(data.len() as u16, *prev, aws::NEW | aws::END));
            t.extend_from_slice(data);
            *prev = data.len() as u16;
        } else {
            let n = (data.len() as u32).to_le_bytes();
            t.extend_from_slice(&n);
            t.extend_from_slice(data);
            if data.len() % 2 == 1 {
                t.push(0);
            }
            t.extend_from_slice(&n);
        }
    }
    fn mark(aws: bool, t: &mut Vec<u8>, prev: &mut u16) {
        if aws {
            t.extend_from_slice(&aws::Header::encode(0, *prev, aws::MARK));
            *prev = 0;
        } else {
            t.extend_from_slice(&[0; 4]);
        }
    }
    let mut t = Vec::new();
    let mut prev = 0u16;
    put(aws, &mut t, &mut prev, &vol1);
    put(aws, &mut t, &mut prev, &hdr1);
    put(aws, &mut t, &mut prev, &hdr2);
    mark(aws, &mut t, &mut prev);
    for b in &blocks {
        put(aws, &mut t, &mut prev, b);
    }
    mark(aws, &mut t, &mut prev);
    put(aws, &mut t, &mut prev, &eof1);
    put(aws, &mut t, &mut prev, &eof2);
    mark(aws, &mut t, &mut prev);
    mark(aws, &mut t, &mut prev);
    Ok(t)
}

/// Write the reel of `lines` to `out`, in the container its name gives, created ` yyddd`.
pub fn write(out: &Path, lines: &[String], created: &str) -> Result<Written, String> {
    let aws = aws::is_aws(out);
    let bytes = image(lines, created, aws)?;
    std::fs::write(out, &bytes).map_err(|e| format!("{}: {e}", out.display()))?;
    Ok(Written { bytes: bytes.len(), records: lines.len(), blocks: (lines.len() + BLOCK / RECORD - 1) / (BLOCK / RECORD), aws })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::medium::{tape_file_records, tape_volume_labels};

    fn temp(ext: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("solstice-text-tape-{}-{ext}.{ext}", std::process::id()))
    }

    /// The reel in both containers: the labels read back, the records in one block, 101 lines
    /// in two; a line too long or outside the code page refused.
    #[test]
    fn the_reel_reads_back_in_either_container() {
        for ext in ["tap", "aws"] {
            let p = temp(ext);
            let w = write(&p, &default_lines(), "26304").unwrap();
            assert_eq!((w.records, w.blocks, w.aws), (3, 1, ext == "aws"));
            assert_eq!(w.bytes, std::fs::metadata(&p).unwrap().len() as usize);
            assert_eq!(tape_volume_labels(&p).unwrap(), (VOLUME.to_string(), FILE_ID.to_string()));
            let recs = tape_file_records(&p, 0).unwrap();
            assert_eq!(recs, vec![(recs[0].0, 240)]);
            let bytes = std::fs::read(&p).unwrap();
            let data = &bytes[recs[0].0 as usize..recs[0].0 as usize + 240];
            assert_eq!(ebcdic::cp037_decode(&data[..80]).trim_end(), "SOLSTICE TEXT TAPE RECORD 1 OF 3");
            assert_eq!(ebcdic::cp037_decode(&data[160..]).trim_end(), "SOLSTICE TEXT TAPE RECORD 3 OF 3, THE LAST");
            let lines: Vec<String> = (1..=101).map(|i| format!("LINE {i}")).collect();
            let w = write(&p, &lines, "26304").unwrap();
            assert_eq!((w.records, w.blocks), (101, 2));
            let recs = tape_file_records(&p, 0).unwrap();
            assert_eq!(recs.iter().map(|r| r.1).collect::<Vec<_>>(), [8000, 80]);
            assert!(tape_file_records(&p, 1).unwrap().is_empty(), "the EOF labels' file is bounded by marks");
            std::fs::remove_file(&p).unwrap();
        }
        assert!(image(&["x".repeat(81)], "26304", false).unwrap_err().contains("longer than a record"));
        assert!(image(&["π".to_string()], "26304", true).unwrap_err().contains("code page 037"));
        assert!(image(&[], "26304", true).unwrap_err().contains("no lines"));
    }

    /// The label fields, by column.
    #[test]
    fn the_labels_carry_the_fields_where_a_system_reads_them() {
        let t = image(&default_lines(), "26304", false).unwrap();
        let rec = |k: usize| ebcdic::cp037_decode(&t[4 + k * 88..4 + k * 88 + 80]);
        let vol1 = rec(0);
        assert_eq!((&vol1[..4], &vol1[4..10], &vol1[10..11], &vol1[37..45]), ("VOL1", "SOLTXT", "0", "SOLSTICE"));
        let hdr1 = rec(1);
        assert_eq!((&hdr1[..4], &hdr1[4..21], &hdr1[21..27]), ("HDR1", "TEXT             ", "SOLTXT"));
        assert_eq!((&hdr1[27..41], &hdr1[41..47], &hdr1[47..53], &hdr1[53..60]), ("00010001000100", " 26304", " 99999", "0000000"));
        assert_eq!(&hdr1[60..68], "SOLSTICE");
        assert_eq!(&rec(2)[..17], "HDR2F080000008030");
        // EOF1 counts the one block; it follows the data block and the mark: 3 labels, a mark, 240 + 8 bytes, a mark
        let eof1_at = 4 + 3 * 88 + 248 + 4;
        let eof1 = ebcdic::cp037_decode(&t[eof1_at + 4..eof1_at + 84]);
        assert_eq!((&eof1[..4], &eof1[53..60]), ("EOF1", "0000001"));
    }
}
