//! The System/38's IMPL loader: what the SCA's read-only microcode leaves in main store when the
//! operator presses Load, for the two IMPLs the left rotary switch selects.
//!
//! **What is chosen here.**  The SCA's own code is not modelled, so this loader's *control
//! flow* -- which directory it reads, in what order, and that it then hands the processor the
//! CAT's prime TDQ -- is the emulator's, once, here.  *What* it places, and where, is read from
//! IBM's data on the media:
//!
//! - **Alternate IMPL** (left switch 1 or 2): the Service Library diskette in magazine position 1
//!   (SLV1A; PDG SC21-7876 p.1-143 code 190B).  Its HDR1 label names its dataset's first
//!   sector; the dataset opens with its `DSHDRDSn` directory of 32-byte entries (name, sort key,
//!   CCHRR of the module, relative to the dataset).  Every module whose header names a V=R load
//!   address (SIDs 0000 0100-0000 02FF) is placed there: on IBM's diskette SM1's nucleus at real
//!   0 and the HMC overlay at X'19800' = CAT+08's overlay area (the only two; the rest are SCA
//!   RAM overlays and control-store loads with no main-store address).  SM1's CAT hash-table
//!   and primary-directory counts are then set to the frames of main store (at most 4,096, a
//!   power of two), as the loader must for SM1 to have frames (chosen here).
//! - **IMPL** (left switch 4 or 5): the load-source 62PC's first sector holds the SCA directory
//!   page (taken to be what the SCA reads at IMPL to find the HMC, its diagnostics and the
//!   rest), which Link Load writes: from data byte X'41', 3-byte disk addresses in the FOB's
//!   `XSSSSSSX XXHHHHXC CCCCCCCC` form, X'000000' for an empty slot.  Each names the first sector
//!   of an item: X'100' bytes of zeros, the 128-byte module header, the text after the header
//!   blocks, on consecutive sectors.  The items that load at the VMC nucleus's address group
//!   0000 0600 0000 are placed at real (address - 0000 0600 0000): the nucleus's first module
//!   (one page, the CAT) at 0 and its second at X'200'.  Their header's length counts 512-byte
//!   pages (the CAT's module 1, the second's 448, which fits its segment), and the nucleus at
//!   real 0 is what the CAT's V=R addresses name (its prime TDQ X'2DE0', first TDE X'A00', IAR
//!   X'35C00' all inside the text): the reading that agreement suggests.

use crate::s38::{DiskImage, Diskette};
use solstice_formats::ebcdic::cp037_decode;

/// What the left rotary switch asks of the IMPL (PDG SC21-7876 p.1-68: 1 Alt IMPL Abbr, 2 Alt
/// IMPL, 4 IMPL Abbr, 5 IMPL).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImplSource {
    /// The alternate IMPL from the Service Library diskette in magazine position 1.
    Magazine,
    /// The IMPL from the load-source 62PC's SCA directory page.
    Disk,
}

impl ImplSource {
    /// The source the left switch's position selects; `None` for a position that does no IMPL.
    pub fn of_left_switch(left: u8) -> Option<ImplSource> {
        match left {
            1 | 2 => Some(ImplSource::Magazine),
            4 | 5 => Some(ImplSource::Disk),
            _ => None,
        }
    }
}

/// Main store as the IMPL leaves it: the bytes from real 0, and what the banner says of them.
#[derive(Clone, Debug)]
pub struct ImplLoad {
    pub image: Vec<u8>,
    pub lines: Vec<String>,
}

/// A module as IBM's media carry it: the 128-byte header, then the text after `blocks` 256-byte
/// header blocks.
struct Module<'a> {
    name: String,
    desc: String,
    /// The load address, the header's bytes X'24'-X'29' (a 48-bit S/38 virtual address).
    load: u64,
    /// The header's length field, bytes X'21'-X'23'.
    length: usize,
    /// From the header: the header blocks, then the text.
    bytes: &'a [u8],
}

