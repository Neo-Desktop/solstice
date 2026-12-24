//! A stand-in for a 9404 B10's model-unique LIC tape, composed: the one file its Restore LIC
//! searches for when a blank load source makes it ask (A6xx 6051), holding what the restore
//! reads and nothing else.  Nothing on it is the system's: the tape that came with a B10
//! carries the processor's control store, which the machine here does not run from, and the
//! stand-in carries zeros in its place.
//!
//! What Restore LIC takes from the tape (measured on V1R1's):
//!
//! * the file `QFILEMCD.<feature>.<model>` by its HDR1 name (for the B10,
//!   `QFILEMCD.2508.B10`); the volume, owner and system fields are not looked at;
//! * the file's first block, 512 bytes: at +0 the length of that block and the body together,
//!   at +4 the body's length (it sizes the control store's place on the load source), at +0x19
//!   `VPD` and at +0x1C the control-store load id, which must be the one the system's vital
//!   product data holds;
//! * the body, copied to the load source without a look at it.
//!
//! The reel is a SIMH `.tap`, standard-labeled the way [`crate::text_tape`]'s is; the file is
//! of undefined-format blocks, as the tape that came with the machine has it.

use solstice_formats::ebcdic;

/// The volume serial and the owner the reel is labeled with: a stand-in's, plainly.
pub const VOLUME: &str = "SOLMUL";
pub const OWNER: &str = "SOLSTICE";

/// The file's first block.
pub const HEADER: usize = 0x200;
/// The body: the control store's 4,096 words of 8 bytes, here zeros.
pub const BODY: usize = 0x8000;
/// The body goes to tape in blocks of this and the rest.
pub const BLOCK: usize = 0x6000;

/// Where the first block holds its fields.
pub const AT_TOTAL: usize = 0x00;
pub const AT_BODY: usize = 0x04;
pub const AT_VPD: usize = 0x19;
pub const AT_LOAD_ID: usize = 0x1C;

/// The file's name on the tape: `QFILEMCD.` and the processor feature and the model, as
/// Restore LIC composes the name it searches for.
pub fn file_id(feature: &str, model: &str) -> String {
    format!("QFILEMCD.{}.{}", feature.trim(), model.trim())
}

/// The file's first block for the control-store load `load_id`.
pub fn header(load_id: u32) -> [u8; HEADER] {
    let mut h = [0u8; HEADER];
    h[AT_TOTAL..AT_TOTAL + 4].copy_from_slice(&((HEADER + BODY) as u32).to_be_bytes());
    h[AT_BODY..AT_BODY + 4].copy_from_slice(&(BODY as u32).to_be_bytes());
    h[AT_VPD..AT_VPD + 3].copy_from_slice(&[0xE5, 0xD7, 0xC4]); // "VPD"
    h[AT_LOAD_ID..AT_LOAD_ID + 4].copy_from_slice(&load_id.to_be_bytes());
    h
}

