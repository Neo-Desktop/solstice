//! The 9402 F02's **factory load-source disk**: the three records a factory-built F02's internal
//! disk carries before its licensed internal code is (re)installed, so that a D IPL from the
//! V3R2 install tape and control-panel function 23 (Restore LIC) need no model-unique LIC (MULIC)
//! tape.
//!
//! **Concepts.**  Before it restores, the install tape's stand-alone utility (SAU) decides
//! whether the disk is already a load source, from three records: the **DASD unit descriptor**
//! label, the **segment directory** (SID 0x900) the label points at, with the LIC level the
//! label records, and the **install table** (SID 0x8A00), whose `VPD` record, when it names the
//! processor's control-store load id, says "this machine's MULIC is the one it shipped with".
//! A blank disk has none of them, so the utility asks to format it and then for the MULIC
//! tape -- a tape keyed to one machine that no distribution carries.  A disk with these three
//! records restores with no prompt at all (inferred from the licensed internal code's use).
//!
//! The image is the CISC DASD image: 520-byte sectors back to back (8 header bytes, 512 data),
//! in its file's format (raw or qcow2, [`solstice_devices::dasd::Store`]).
//! A load-source page P is sector P + 0x40.

use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;

use solstice_devices::dasd::Store;
use solstice_formats::tape;

/// The DASD image's sector: 8 header bytes and 512 data.
pub const SECTOR: usize = 520;
/// The DASD unit descriptor's sector (load-source page 0x20).
pub const LABEL_SECTOR: u64 = 0x20;
/// The sector of load-source page 0 (label +0; found by probing).
pub const PAGE0_SECTOR: u32 = 0x40;
/// The segment directory: SID 0x900, 64 pages at load-source page 0x24300 (label +8; COPYDIR
/// entry 0).
pub const SEGDIR_SID: u32 = 0x900;
pub const SEGDIR_PAGE: u32 = 0x24300;
pub const SEGDIR_PAGES: usize = 64;
/// The install table: SID 0x8A00, 16 pages at load-source page 0x243D0.
pub const INSTALL_SID: u32 = 0x8A00;
pub const INSTALL_SECTOR: u64 = 0x243D0 + PAGE0_SECTOR as u64;
pub const INSTALL_PAGES: usize = 16;
/// V3R2's LIC level, the halfword at +0x12 of the install tape's QFILEMCD header; the label's
/// +0x1CE must equal it (else the tape's LIC does not match the disk's).
pub const V3R2_LIC_LEVEL: u16 = 0x0A69;
/// QFILEMCD's COPYDIR: entries from file +0x1C0, 0x40 bytes each, ended by +8 = F0000000; the
/// segment images from file +0xE00.
const COPYDIR_ENTRIES: usize = 0x1C0;
const COPYDIR_BASE: usize = 0xE00;

/// `s` in code page 037 (letters, digits, the blank and the period), blank-padded or cut to `n`.
pub fn ebcdic(s: &str, n: usize) -> Vec<u8> {
    let mut v: Vec<u8> = s
        .bytes()
        .map(|c| match c {
            b'0'..=b'9' => 0xF0 + (c - b'0'),
            b'A'..=b'I' => 0xC1 + (c - b'A'),
            b'J'..=b'R' => 0xD1 + (c - b'J'),
            b'S'..=b'Z' => 0xE2 + (c - b'S'),
            b'.' => 0x4B,
            _ => 0x40,
        })
        .collect();
    v.resize(n, 0x40);
    v
}

fn text(b: &[u8]) -> String {
    b.iter()
        .map(|&c| match c {
            0xC1..=0xC9 => (b'A' + (c - 0xC1)) as char,
            0xD1..=0xD9 => (b'J' + (c - 0xD1)) as char,
            0xE2..=0xE9 => (b'S' + (c - 0xE2)) as char,
            0xF0..=0xF9 => (b'0' + (c - 0xF0)) as char,
            0x4B => '.',
            0x40 => ' ',
            _ => '?',
        })
        .collect()
}