impl<'a> Module<'a> {
    fn at(bytes: &'a [u8]) -> Option<Module<'a>> {
        let h = bytes.get(..0x80)?;
        let load = h[0x24..0x2A].iter().fold(0u64, |v, b| v << 8 | *b as u64);
        Some(Module {
            name: cp037_decode(&h[..8]).trim().to_string(),
            desc: cp037_decode(&h[0x60..0x80]).trim().to_string(),
            load,
            length: (h[0x21] as usize) << 16 | (h[0x22] as usize) << 8 | h[0x23] as usize,
            bytes,
        })
    }

    /// The text, `n` bytes of it.
    fn text(&self, n: usize) -> Option<&'a [u8]> {
        let at = 256 * self.bytes[0x20] as usize;
        self.bytes.get(at..at + n)
    }
}

/// The real address of a V=R virtual address (SIDs 0000 0100-0000 02FF), else `None`.
fn v_eq_r(va: u64) -> Option<usize> {
    let sid = va >> 16;
    (0x0100..0x0300).contains(&sid).then(|| ((sid - 0x0100) << 16 | (va & 0xFFFF)) as usize)
}

/// The VMC nucleus's address group (its modules' load addresses).
const NUCLEUS: u64 = 0x0000_0600_0000;

fn place(image: &mut Vec<u8>, real: usize, text: &[u8], main_store: u64, what: &str) -> Result<(), String> {
    if (real + text.len()) as u64 > main_store {
        return Err(format!("{what}: {} bytes at real {real:06X}, beyond the {} KB main store", text.len(), main_store >> 10));
    }
    if image.len() < real + text.len() {
        image.resize(real + text.len(), 0);
    }
    image[real..real + text.len()].copy_from_slice(text);
    Ok(())
}