/// The reel: the labeled file for a machine of `model` with processor `feature` and
/// control-store load `load_id`, created ` yyddd` (`created`).
pub fn image(model: &str, feature: &str, load_id: u32, created: &str) -> Result<Vec<u8>, String> {
    let id = file_id(feature, model);
    if id.chars().count() > 17 {
        return Err(format!("the file name {id:?} is longer than a label's 17 characters"));
    }
    let label = |text: String| ebcdic::cp037_encode(&format!("{text:<80}")).map_err(|c| format!("the label {text:?} holds {c:?}, which code page 037 has not"));
    let mut blocks: Vec<Vec<u8>> = vec![header(load_id).to_vec()];
    blocks.extend(vec![0u8; BODY].chunks(BLOCK).map(<[u8]>::to_vec));
    let file_label = |tag: &str, count: usize| format!("{tag}{id:<17}{VOLUME:<6}00010001000100{created:>6}{:>6}0{count:06}{OWNER:<13}", "99999");
    let vol1 = label(format!("VOL1{VOLUME:<6}0{:26}{OWNER:<14}", ""))?;
    let hdr1 = label(file_label("HDR1", 0))?;
    let hdr2 = label("HDR2U3276000000 0".to_string())?;
    let eof1 = label(file_label("EOF1", blocks.len()))?;
    let eof2 = label("EOF2U3276000000 0".to_string())?;
    let mut t = Vec::new();
    let put = |t: &mut Vec<u8>, data: &[u8]| {
        let n = (data.len() as u32).to_le_bytes();
        t.extend_from_slice(&n);
        t.extend_from_slice(data);
        t.extend_from_slice(&n);
    };
    let mark = |t: &mut Vec<u8>| t.extend_from_slice(&[0; 4]);
    put(&mut t, &vol1);
    put(&mut t, &hdr1);
    put(&mut t, &hdr2);
    mark(&mut t);
    for b in &blocks {
        put(&mut t, b);
    }
    mark(&mut t);
    put(&mut t, &eof1);
    put(&mut t, &eof2);
    mark(&mut t);
    mark(&mut t);
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::medium::{tape_file_records, tape_volume_labels};

    /// The B10's reel: the file under the name Restore LIC searches for, its three blocks, the
    /// first block's four fields and not a byte besides.
    #[test]
    fn the_b10s_reel_holds_the_file_restore_lic_reads() {
        let t = image("B10", "2508", 0x8174_0110, "26345").unwrap();
        let p = std::env::temp_dir().join(format!("solstice-mulic-standin-{}.tap", std::process::id()));
        std::fs::write(&p, &t).unwrap();
        assert_eq!(tape_volume_labels(&p).unwrap(), (VOLUME.to_string(), "QFILEMCD.2508.B10".to_string()));
        let recs = tape_file_records(&p, 0).unwrap();
        assert_eq!(recs.iter().map(|r| r.1).collect::<Vec<_>>(), [0x200, 0x6000, 0x2000]);
        assert!(tape_file_records(&p, 1).unwrap().is_empty(), "one file, bounded by marks");
        std::fs::remove_file(&p).unwrap();
        let h = &t[recs[0].0 as usize..recs[0].0 as usize + HEADER];
        assert_eq!(h[..8], [0, 0, 0x82, 0, 0, 0, 0x80, 0]);
        assert_eq!(h[0x19..0x20], [0xE5, 0xD7, 0xC4, 0x81, 0x74, 0x01, 0x10]);
        assert_eq!(h.iter().filter(|b| **b != 0).count(), 9, "the lengths, the mark and the load id");
        for r in &recs[1..] {
            assert!(t[r.0 as usize..(r.0 + r.1) as usize].iter().all(|b| *b == 0), "the body is zeros");
        }
    }

    /// The label fields, by column: the file's name and block count where a system reads them,
    /// the stand-in's own volume and owner.
    #[test]
    fn the_labels_name_the_file_and_the_stand_in() {
        let t = image("B10", "2508", 0x8174_0110, "26345").unwrap();
        let rec = |at: usize| ebcdic::cp037_decode(&t[at + 4..at + 84]);
        let vol1 = rec(0);
        assert_eq!((&vol1[..4], &vol1[4..10], &vol1[37..45]), ("VOL1", "SOLMUL", "SOLSTICE"));
        let hdr1 = rec(88);
        assert_eq!((&hdr1[..4], &hdr1[4..21], &hdr1[21..27]), ("HDR1", "QFILEMCD.2508.B10", "SOLMUL"));
        assert_eq!((&hdr1[27..41], &hdr1[41..47], &hdr1[53..60], &hdr1[60..68]), ("00010001000100", " 26345", "0000000", "SOLSTICE"));
        assert_eq!(&rec(176)[..17], "HDR2U3276000000 0");
        // EOF1 follows three labels, a mark, the three blocks and a mark
        let eof1 = rec(3 * 88 + 4 + (HEADER + 8) + (BLOCK + 8) + (BODY - BLOCK + 8) + 4);
        assert_eq!((&eof1[..4], &eof1[4..21], &eof1[53..60]), ("EOF1", "QFILEMCD.2508.B10", "0000003"));
        assert!(image("B10", "2508-LONG", 0, "26345").unwrap_err().contains("17 characters"));
    }
}