fn invalid(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// What the install tape gives the factory disk: its LIC level and its segment directory (SID
/// 0x900, the COPYDIR's entry 0), read from the tape's QFILEMCD file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TapeLic {
    pub level: u16,
    pub segdir: Vec<u8>,
    /// The tape's volume serial and the file read.
    pub volume: String,
    pub file: String,
}

impl TapeLic {
    /// From the labelled tape image at `tap` (a SIMH `.tap`, or an AWSTAPE `.aws`): the data file
    /// whose HDR1 names `QFILEMCD`.
    pub fn from_tape(tap: &Path) -> io::Result<TapeLic> {
        let shown = tap.display().to_string();
        let need = COPYDIR_BASE + SEGDIR_PAGES * 512;
        let (volume, file, data) = qfilemcd(tap, need)?;
        if data.len() < need {
            return Err(invalid(format!("{shown}: QFILEMCD does not open with a COPYDIR header")));
        }
        let level = u16::from_be_bytes([data[0x12], data[0x13]]);
        // entry 0 is the segment directory (checked: SID 0x900, 64 pages)
        let e = &data[COPYDIR_ENTRIES..COPYDIR_ENTRIES + 0x40];
        let w = |o: usize| u32::from_be_bytes([e[o], e[o + 1], e[o + 2], e[o + 3]]) as usize;
        let (sid, page, pages, off, len) = (w(0x14), w(0x1C), w(0x20), w(0x2C), w(0x30));
        if sid != SEGDIR_SID as usize || page != SEGDIR_PAGE as usize || pages != SEGDIR_PAGES || len != pages * 512 {
            return Err(invalid(format!(
                "{shown}: QFILEMCD's COPYDIR entry 0 is SID {sid:#x} at page {page:#x}, {pages} pages: not the segment directory"
            )));
        }
        let segdir = COPYDIR_BASE
            .checked_add(off)
            .and_then(|a| Some(a..a.checked_add(len)?))
            .and_then(|r| data.get(r))
            .ok_or_else(|| invalid(format!("{shown}: QFILEMCD's COPYDIR entry 0 places the segment directory at {off:#x}, past the file's {:#x} bytes", data.len())))?
            .to_vec();
        Ok(TapeLic { level, segdir, volume, file })
    }
}

/// The data of the file QFILEMCD of the labelled tape image at `tap`, up to `need` bytes of it (the
/// whole file when it is shorter), with the tape's volume serial and the file's name.
fn qfilemcd(tap: &Path, need: usize) -> io::Result<(String, String, Vec<u8>)> {
    let shown = tap.display().to_string();
    let mut r = BufReader::with_capacity(1 << 16, File::open(tap)?);
    let (mut volume, mut file) = (String::new(), None::<String>);
    // QFILEMCD's data: after its HDR1/HDR2 and a tape mark, the blocks up to the next mark
    let mut wanted = false;
    let mut in_data = false;
    let mut data = Vec::new();
    for record in tape::Walker::open(tap)? {
        let block = match record? {
            tape::Record::Mark(_) if wanted && in_data => break,
            tape::Record::Mark(_) => {
                in_data = wanted;
                continue;
            }
            tape::Record::Data(b) => b,
        };
        if in_data {
            let (off, n) = block.whole(tap)?;
            data.extend(tape::read_data(&mut r, off, n as usize)?);
            if data.len() >= need {
                break;
            }
        } else if block.len() == 80 {
            let (off, n) = block.whole(tap)?;
            let rec = tape::read_data(&mut r, off, n as usize)?;
            match &rec[..4] {
                [0xE5, 0xD6, 0xD3, 0xF1] => volume = text(&rec[4..10]).trim_end().to_string(),
                [0xC8, 0xC4, 0xD9, 0xF1] => {
                    let id = text(&rec[4..21]).trim_end().to_string();
                    wanted = id == "QFILEMCD";
                    if wanted {
                        file = Some(id);
                    }
                }
                _ => {}
            }
        }
    }
    let Some(file) = file else {
        return Err(invalid(format!("{shown}: no file QFILEMCD (no HDR1 names it): not a V3R2 install tape")));
    };
    if data.len() < COPYDIR_BASE || &data[..8] != ebcdic("COPYDIR ", 8).as_slice() {
        return Err(invalid(format!("{shown}: QFILEMCD does not open with a COPYDIR header")));
    }
    Ok((volume, file, data))
}