/// The alternate IMPL from `slv1a`, the diskette in magazine position 1, for a main store of
/// `main_store` bytes.
pub fn alternate_impl(slv1a: &Diskette, main_store: u64) -> Result<ImplLoad, String> {
    let what = format!("the alternate IMPL from {} in magazine position {}", slv1a.volume, slv1a.position);
    // HDR1 (cylinder 0 head 0 sector 8): bytes 28-32 the dataset's first sector, CCHSS in EBCDIC
    let hdr1 = slv1a.sector(0, 0, 8).ok_or_else(|| format!("{what}: no HDR1 label"))?;
    let label = cp037_decode(hdr1);
    if !label.starts_with("HDR1") {
        return Err(format!("{what}: cylinder 0 sector 8 is not an HDR1 label"));
    }
    let digits = |r: std::ops::Range<usize>| label.get(r).and_then(|s| s.trim().parse::<u8>().ok());
    let (Some(cyl), Some(head), Some(sector)) = (digits(28..30), digits(30..31), digits(31..33)) else {
        return Err(format!("{what}: HDR1's beginning of extent {:?} is not CCHSS", label.get(28..33)));
    };
    // the dataset: its sectors from the first one to the end of the diskette, in order
    let mut ds = Vec::new();
    let (mut c, mut h, mut s) = (cyl, head, sector);
    while let Some(b) = slv1a.sector(c, h, s) {
        ds.extend_from_slice(b);
        (c, h, s) = match slv1a.sector(c, h, s + 1) {
            Some(_) => (c, h, s + 1),
            None if h == 0 => (c, 1, 1),
            None => (c + 1, 0, 1),
        };
    }
    // the directory's CCHRR counts records of the dataset's own tracks (two heads a cylinder)
    let size = slv1a.sector(cyl, 0, 1).map_or(128, <[u8]>::len);
    let per = (1..=30u8).take_while(|&r| slv1a.sector(cyl, 0, r).is_some()).count();
    if ds.get(..6).map(cp037_decode).as_deref() != Some("DSHDRD") {
        return Err(format!("{what}: the dataset does not open with a DSHDRDSn directory"));
    }
    let entries = u16::from_be_bytes([ds[10], ds[11]]) as usize;
    let mut image = Vec::new();
    let mut lines = vec![format!("IML| {what}: HDR1 {}, the dataset from cylinder {cyl} head {head} sector {sector}, {entries} directory entries", label.get(5..13).unwrap_or("").trim())];
    for k in 0..entries {
        let e = ds.get(32 + 32 * k..64 + 32 * k).ok_or_else(|| format!("{what}: directory entry {k} past the dataset"))?;
        let cchrr = cp037_decode(&e[18..23]);
        let n = |r: std::ops::Range<usize>| cchrr.get(r).and_then(|s| s.parse::<usize>().ok());
        let (Some(cc), Some(hh), Some(rr)) = (n(0..2), n(2..3), n(3..5)) else { continue };
        let at = ((cc * 2 + hh) * per + rr) * size;
        let Some(m) = ds.get(at..).and_then(Module::at) else { continue };
        let Some(real) = v_eq_r(m.load) else { continue };
        let text = m.text(m.length).ok_or_else(|| format!("{what}: {} ends past the dataset", m.name))?;
        place(&mut image, real, text, main_store, &format!("{what}: {}", m.name))?;
        lines.push(format!("IML|   {} \"{}\": {} bytes at {:012X} = real {real:06X}", m.name, m.desc, text.len(), m.load));
    }
    if image.len() < 0x20 {
        return Err(format!("{what}: no module loads at real 0 (the CAT)"));
    }
    // SM1's CAT: the hash table's (+10) and primary directory's (+18) entry counts less one, set
    // to the frames of main store, a power of two of at most 4,096 (the PD index is 12 bits)
    let frames = 1u64 << ((main_store / 512).min(4096)).ilog2();
    let count = ((frames - 1) as u16).to_be_bytes();
    image[0x10..0x12].copy_from_slice(&count);
    image[0x18..0x1A].copy_from_slice(&count);
    lines.push(format!("IML|   CAT+10, +18: hash table and primary directory {frames} entries (the frames of main store, at most 4,096)"));
    Ok(ImplLoad { image, lines })
}