/// A card's own code as the install tape carries it: the load `lid` of QFILEMCD's catalog,
/// expanded.  A catalog record is found by its `VPD` mark (+0x19): the load's id at +0x1C, its
/// length at +0xD8 and its address at +0xDC, six bytes, in one of the COPYDIR's segments (a
/// segment id is the address's top four bytes).  Of several records for one load the last
/// built (+0x40, a date in text) is taken.
pub fn card_load(tap: &Path, lid: u32) -> io::Result<Vec<u8>> {
    let shown = tap.display().to_string();
    let (_, _, data) = qfilemcd(tap, usize::MAX)?;
    card_load_in(&data, lid).map_err(|why| invalid(format!("{shown}: load {lid:08X}: {why}")))
}

fn card_load_in(data: &[u8], lid: u32) -> Result<Vec<u8>, String> {
    let w = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    // the newest catalog record naming the load
    let mark = ebcdic("VPD", 3);
    let mut found: Option<(&[u8], usize, u64)> = None;
    let mut at = 0;
    while let Some(k) = data[at..].windows(3).position(|x| x == mark.as_slice()) {
        let rec = at + k;
        at = rec + 1;
        let Some(rec) = rec.checked_sub(0x19) else { continue };
        let (Some(id), Some(size), Some(va), Some(built)) = (w(rec + 0x1C), w(rec + 0xD8), data.get(rec + 0xDC..rec + 0xE2), data.get(rec + 0x40..rec + 0x4E)) else { continue };
        if id != lid {
            continue;
        }
        let va = va.iter().fold(0u64, |a, b| a << 8 | u64::from(*b));
        if found.map_or(true, |f| built > f.0) {
            found = Some((built, size as usize, va));
        }
    }
    let (_, size, va) = found.ok_or("QFILEMCD's catalog has no record of it")?;
    // the segment its address lies in
    let mut e = COPYDIR_ENTRIES;
    while e + 0x40 <= COPYDIR_BASE && w(e + 8) != Some(0xF000_0000) {
        let (sid, off, len) = (w(e + 0x14).unwrap_or(0), w(e + 0x2C).unwrap_or(0) as usize, w(e + 0x30).unwrap_or(0) as u64);
        e += 0x40;
        let base = u64::from(sid) << 16;
        if !(base..base + len).contains(&va) {
            continue;
        }
        let start = COPYDIR_BASE + off + (va - base) as usize;
        let blob = data.get(start..start + size).ok_or("its record places it past the file's end")?;
        if w(start + 0x10) != Some(crate::lz1::MAGIC) {
            return Ok(blob.to_vec());
        }
        // a compressed load's record gives its expanded length: the blocks run on past it
        let packed = &data[start..data.len().min(start + size + 0x1_0000)];
        return crate::lz1::decode_object(packed).map(|(bytes, _)| bytes).map_err(|why| format!("compressed: {why:?}"));
    }
    Err(format!("its address {va:012X} lies in none of the COPYDIR's segments"))
}

/// The factory records: the DASD unit descriptor, the segment directory (from the install tape,
/// when given), and the install table's `VPD` record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactoryDisk {
    /// The system's model (3 characters) and the MULIC piece (4: the processor feature).
    pub model: String,
    pub piece: String,
    /// The processor's control-store load id (= the system VPD at real 0x1A40).
    pub cs_lid: u32,
    /// The LIC level the disk says it holds (the label's +0x1CE).
    pub lic_level: u16,
    /// The segment directory, when the install tape was given.
    pub segdir: Option<Vec<u8>>,
    /// The unit's sectors when the label carries the fields VLIC itself writes on an initialized
    /// unit (+4, +0x8B, +0xA0, +0x1C0; [`FactoryDisk::initialized`]); `None` = the bare
    /// label (assumed, not taken from a real machine).
    pub unit_sectors: Option<u32>,
}

/// One record as written: its first sector, its sectors (520 bytes each) and what it is.
pub struct Record {
    pub sector: u64,
    pub bytes: Vec<u8>,
    pub what: String,
}

/// The 8 EBCDIC characters that open page 1 of the install table, the install log's header.
/// Restore LIC checks them: with the page left blank it does not take the disk as a factory
/// load source and asks for the model-unique LIC tape (A6xx 6051).
pub const INSTALL_LOG_EYE_CATCHER: &str = "RJSAULOG";

impl FactoryDisk {
    /// The F02's, with the install tape's LIC level and segment directory when `tape` is given.
    pub fn f02(model: &str, piece: &str, cs_lid: u32, tape: Option<&TapeLic>) -> FactoryDisk {
        FactoryDisk {
            model: model.to_string(),
            piece: piece.to_string(),
            cs_lid,
            lic_level: tape.map_or(V3R2_LIC_LEVEL, |t| t.level),
            segdir: tape.map(|t| t.segdir.clone()),
            unit_sectors: None,
        }
    }

    /// The label of a unit VLIC has initialized, `sectors` long: what a disk of
    /// a type VLIC knows needs to pass as the load source ([`FactoryDisk::label`]).
    pub fn initialized(mut self, sectors: u32) -> FactoryDisk {
        self.unit_sectors = Some(sectors);
        self
    }

    /// Sector 32's data: +0 the sector of page 0, +8 the segment directory's page, +0x40
    /// `DASD  UNIT  DESC`, +0x8F 01, +0x1CE the LIC level; the rest zero (an assumed layout).
    /// [`FactoryDisk::initialized`] adds +4 the unit's sectors after page 0's, +0x8B 01, +0xA0 08,
    /// +0x1C0 08 40.
    ///
    /// +4, +0x8B, +0xA0 and +0x1C0: as the label V3R2's own LIC writes on a unit it
    /// initializes, and needed once the unit is a type VLIC knows (6602-030): the licensed
    /// internal code's load-source selection fails the load source unless +0xA0 bit 08 is set,
    /// and its disk-unit check flags the unit unless +0 plus +4 is the unit's capacity
    /// (inferred from the licensed internal code's use).  A factory-built F02 disk probably
    /// carries the same; the label as a whole is an assumed stand-in for a real factory label,
    /// not taken from a real machine.
    pub fn label(&self) -> Vec<u8> {
        let mut d = vec![0u8; 512];
        d[0..4].copy_from_slice(&PAGE0_SECTOR.to_be_bytes());
        d[8..12].copy_from_slice(&SEGDIR_PAGE.to_be_bytes());
        d[0x40..0x50].copy_from_slice(&ebcdic("DASD  UNIT  DESC", 16));
        d[0x8F] = 0x01;
        if let Some(n) = self.unit_sectors {
            d[4..8].copy_from_slice(&(n - PAGE0_SECTOR).to_be_bytes());
            d[0x8B] = 0x01;
            d[0xA0] = 0x08;
            d[0x1C0..0x1C2].copy_from_slice(&[0x08, 0x40]);
        }
        d[0x1CE..0x1D0].copy_from_slice(&self.lic_level.to_be_bytes());
        d
    }

    /// The install table's 16 pages: page 1 the log header (its name, `0100`, last entry 0,
    /// side `A`, `C0`), page 4 (+0x800) the `VPD` record (its prefix, +0x19 `VPD`, +0x1C the
    /// control-store id, +0xD8 the piece, +0xDD the model: the offsets inferred, the values
    /// assumed).
    pub fn install_table(&self) -> Vec<u8> {
        let mut t = vec![0u8; INSTALL_PAGES * 512];
        let p1 = 0x200;
        t[p1..p1 + 8].copy_from_slice(&ebcdic(INSTALL_LOG_EYE_CATCHER, 8));
        t[p1 + 8..p1 + 10].copy_from_slice(&[0x01, 0x00]);
        t[p1 + 0x0C] = 0xC1;
        t[p1 + 0x0E] = 0xC0;
        let r = 0x800;
        t[r..r + 8].copy_from_slice(&[0x00, 0x01, 0x02, 0x00, 0x00, 0x01, 0x00, 0x00]);
        t[r + 0x19..r + 0x1C].copy_from_slice(&ebcdic("VPD", 3));
        t[r + 0x1C..r + 0x20].copy_from_slice(&self.cs_lid.to_be_bytes());
        t[r + 0xD8..r + 0xDC].copy_from_slice(&ebcdic(&self.piece, 4));
        t[r + 0xDD..r + 0xE0].copy_from_slice(&ebcdic(&self.model, 3));
        t
    }