/// The IMPL from `drive`, the load-source 62PC, for a main store of `main_store` bytes.
pub fn disk_impl(drive: &DiskImage, main_store: u64) -> Result<ImplLoad, String> {
    let what = "the IMPL from the 62PC's SCA directory page".to_string();
    let data = |c: usize, h: usize, s: usize| DiskImage::offset(c, h, s).map(|o| &drive.bytes[o + DiskImage::DATA_AT..o + DiskImage::SECTOR_BYTES]);
    let dir = data(0, 0, 0).expect("sector 0");
    // the page is a module: a header naming it (in EBCDIC letters, digits and national
    // characters) after X'100' bytes, as Link Load writes it
    let dir_module = Module::at(&dir[0x100..]).map(|m| m.name).unwrap_or_default();
    if dir_module.is_empty() || !dir_module.chars().all(|c| c.is_ascii_alphanumeric() || "#@$".contains(c)) {
        return Err(format!("{what}: cylinder 0 head 0 sector 0 holds no SCA directory page (its header names {dir_module:?}) -- Link Load writes it"));
    }
    let mut image = Vec::new();
    let mut lines = vec![format!("IML| {what} ({dir_module} at cylinder 0 head 0 sector 0)")];
    let mut placed = std::collections::BTreeSet::new();
    for e in dir[0x41..0xE0].chunks(3) {
        if e == [0, 0, 0] {
            continue;
        }
        let (c, h, s) = DiskImage::address(e[0], e[1], e[2]);
        // the item: its sectors' data on, consecutive from the first, as far as the drive goes
        let mut item = Vec::new();
        let (mut cy, mut hd, mut se) = (c, h, s);
        while let Some(d) = data(cy, hd, se) {
            item.extend_from_slice(d);
            if item.len() >= 0x200 {
                let blocks = item[0x120] as usize;
                let pages = (item[0x121] as usize) << 16 | (item[0x122] as usize) << 8 | item[0x123] as usize;
                if item.len() >= 0x100 + 256 * blocks + 512 * pages {
                    break;
                }
            }
            (cy, hd, se) = DiskImage::next(cy, hd, se);
        }
        let Some(m) = item.get(0x100..).and_then(Module::at) else { continue };
        if !(NUCLEUS..NUCLEUS + 0x0100_0000).contains(&m.load) || !placed.insert(m.name.clone()) {
            continue;
        }
        let real = (m.load - NUCLEUS) as usize;
        let text = m.text(512 * m.length).ok_or_else(|| format!("{what}: {} ends past the drive", m.name))?;
        place(&mut image, real, text, main_store, &format!("{what}: {}", m.name))?;
        lines.push(format!("IML|   {} \"{}\" from cylinder {c} head {h} sector {s}: {} pages at {:012X} = real {real:06X}", m.name, m.desc, m.length, m.load));
    }
    if image.len() < 0x58 {
        return Err(format!("{what}: no nucleus page loads at real 0 (the CAT)"));
    }
    // the main-store defective frame table (CAT+00, SC21-9037 Fig. 2-2), which the VMC's CAT
    // leaves zero for the IMPL to fill: the VMC's storage management copies CAT+02..07 as its
    // address, clears CAT+00 and walks it one bit a frame for CAT+18's count, a 1 marking the
    // frame's PDE.  The SCA tests main store first; here every frame is good: all bits zero.
    // Where the SCA puts it is not known: the last frames of main store (chosen here).
    if image[0..8] == [0; 8] {
        let bytes = (main_store / 512 / 8) as usize;
        #[allow(clippy::manual_div_ceil)] // div_ceil (Rust 1.73) is past the 1.71 floor
        let real = main_store as usize - (bytes + 511) / 512 * 512;
        place(&mut image, real, &vec![0; bytes], main_store, &format!("{what}: the defective frame table"))?;
        let va = ((0x0100 + (real >> 16)) as u64) << 16 | (real & 0xFFFF) as u64;
        image[2..8].copy_from_slice(&va.to_be_bytes()[2..]);
        lines.push(format!("IML|   CAT+00: the defective frame table, {bytes} bytes (one bit a frame, none defective) at {va:012X} = real {real:06X}"));
    }
    Ok(ImplLoad { image, lines })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A module: name, load address, header length field, text.
    fn module(name: &str, load: u64, length: usize, text: &[u8]) -> Vec<u8> {
        let mut m = vec![0u8; 256];
        m[..8].copy_from_slice(&solstice_formats::ebcdic::cp037_encode(&format!("{name:8}")).unwrap());
        m[0x20] = 1;
        m[0x21..0x24].copy_from_slice(&(length as u32).to_be_bytes()[1..]);
        m[0x24..0x2A].copy_from_slice(&load.to_be_bytes()[2..]);
        m.extend_from_slice(text);
        m
    }

    #[test]
    fn the_left_switch_selects_the_source() {
        assert_eq!(ImplSource::of_left_switch(2), Some(ImplSource::Magazine));
        assert_eq!(ImplSource::of_left_switch(5), Some(ImplSource::Disk));
        assert_eq!(ImplSource::of_left_switch(9), None);
    }

    /// The disk IMPL places the items that load in the nucleus group, by their page counts, and
    /// passes over the SCA's own items.
    #[test]
    fn the_disk_impl_places_the_nucleus_from_the_sca_directory() {
        let mut drive = DiskImage { path: None, bytes: vec![0; DiskImage::BYTES], held: None };
        let mut put = |c: usize, h: usize, s: usize, bytes: &[u8]| {
            let (mut c, mut h, mut s) = (c, h, s);
            for chunk in bytes.chunks(512) {
                let o = DiskImage::offset(c, h, s).unwrap() + DiskImage::DATA_AT;
                drive.bytes[o..o + chunk.len()].copy_from_slice(chunk);
                (c, h, s) = DiskImage::next(c, h, s);
            }
        };
        let mut dir = vec![0u8; 0x100];
        dir[0x41..0x44].copy_from_slice(&[0x80, 0x28, 0x02]); // cylinder 2 head 10 sector 0
        dir[0x44..0x47].copy_from_slice(&[0x80, 0x14, 0x01]); // cylinder 1 head 5 sector 0
        dir[0x47..0x4A].copy_from_slice(&[0x86, 0x28, 0x02]); // an SCA overlay at cylinder 2 head 10 sector 3
        let mut cat = vec![0u8; 512];
        cat[0x50..0x58].copy_from_slice(&[0x10, 0, 0, 0, 1, 0, 0x0A, 0]);
        put(0, 0, 0, &[dir, module("DIRPAGE", 0, 65, &[])].concat());
        put(2, 10, 0, &[vec![0u8; 0x100], module("NUC00", NUCLEUS, 1, &cat)].concat());
        put(1, 5, 0, &[vec![0u8; 0x100], module("NUC02", NUCLEUS + 0x200, 2, &[0xAB; 1024])].concat());
        put(2, 10, 3, &[vec![0u8; 0x100], module("SCAOVL", 0x800, 2320, &[0xCD; 2320])].concat());
        let l = disk_impl(&drive, 1 << 20).unwrap();
        assert_eq!(&l.image[0x50..0x58], &cat[0x50..0x58]);
        assert!(l.image[0x200..0x600].iter().all(|&b| b == 0xAB));
        // the defective frame table: 2,048 frames, 256 bytes in the last frame of 1 MB
        assert_eq!(&l.image[2..8], &[0, 0, 1, 0x0F, 0xFE, 0x00]);
        assert_eq!(l.image.len(), (1 << 20) - 512 + 256);
        assert_eq!(l.lines.len(), 4, "{:?}", l.lines);
    }

    /// On IBM's SLV1A: SM1's nucleus at real 0 and the HMC overlay at X'19800', and the SM1
    /// image byte for byte what an independent extraction of it made for a 1 MB machine.
    /// `SOLSTICE_S38_SLV1A` names the diskette image and `SOLSTICE_S38_TOY` the SM1 image;
    /// without both the test passes vacuously, as the V3R2 tests do without `SOLSTICE_V3R2_TAP`.
    #[test]
    fn the_alternate_impl_from_slv1a_matches_the_sm1_image() {
        let (Ok(slv1a), Ok(toy)) = (std::env::var("SOLSTICE_S38_SLV1A"), std::env::var("SOLSTICE_S38_TOY")) else { return };
        let (slv1a, toy) = (std::fs::read(slv1a).unwrap(), std::fs::read(toy).unwrap());
        let l = alternate_impl(&Diskette::new(1, slv1a), 1 << 20).unwrap();
        assert_eq!(&l.image[..toy.len()], &toy[..], "the SM1 image");
        assert!(l.image[toy.len()..0x19800].iter().all(|&b| b == 0));
        assert_eq!(l.image.len(), 0x19800 + 1440, "the HMC overlay at X'19800'");
        // the two modules placed, each line naming the module the diskette's directory lists
        assert_eq!(l.lines.iter().filter(|x| x.contains(" = real ")).count(), 2, "{:?}", l.lines);
        assert!(l.lines.iter().any(|x| x.ends_with("= real 000000")) && l.lines.iter().any(|x| x.ends_with("= real 019800")), "{:?}", l.lines);
    }

    #[test]
    fn a_drive_without_the_directory_page_is_refused() {
        let drive = DiskImage { path: None, bytes: vec![0; DiskImage::BYTES], held: None };
        assert!(disk_impl(&drive, 1 << 20).unwrap_err().contains("Link Load"));
    }
}