    /// `data` (whole pages) as sectors, each with the restored-disk header convention: word 0
    /// the SID, byte 4 = 02 on page `first`, byte 5 = log2 of the segment's pages (as on
    /// the restored disks; assumed by analogy for these records).
    fn sectors(data: &[u8], sid: u32, log2: u8, first: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() / 512 * SECTOR);
        for (k, page) in data.chunks(512).enumerate() {
            let mut h = [0u8; 8];
            h[0..4].copy_from_slice(&sid.to_be_bytes());
            h[4] = if k == first { 0x02 } else { 0 };
            h[5] = log2;
            out.extend_from_slice(&h);
            out.extend_from_slice(page);
        }
        out
    }

    /// The records, in sector order.
    pub fn records(&self) -> Vec<Record> {
        let mut v = vec![Record {
            sector: LABEL_SECTOR,
            bytes: [vec![0u8; 8], self.label()].concat(),
            what: format!(
                "the DASD unit descriptor: page 0 at sector {PAGE0_SECTOR:#x}, segment directory at page {SEGDIR_PAGE:#x}, 'DASD  UNIT  DESC', +8F 01{}, LIC level {:04X}",
                self.unit_sectors.map_or(String::new(), |n| format!(", +4 {:#x}, +8B 01, +A0 08 (initialized), +1C0 0840", n - PAGE0_SECTOR)),
                self.lic_level
            ),
        }];
        if let Some(seg) = &self.segdir {
            v.push(Record {
                sector: SEGDIR_PAGE as u64 + PAGE0_SECTOR as u64,
                bytes: Self::sectors(seg, SEGDIR_SID, 6, 0),
                what: format!("the segment directory SID {SEGDIR_SID:#x}, {SEGDIR_PAGES} pages, the install tape's (QFILEMCD COPYDIR entry 0)"),
            });
        }
        v.push(Record {
            sector: INSTALL_SECTOR,
            bytes: Self::sectors(&self.install_table(), INSTALL_SID, 4, 1),
            what: format!(
                "the install table SID {INSTALL_SID:#x}: the install log's eye-catcher, and the record VPD {:08X} {} {}",
                self.cs_lid, self.piece, self.model
            ),
        });
        v
    }

    /// The records written into the DASD image at `img` (which exists: its size is the unit's).
    pub fn write(&self, img: &Path) -> io::Result<()> {
        let mut f = Store::open(img, true)?;
        let size = f.size()?;
        for r in self.records() {
            let at = r.sector * SECTOR as u64;
            if at + r.bytes.len() as u64 > size {
                return Err(invalid(format!("{}: the unit holds {} sectors, the factory records reach sector {:#x}", img.display(), size / SECTOR as u64, r.sector)));
            }
            f.write_at(at, &r.bytes)?;
        }
        Ok(())
    }
}

/// What a load-source image's factory records say (the boot banner's lines; `None` = no DASD
/// unit descriptor at sector 32).
pub fn describe(img: &Path) -> io::Result<Option<Vec<String>>> {
    let mut f = Store::open(img, false)?;
    let mut s = vec![0u8; SECTOR];
    let read = |f: &mut Store, sector: u64, buf: &mut [u8]| -> io::Result<()> {
        if (sector * SECTOR as u64) + buf.len() as u64 > f.size()? {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("{}: shorter than sector {sector:#x}", img.display())));
        }
        f.read_at(sector * SECTOR as u64, buf)
    };
    read(&mut f, LABEL_SECTOR, &mut s)?;
    let d = &s[8..];
    if d[0x40..0x50] != ebcdic("DASD  UNIT  DESC", 16)[..] {
        return Ok(None);
    }
    let be = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let mut lines = vec![format!(
        "sector 0x20: DASD unit descriptor, page 0 at sector {:#x}, segment directory at page {:#x}, +8F {:02X}, LIC level {:04X}{}",
        be(&d[0..4]),
        be(&d[8..12]),
        d[0x8F],
        u16::from_be_bytes([d[0x1CE], d[0x1CF]]),
        if d[0x1C0] != 0 { format!(", +1C0 {:02X} (written by a restore)", d[0x1C0]) } else { String::new() }
    )];
    let mut seg = vec![0u8; SECTOR];
    read(&mut f, SEGDIR_PAGE as u64 + PAGE0_SECTOR as u64, &mut seg)?;
    lines.push(if seg[8 + 6..8 + 8] == [0x07, 0xFC] {
        format!("sector {:#x}: the segment directory SID {:#x} (+6 = 07FC)", SEGDIR_PAGE + PAGE0_SECTOR, be(&seg[0..4]))
    } else {
        format!("sector {:#x}: no segment directory (+6 != 07FC): the SAU will take the disk for a blank one (A6xx 6004)", SEGDIR_PAGE + PAGE0_SECTOR)
    });
    let mut t = vec![0u8; SECTOR * 5];
    read(&mut f, INSTALL_SECTOR, &mut t)?;
    let p4 = &t[4 * SECTOR + 8..5 * SECTOR];
    lines.push(format!(
        "sector {INSTALL_SECTOR:#x}: install table, +819 '{}' +81C {:08X} piece '{}' model '{}'",
        text(&p4[0x19..0x1C]),
        be(&p4[0x1C..0x20]),
        text(&p4[0xD8..0xDC]),
        text(&p4[0xDD..0xE0])
    ));
    Ok(Some(lines))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The records byte for byte: the label's fields, the install table's VPD record, the
    /// records' sectors and lengths, with and without the segment directory.
    #[test]
    fn the_records_carry_their_fields() {
        let f = FactoryDisk::f02("F02", "2584", 0x8180_00E1, None);
        let l = f.label();
        assert_eq!(&l[0..12], &[0, 0, 0, 0x40, 0, 0, 0, 0, 0, 0x02, 0x43, 0]);
        assert_eq!(text(&l[0x40..0x50]), "DASD  UNIT  DESC");
        assert_eq!((l[0x8F], &l[0x1CE..0x1D0]), (1, &[0x0A, 0x69][..]));
        let t = f.install_table();
        assert_eq!(text(&t[0x200..0x208]), INSTALL_LOG_EYE_CATCHER);
        assert_eq!((text(&t[0x819..0x81C]), &t[0x81C..0x820], text(&t[0x8D8..0x8DC]), text(&t[0x8DD..0x8E0])), ("VPD".to_string(), &[0x81, 0x80, 0, 0xE1][..], "2584".to_string(), "F02".to_string()));
        let r = f.records();
        assert_eq!(r.iter().map(|r| (r.sector, r.bytes.len())).collect::<Vec<_>>(), vec![(0x20, 520), (0x24410, 16 * 520)]);
        assert_eq!(&r[1].bytes[520..528], &[0, 0, 0x8A, 0, 0x02, 0x04, 0, 0], "page 1's header carries 02");
        let with = FactoryDisk { segdir: Some(vec![0x11; 64 * 512]), ..f };
        let r = with.records();
        assert_eq!((r[1].sector, r[1].bytes.len(), &r[1].bytes[..8]), (0x24340, 64 * 520, &[0, 0, 9, 0, 2, 6, 0, 0][..]));
    }

    fn rec(out: &mut Vec<u8>, data: &[u8]) {
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        if data.len() & 1 == 1 {
            out.push(0);
        }
        out.extend((data.len() as u32).to_le_bytes());
    }

    /// A labelled tape whose second file, QFILEMCD, opens with a COPYDIR header (level 0A69) whose
    /// entry 0 is the 64-page segment directory at `off`, then its image.
    fn mcd_tape(off: u32) -> Vec<u8> {
        let label = |s: &str| ebcdic(s, 80);
        let mut t = Vec::new();
        rec(&mut t, &label("VOL1V3R2  0"));
        rec(&mut t, &label("HDR1QFILEIML"));
        rec(&mut t, &label("HDR2U"));
        t.extend([0; 4]);
        rec(&mut t, &[0x11; 0x200]);
        t.extend([0; 4]);
        rec(&mut t, &label("EOF1QFILEIML"));
        t.extend([0; 4]);
        rec(&mut t, &label("HDR1QFILEMCD"));
        rec(&mut t, &label("HDR2U"));
        t.extend([0; 4]);
        let mut f = vec![0u8; COPYDIR_BASE + 64 * 512];
        f[..8].copy_from_slice(&ebcdic("COPYDIR ", 8));
        f[0x12..0x14].copy_from_slice(&[0x0A, 0x69]);
        let e = COPYDIR_ENTRIES;
        for (o, v) in [(0x14, 0x900u32), (0x1C, 0x24300), (0x20, 64), (0x2C, off), (0x30, 64 * 512)] {
            f[e + o..e + o + 4].copy_from_slice(&v.to_be_bytes());
        }
        f[COPYDIR_BASE + 6..COPYDIR_BASE + 8].copy_from_slice(&[0x07, 0xFC]);
        for c in f.chunks(0x7400) {
            rec(&mut t, c);
        }
        t.extend([0; 4]);
        t
    }

    /// The segment directory is read from QFILEMCD's COPYDIR entry 0.
    #[test]
    fn the_segment_directory_comes_from_the_tapes_qfilemcd() {
        let t = mcd_tape(0);
        let p = std::env::temp_dir().join(format!("solstice-factory-{}.tap", std::process::id()));
        std::fs::write(&p, &t).unwrap();
        let lic = TapeLic::from_tape(&p).unwrap();
        assert_eq!((lic.level, lic.segdir.len(), &lic.segdir[6..8], lic.volume.as_str(), lic.file.as_str()), (0x0A69, 64 * 512, &[0x07, 0xFC][..], "V3R2", "QFILEMCD"));
        std::fs::remove_file(&p).unwrap();
    }

    /// The same tape as an AWSTAPE image gives the same.
    #[test]
    fn the_segment_directory_comes_from_an_awstape_image_too() {
        use solstice_formats::tape::{Header, Record, Walker, END, MARK, NEW};
        let stem = std::env::temp_dir().join(format!("solstice-factory-aws-{}", std::process::id()));
        let (tap, aws) = (stem.with_extension("tap"), stem.with_extension("aws"));
        let t = mcd_tape(0);
        std::fs::write(&tap, &t).unwrap();
        let (mut a, mut prev) = (Vec::new(), 0u16);
        for r in Walker::open(&tap).unwrap() {
            match r.unwrap() {
                Record::Mark(_) => {
                    a.extend(Header::encode(0, prev, MARK));
                    prev = 0;
                }
                Record::Data(b) => {
                    let (off, n) = b.whole(&tap).unwrap();
                    a.extend(Header::encode(n as u16, prev, NEW | END));
                    a.extend(&t[off as usize..(off + n) as usize]);
                    prev = n as u16;
                }
            }
        }
        std::fs::write(&aws, &a).unwrap();
        assert_eq!(TapeLic::from_tape(&aws).unwrap(), TapeLic::from_tape(&tap).unwrap());
        std::fs::remove_file(&tap).unwrap();
        std::fs::remove_file(&aws).unwrap();
    }

    /// A card's load is found through its catalog record and taken from the segment its
    /// address lies in; a load the catalog does not name is refused.
    #[test]
    fn a_cards_load_is_found_through_qfilemcds_catalog() {
        let mut f = vec![0u8; COPYDIR_BASE + 0x2000];
        f[..8].copy_from_slice(&ebcdic("COPYDIR ", 8));
        // one segment, id 0x0A40, 0x2000 bytes, at the file's first image byte
        let e = COPYDIR_ENTRIES;
        for (o, v) in [(0x14, 0x0A40u32), (0x2C, 0), (0x30, 0x2000)] {
            f[e + o..e + o + 4].copy_from_slice(&v.to_be_bytes());
        }
        f[e + 0x48..e + 0x4C].copy_from_slice(&0xF000_0000u32.to_be_bytes());
        // a catalog record at +0x200 of the segment: load A10007ED, 0x40 bytes at 0x0A40_1000
        let rec = COPYDIR_BASE + 0x200;
        f[rec + 0x19..rec + 0x1C].copy_from_slice(&ebcdic("VPD", 3));
        f[rec + 0x1C..rec + 0x20].copy_from_slice(&0xA100_07EDu32.to_be_bytes());
        f[rec + 0xD8..rec + 0xDC].copy_from_slice(&0x40u32.to_be_bytes());
        f[rec + 0xDC..rec + 0xE2].copy_from_slice(&[0, 0, 0x0A, 0x40, 0x10, 0]);
        f[COPYDIR_BASE + 0x1000..COPYDIR_BASE + 0x1040].fill(0x5A);
        assert_eq!(card_load_in(&f, 0xA100_07ED), Ok(vec![0x5A; 0x40]));
        assert!(card_load_in(&f, 0xA100_07EC).unwrap_err().contains("no record"));
        f[rec + 0xDE] = 0x0B;
        assert!(card_load_in(&f, 0xA100_07ED).unwrap_err().contains("none of the COPYDIR's segments"));
    }

    /// On the user's own V3R2 install tape (`SOLSTICE_V3R2_TAP`): the 2617's ROM is 64 KB
    /// behind a 0x40-byte header, and its words sum to its last.
    #[test]
    fn the_install_tape_carries_the_2617s_rom() {
        let Ok(tap) = std::env::var("SOLSTICE_V3R2_TAP") else { return };
        let rom = card_load(Path::new(&tap), 0xA100_07ED).unwrap();
        assert_eq!(rom.len(), 0x1_0040);
        let word = |at: usize| u16::from_be_bytes([rom[0x40 + at], rom[0x41 + at]]);
        let sum = (0..0xFFFE).step_by(2).fold(0u16, |s, at| s.wrapping_add(word(at)));
        assert_eq!(sum, word(0xFFFE));
    }

    /// An entry that places the segment directory past QFILEMCD's end is refused, not a panic.
    #[test]
    fn a_segment_directory_past_the_file_is_refused() {
        let p = std::env::temp_dir().join(format!("solstice-factory-past-{}.tap", std::process::id()));
        std::fs::write(&p, mcd_tape(0x10_0000)).unwrap();
        assert!(TapeLic::from_tape(&p).unwrap_err().to_string().contains("past the file"));
        std::fs::remove_file(&p).unwrap();
    }

    /// An image too short to hold the label sector is refused by name, raw or qcow2 alike.
    #[test]
    fn an_image_shorter_than_the_label_sector_is_refused() {
        let dir = std::env::temp_dir().join(format!("solstice-factory-short-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("raw.img");
        File::create(&raw).unwrap().set_len(0x10 * SECTOR as u64).unwrap();
        let q = dir.join("short.qcow2");
        drop(Store::create(&q, 0x10 * SECTOR as u64, solstice_devices::dasd::Format::Qcow2).unwrap());
        for img in [&raw, &q] {
            let e = describe(img).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
            assert!(e.to_string().ends_with("shorter than sector 0x20"), "{e}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_written_image_describes_itself() {
        let dir = std::env::temp_dir().join(format!("solstice-factory-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("dasd0.img");
        File::create(&img).unwrap().set_len(0x30000 * SECTOR as u64).unwrap();
        assert_eq!(describe(&img).unwrap(), None);
        let mut seg = vec![0u8; 64 * 512];
        seg[6..8].copy_from_slice(&[0x07, 0xFC]);
        FactoryDisk::f02("F02", "2584", 0x8180_00E1, Some(&TapeLic { level: 0x0A69, segdir: seg, volume: "V3R2".into(), file: "QFILEMCD".into() })).write(&img).unwrap();
        let lines = describe(&img).unwrap().unwrap();
        assert!(lines[0].contains("LIC level 0A69") && lines[1].contains("07FC") && lines[2].contains("'VPD' +81C 818000E1 piece '2584' model 'F02'"), "{lines:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
