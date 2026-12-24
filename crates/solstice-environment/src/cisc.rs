//! The CISC image kind: OS/400 V3R2's licensed internal code on a 9402 (an A02 or F02), D-IPLed
//! from its install tape or IPLed from the load-source disk.
//!
//! **Concepts.**  On the RISC machine the environment places the load source's objects where the
//! image's load table says (`placement`).  On the CISC machine what stands in its place is the
//! **IML hand-over**: before the first IMPI instruction the service processor has loaded the
//! horizontal microcode, and HLIC has placed three loads of the tape's first file (QFILEIML) in
//! main store -- 80700810 (the CAT/MCA page) at 0, 80700820 (the HMC overlay's 64 KB) at
//! 0x10000, 80700800 (the VLIC pre-paging bundle) at 0x60000 -- and written what VLIC reads
//! before writing it (the main-storage VPD, MCA fields, the SP's storage fields).  The loads are
//! read here from the very cartridge the tape unit holds (`solstice_media::v3r2`); the
//! values HLIC and the SP leave are not given by any source: they are **assumed values**, not
//! taken from a real machine (`solstice_machine_impi::handover::Contract`, each with what it is).
//! The emulator has no HMC and no HLIC: the IMPI system processor stands in for both.

use std::path::Path;

use solstice_machine_impi::handover::{ebcdic_model4, Bundle, Contract, MainStoreCards, ModelFeatureRecord, ModelFeatureTable, ModelTable, Poke, SystemVpd, BASE};
use solstice_media::v3r2::{DiskIplDirectory, ImlFile, IML_LOADS};

use crate::image::EnvironmentError;

/// What an image a machine declares is, and so how it is placed (`[machine] image`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ImageKind {
    /// RISC: SLIC placed from the install disc's (or the load source's) I_BASE objects, on the
    /// PowerPC AS processor.
    #[default]
    RiscIBase,
    /// CISC: V3R2's VLIC from the install tape's QFILEIML, the IML hand-over, on the IMPI
    /// system processor.
    CiscV3r2Tape,
    /// A System/38 toy: a flat image (an IMP program with its CAT at 0) loaded at real 0, on the
    /// IMPI processor as `Arch::S38` (`crate::s38`).
    S38Toy,
    /// A System/38 that IMPLs from its media as the rotary switches say: the alternate IMPL from
    /// the Service Library diskette, or the IMPL from the load-source 62PC.
    S38,
}

impl ImageKind {
    pub const ALL: [ImageKind; 4] = [ImageKind::RiscIBase, ImageKind::CiscV3r2Tape, ImageKind::S38Toy, ImageKind::S38];

    /// The name the chassis file gives it.
    pub const fn name(self) -> &'static str {
        match self {
            ImageKind::RiscIBase => "risc-i-base",
            ImageKind::CiscV3r2Tape => "cisc-v3r2-tape",
            ImageKind::S38Toy => "s38-toy",
            ImageKind::S38 => "s38",
        }
    }

    /// The CISC AS/400's image (V3R2 on the 9402).
    pub fn is_cisc(self) -> bool {
        self == ImageKind::CiscV3r2Tape
    }

    /// A System/38 image (a toy's flat image, or the machine that IMPLs from its media).
    pub fn is_s38(self) -> bool {
        matches!(self, ImageKind::S38Toy | ImageKind::S38)
    }

    /// An image the IMPI processor runs (the CISC AS/400's or a System/38's).
    pub fn is_impi(self) -> bool {
        self.is_cisc() || self.is_s38()
    }
}

impl std::fmt::Display for ImageKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.name())
    }
}

impl std::str::FromStr for ImageKind {
    type Err = ();
    fn from_str(s: &str) -> Result<ImageKind, ()> {
        ImageKind::ALL.into_iter().find(|k| k.name() == s).ok_or(())
    }
}

/// The disk IPL's loads: the CAT/MCA page, the VLIC
/// nucleus' first two pages and the rest of it (LZ1-compressed on the disk), the HMC overlay.
pub const DISK_CAT: u32 = 0x8070_0810;
pub const DISK_NUCLEUS: u32 = 0x8070_0800;
pub const DISK_NUCLEUS_REST: u32 = 0x8070_0801;
pub const DISK_OVERLAY: u32 = 0x8070_0820;

/// Which copy of the licensed internal code a disk IPL loads: A or B (the B twins: LID bit
/// 0x8000, SP 0x0A8A bit 0x8000).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    A,
    B,
}

impl Side {
    /// The bit a load's LID carries on this side.
    pub const fn lid_bit(self) -> u32 {
        match self {
            Side::A => 0,
            Side::B => 0x8000,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Side::A => "A",
            Side::B => "B",
        }
    }
}

/// IPL parameters +16 (SP 0x0A96): the type of this IPL, 0 A, 1 B, 2 C, 3 D.  The type is not
/// the side: +0A's bit says which copy of the licensed internal code was loaded, this byte
/// which IPL the operator or the system asked for.  OS/400 V1R1's resource management reads it
/// (`RMINIT`: `TMBI 016(B5),03` and on) and writes it back to the service processor as the next
/// IPL's type (function 0x4C, sub-code 04 + the type); left 0, an IPL from the B side said A,
/// and the system's next restart came from the A side.  Later releases take the type
/// elsewhere (V2R3 says B over a 0 here).
pub const IPL_TYPE_PARAMETER: u64 = 0x0A96;

/// The IPL parameters' type field for an IPL of type `code` (its two low bits).
fn ipl_type_field(code: u8) -> (u64, Vec<u8>, &'static str) {
    (IPL_TYPE_PARAMETER, vec![code & 3], "IPL parameters +16: the IPL's type, 0 A, 1 B, 2 C, 3 D")
}

/// Where an IML takes its loads: the install cartridge (a D IPL) or the load-source disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImlSource {
    Tape,
    Disk(Side),
}

/// The IML hand-over of one IPL: the three loads from the cartridge (D) or the load-source disk
/// (A, B), and the contract.
#[derive(Clone)]
pub struct CiscPlacement {
    pub bundle: Bundle,
    pub contract: Contract,
    /// What the banner says of it.
    pub lines: Vec<String>,
}

impl CiscPlacement {
    /// The hand-over from the install tape at `tap` (a SIMH `.tap`) for the main store the
    /// cards `cards` present.
    pub fn from_cartridge(tap: &Path, cards: MainStoreCards, vpd: &SystemVpd) -> Result<CiscPlacement, EnvironmentError> {
        let mut f = ImlFile::open(tap).map_err(|e| EnvironmentError(format!("the install tape: {e}")))?;
        let mut lines = vec![format!(
            "IML| the install tape {}: {}QFILEIML {} blocks, {} loads in its directory",
            tap.display(),
            match &f.volume {
                Some(v) => format!("volume {v}, "),
                None => "unlabelled, ".to_string(),
            },
            f.block_count(),
            f.loads.len()
        )];
        let mut got = Vec::new();
        for (id, what) in IML_LOADS {
            let v = f.load(id).map_err(|e| EnvironmentError(format!("the install tape: {e}")))?;
            lines.push(format!("IML| load {id:08X}: {} bytes, {what} (read from the cartridge)", v.len()));
            got.push(v);
        }
        let (vlic, cat, overlay) = (got.remove(0), got.remove(0), got.remove(0));
        if cat.len() < 0x200 || vlic.len() < 0x200 || cat[..0x200] != vlic[..0x200] {
            return Err(EnvironmentError("the install tape: load 80700810 is not the bundle's page 0".into()));
        }
        let table = model_table(vpd, |lid| load_bounded_tape_table(&mut f, lid, ModelTable::LEN));
        let feature_record = model_feature_record(vpd, |lid| load_bounded_tape_table(&mut f, lid, ModelFeatureTable::MAX_LEN));
        Self::hand_over(Bundle { vlic, cat, overlay: Some(overlay) }, cards, vpd, table, feature_record, lines, vec![ipl_type_field(3)], ImlSource::Tape)
    }

    /// The hand-over of an A or B IPL from the load-source disk image `img` that Restore LIC
    /// wrote, the loads of `side`, for an IPL of type `ipl_type` (0 A, 1 B, 2 C: the type the
    /// IPL parameters carry, which the side does not give -- a C IPL loads a side too).
    /// The SP finds IMD1 (sector 0, else 0x9F40) and the IPL directory it names.
    /// **The placement (probably so; no source states it)**: the loads a tape D IPL
    /// places, by the same LIDs, where the tape's go -- **80700810** (the CAT, rewritten by
    /// Restore LIC) at real 0; **80700800** (2 pages, uncompressed) followed by **80700801**
    /// (LZ1-compressed: flag bit 31; its directory VA right after 80700800's pages) at real
    /// 0x60000, the VLIC nucleus, whose pointers the CAT holds; the first 64 KB of
    /// **80700820** at real 0x10000 (MCA+08's length).  Who
    /// decompresses (HLIC, perhaps by the CAT's own LZ1 routine) is not known; the emulator does it
    /// for HLIC.
    pub fn from_disk(img: &Path, cards: MainStoreCards, vpd: &SystemVpd, side: Side, ipl_type: u8) -> Result<CiscPlacement, EnvironmentError> {
        let mut d = DiskIplDirectory::open(img).map_err(|e| EnvironmentError(format!("the load-source disk: {e}")))?;
        let ab = side.lid_bit();
        let mut lines = vec![format!(
            "IML| the load-source disk {}: IMD1 at sector {:#x}, its IPL directory at sector {:#x} ({} pages), {} loads; side {} (LID bit 0x8000 {})",
            img.display(),
            d.imd1_sector,
            d.at.0,
            d.at.1,
            d.entries.len(),
            side.name(),
            if side == Side::B { "set" } else { "clear" }
        )];
        // V3's IPL directory splits the nucleus in two loads; V2R1's holds 80700800 as one
        // uncompressed load and no 80700801
        let split = d.entry(DISK_NUCLEUS_REST | ab).is_ok();
        let mut get = |id: u32, what: &str| -> Result<Vec<u8>, EnvironmentError> {
            let e = d.entry(id | ab).map_err(|e| EnvironmentError(format!("the load-source disk: {e}")))?;
            let v = d.load_expanded(id | ab).map_err(|e| EnvironmentError(format!("the load-source disk: {e}")))?;
            lines.push(format!(
                "IML| load {:08X}: sector {:#x}, {} pages{}, VA {:012X} -> {} bytes, {what} (read from the disk; the placement assumed)",
                id | ab,
                e.sector,
                e.pages,
                if e.compressed() { ", LZ1-compressed (flag bit 31)" } else { "" },
                e.va,
                v.len()
            ));
            Ok(v)
        };
        let cat = get(DISK_CAT, "the CAT/MCA page, to real 0")?;
        // the nucleus: 2 pages, then the rest LZ1-compressed (V3); or one load (V2R1)
        let mut vlic = get(DISK_NUCLEUS, if split { "the VLIC nucleus' first pages, to real 0x60000" } else { "the VLIC nucleus, one load, to real 0x60000" })?;
        if split {
            vlic.extend(get(DISK_NUCLEUS_REST, "the rest of the VLIC nucleus, expanded, right after them")?);
        }
        let mut overlay = get(DISK_OVERLAY, "the HMC overlay area, its first 64 KB to real 0x10000")?;
        overlay.truncate(0x10000);
        if cat.len() < 0x200 {
            return Err(EnvironmentError(format!("the load-source disk: load {DISK_CAT:08X} is shorter than a page")));
        }
        let top = BASE as usize + vlic.len();
        if top as u64 > Contract::DISK_IPL_PD {
            return Err(EnvironmentError(format!("the load-source disk: the nucleus ends at {top:#x}, over the primary directory at {:#x}", Contract::DISK_IPL_PD)));
        }
        // the IPL parameters of a disk IPL, as Restore LIC stages them for it (assumed values,
        // the ones `boot --ipl A|B` needs to start as the re-IPL does); the contract's own
        // fields agree
        let sp = vec![
            (0x0A80, vec![0x41], "IPL parameters +0: 0x41, the flags of a disk IPL"),
            (0x0A86, vec![0x01, 0x00], "IPL parameters +6: the load-source address, 0x0100"),
            (0x0A8A, (side.lid_bit() as u16).to_be_bytes().to_vec(), "IPL parameters +0A: bit 0x8000 = the B side"),
            (0x0A8E, vec![0x01, 0x00], "IPL parameters +0E: the load-source address, 0x0100 (as +6)"),
            ipl_type_field(ipl_type),
        ];
        let table = model_table(vpd, |lid| load_bounded_disk_table(&mut d, lid | ab, ModelTable::LEN).ok().flatten());
        let feature_record = model_feature_record(vpd, |lid| match load_bounded_disk_table(&mut d, lid | ab, ModelFeatureTable::MAX_LEN) {
            Ok(Some(bytes)) => Some(bytes),
            Ok(None) if ab != 0 => match load_bounded_disk_table(&mut d, lid, ModelFeatureTable::MAX_LEN) {
                Ok(bytes) => bytes,
                Err(why) => {
                    lines.push(format!("IML| load {lid:08X}: ignored ({why})"));
                    None
                }
            },
            Ok(None) => None,
            Err(why) => {
                lines.push(format!("IML| load {:08X}: ignored ({why})", lid | ab));
                None
            }
        });
        Self::hand_over(Bundle { vlic, cat, overlay: Some(overlay) }, cards, vpd, table, feature_record, lines, sp, ImlSource::Disk(side))
    }

    /// The contract over `bundle` for the main store `cards` present, with `extra` SP storage fields; a
    /// disk IPL's has its primary directory above the run-time VLIC's reserved storage
    /// (`Contract::disk_ipl`).
    #[allow(clippy::too_many_arguments)]
    fn hand_over(
        bundle: Bundle,
        cards: MainStoreCards,
        vpd: &SystemVpd,
        table: Option<(u32, ModelTable)>,
        feature_record: Option<(u32, ModelFeatureRecord)>,
        mut lines: Vec<String>,
        extra: Vec<(u64, Vec<u8>, &'static str)>,
        source: ImlSource,
    ) -> Result<CiscPlacement, EnvironmentError> {
        let mut effective_vpd = vpd.clone();
        if effective_vpd.model_feature_record.is_none() {
            if let Some((lid, record)) = feature_record {
                lines.push(format!(
                    "IML| load {lid:08X}: the extended model-feature record for {} (feature {}), to system VPD +1E0..+1FF (real 0x1BE0..0x1BFF)",
                    vpd.lookup_model(),
                    vpd.feature,
                ));
                effective_vpd.model_feature_record = Some(record);
            } else if vpd.uses_extended_model_table() {
                lines.push(format!(
                    "IML| no extended model-feature table ({}) matched {} (feature {}); using structured system VPD fields",
                    ModelFeatureTable::LIDS.map(|l| format!("{l:08X}")).join(", "),
                    vpd.lookup_model(),
                    vpd.feature,
                ));
            }
        }
        let mut contract = Contract::of_cards(cards).with_system_vpd(&effective_vpd);
        if let ImlSource::Disk(_) = source {
            contract = contract.disk_ipl();
        }
        let model_label = if vpd.lookup_model() == vpd.display_model() {
            vpd.lookup_model().to_string()
        } else {
            format!("{} (model {})", vpd.lookup_model(), vpd.display_model())
        };
        match table {
            Some((lid, t)) => {
                lines.push(format!(
                    "IML| load {lid:08X}: the model table listing {model_label}, to the system VPD +200 (real 0x1C00, where resource management reads it), its first storage-card type {:02X} on the main-storage VPD's cards (an assumed value)",
                    t.card_types().next().unwrap_or(0)
                ));
                contract = contract.with_model_table(t);
            }
            None => lines.push(format!(
                "IML| no model table ({}) lists the model {model_label}: resource management will stop the IPL with machine check 0624",
                ModelTable::LIDS.map(|l| format!("{l:08X}")).join(", "),
            )),
        }
        for (at, bytes, why) in extra {
            contract.sp.push(Poke { at, bytes, why });
        }
        for p in &contract.mca() {
            lines.push(format!("IML| MCA+{:02X} = {} (assumed: {})", p.at, hex(&p.bytes), p.why));
        }
        let used: Vec<_> = contract.vpd.iter().filter(|e| e.0 & 0x8000 == 0).collect();
        for (k, &&(f1, lo, f2, hi)) in used.iter().enumerate() {
            lines.push(format!("IML| main-storage VPD at 0x1A00, card {}: {f1:04X} {lo:04X} {f2:04X} {hi:04X} (an assumed layout)", k + 1));
        }
        lines.push(format!("IML| main-storage VPD: {} card(s), {} unused entries", used.len(), contract.vpd.len() - used.len()));
        for p in &contract.system_vpd {
            lines.push(format!("IML| system VPD {:04X} = {} (assumed: {})", p.at, hex(&p.bytes), p.why));
        }
        for p in &contract.sp {
            lines.push(format!("IML| SP storage {:04X} = {} (assumed: {})", p.at, hex(&p.bytes), p.why));
        }
        lines.push(format!(
            "IML| PD at {:#x}, hash table at {:#x} ({} entries), HLIC message area at {:#x} (assumed)",
            contract.pd, contract.hlic.hash_table.bits(), contract.hlic.hash_entries, contract.hlic.spare_messages.bits()
        ));
        Ok(CiscPlacement { bundle, contract, lines })
    }

    /// The SP storage fields the hand-over leaves.
    pub fn sp_storage(&self) -> &[solstice_machine_impi::handover::Poke] {
        &self.contract.sp
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// Read a small table load from `f` only if its declared length does not exceed `max_len`.
/// Guards against untrusted tape headers declaring huge page counts before `ImlFile::load`
/// allocates `pages * 512`.
fn load_bounded_tape_table(f: &mut ImlFile, lid: u32, max_len: usize) -> Option<Vec<u8>> {
    let entry = f.loads.iter().find(|l| l.id == lid)?;
    if entry.len() > max_len {
        return None;
    }
    f.load(lid).ok()
}

/// Decompress a CISC LZ1 load while enforcing a strict upper bound on both wrapper and block
/// uncompressed lengths so untrusted disk metadata cannot trigger an unbounded allocation.
fn decode_lz1_bounded(blob: &[u8], max_len: usize) -> Result<Vec<u8>, String> {
    let be32 = |o: usize| -> Option<usize> {
        let end = o.checked_add(4)?;
        let s = blob.get(o..end)?;
        Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize)
    };
    let ulen = be32(4).ok_or_else(|| "the object's wrapper is cut short".to_string())?;
    if ulen == 0 {
        return Err("declared uncompressed length is zero".to_string());
    }
    if ulen > max_len {
        return Err(format!("declared uncompressed length {ulen} exceeds limit {max_len}"));
    }
    let mut out = Vec::with_capacity(ulen);
    let mut off = 0x10usize;
    while out.len() < ulen {
        let extent_off = off.checked_add(4).ok_or_else(|| "block header offset overflow".to_string())?;
        let ulen_off = off.checked_add(8).ok_or_else(|| "block header offset overflow".to_string())?;
        let extent = be32(extent_off).ok_or_else(|| format!("block header at {off:#x} is cut short"))?;
        let blk_ulen = be32(ulen_off).ok_or_else(|| format!("block header at {off:#x} is cut short"))?;
        let remaining = ulen - out.len();
        let block_end = off.checked_add(extent).ok_or_else(|| "block offset overflow".to_string())?;
        if extent < 0x0C || block_end > blob.len() || blk_ulen > remaining {
            return Err(format!("block at {off:#x} declares {blk_ulen} bytes (extent {extent}, blob {}), remaining {remaining}", blob.len()));
        }
        let (chunk, _) = solstice_media::lz1::decode(blob, off, Some(remaining)).map_err(|e| e.to_string())?;
        if chunk.len() != blk_ulen {
            return Err(format!("block at {off:#x} gave {} bytes, header says {blk_ulen}", chunk.len()));
        }
        out.extend_from_slice(&chunk);
        off = block_end;
    }
    Ok(out)
}

/// Read a small table load from a disk IPL directory with strict size bounds on both raw pages and
/// LZ1-expanded bytes. Returns `Ok(None)` when `lid` is absent from the directory and `Err` when
/// `lid` is present but oversized, unreadable, or fails decompression.
fn load_bounded_disk_table(d: &mut DiskIplDirectory, lid: u32, max_len: usize) -> Result<Option<Vec<u8>>, String> {
    let Ok(e) = d.entry(lid) else {
        return Ok(None);
    };
    let raw_bytes = u64::from(e.pages).checked_mul(512).ok_or_else(|| format!("page count {} overflows", e.pages))?;
    // Compressed entries include the 16-byte LZ1 wrapper, 12-byte block headers, and whole-page
    // rounding, so a 512-byte expanded table can span two stored pages on disk.
    let max_raw = if e.compressed() {
        max_len.saturating_add(max_len / 4).saturating_add(0x400)
    } else {
        max_len
    };
    if raw_bytes > max_raw as u64 {
        return Err(format!("declared size {raw_bytes} bytes exceeds limit {max_raw}"));
    }
    let raw = d.load(lid).map_err(|err| err.to_string())?;
    if !e.compressed() {
        return Ok(Some(raw));
    }
    decode_lz1_bounded(&raw, max_len).map(Some)
}

/// The model table among [`ModelTable::LIDS`] that lists `vpd`'s lookup model, read by `load`.
fn model_table(vpd: &SystemVpd, mut load: impl FnMut(u32) -> Option<Vec<u8>>) -> Option<(u32, ModelTable)> {
    let lookup = vpd.lookup_model();
    ModelTable::LIDS
        .into_iter()
        .find_map(|lid| load(lid).and_then(ModelTable::new).filter(|t| t.lists(lookup)).map(|t| (lid, t)))
}

/// The 32-byte system VPD model-feature record from [`ModelFeatureTable::LIDS`] (`818002F1`) for
/// `vpd`'s lookup model and feature, when `vpd` asks for the extended model-feature table and no
/// record was supplied directly.
fn model_feature_record(vpd: &SystemVpd, mut load: impl FnMut(u32) -> Option<Vec<u8>>) -> Option<(u32, ModelFeatureRecord)> {
    if vpd.model_feature_record.is_some() || !vpd.uses_extended_model_table() {
        return None;
    }
    let lookup = vpd.lookup_model();
    let display = ebcdic_model4(vpd.display_model());
    let feature = (!vpd.feature.trim().is_empty()).then_some(vpd.feature.as_str());
    ModelFeatureTable::LIDS.into_iter().find_map(|lid| {
        load(lid)
            .and_then(ModelFeatureTable::new)
            .and_then(|t| t.record(lookup, feature))
            .filter(|r| r.display_model_bytes() == &display[..] && r.io_register_tables() > 0)
            .map(|r| (lid, r))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kinds_are_named_once() {
        for k in ImageKind::ALL {
            assert_eq!(k.name().parse::<ImageKind>(), Ok(k));
        }
        assert!("CISC-V3R2-TAPE".parse::<ImageKind>().is_err());
        assert_eq!(ImageKind::default(), ImageKind::RiscIBase);
    }

    /// The IPL parameters carry the type at +16 of the block at SP 0x0A80, one byte, A..D as
    /// 0..3 (what OS/400 V1R1's RMINIT tests there).
    #[test]
    fn the_ipl_type_is_at_plus_16_of_the_ipl_parameters() {
        for (code, t) in [(0u8, "A"), (1, "B"), (2, "C"), (3, "D")] {
            let (at, bytes, _) = ipl_type_field(code);
            assert_eq!((at, bytes), (0x0A80 + 0x16, vec![code]), "type {t}");
        }
    }

    fn ebcdic(s: &str, n: usize) -> Vec<u8> {
        solstice_machine_impi::handover::ebcdic(s, n)
    }

    fn synthetic_v3r2_model_table() -> Vec<u8> {
        let mut b = vec![0u8; ModelTable::LEN];
        b[0] = 3;
        b[1..6].copy_from_slice(&[[0x40].as_slice(), &ebcdic("A02", 3), &[0x08]].concat());
        b[6..11].copy_from_slice(&[[0x40].as_slice(), &ebcdic("F02", 3), &[0x08]].concat());
        b[11..16].copy_from_slice(&[[0x40].as_slice(), &ebcdic("00B", 3), &[0x08]].concat());
        b[0x100] = 1;
        b[0x101..0x106].copy_from_slice(&[[0xF2].as_slice(), &ebcdic("3147", 4)].concat());
        b
    }

    fn expected_9404_200_record() -> [u8; 32] {
        [
            0x02, 0x00, 0x00, 0x00,
            0xF2, 0xF0, 0xF3, 0xF0,
            0x40, 0xF0, 0xF0, 0xC2,
            0x40, 0xF2, 0xF0, 0xF0,
            0x00, 0x19, 0x01, 0x01,
            0xF2, 0xF0, 0xF3, 0xF0,
            0x06, 0x06, 0x06, 0x00,
            0x00, 0x00, 0x00, 0x00,
        ]
    }

    fn synthetic_extended_model_feature_table() -> Vec<u8> {
        let f02_row = ModelFeatureRecord::from_fields(
            [0x01, 0x00, 0x00, 0x00],
            "2584",
            "F02",
            "F02",
            [0x10, 0x20, 0x01, 0x02],
            "2584",
            [0; 8],
        )
        .to_table_row();
        let m200_row = ModelFeatureRecord::from_fields(
            [0x02, 0x00, 0x00, 0x00],
            "2030",
            "00B",
            "200",
            [0x00, 0x19, 0x01, 0x01],
            "2030",
            [0x06, 0x06, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00],
        )
        .to_table_row();
        let mut page = vec![0u8; 0x200];
        page[0x00..0x20].copy_from_slice(&f02_row);
        page[0x20..0x40].copy_from_slice(&m200_row);
        page[0x40..0x44].copy_from_slice(&[0x9F; 4]);
        page
    }

    fn write_tap_record(out: &mut Vec<u8>, data: &[u8]) {
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        if data.len() & 1 == 1 {
            out.push(0);
        }
        out.extend((data.len() as u32).to_le_bytes());
    }

    fn write_synthetic_tape(path: &Path, loads: &[(u32, Vec<u8>)]) {
        use std::io::Write;
        let mut t = Vec::new();
        let mut imd1 = vec![0xC9, 0xD4, 0xC4, 0xF1];
        imd1.resize(0x200, 0);
        imd1[0x0C..0x0E].copy_from_slice(&2u16.to_be_bytes());
        write_tap_record(&mut t, &imd1);
        write_tap_record(&mut t, &[0x40; 0x200]);

        let mut dir = vec![0u8; 0x20 + 0x20 * loads.len()];
        dir[0..4].copy_from_slice(&(0x8000_0000u32 | loads.len() as u32).to_be_bytes());
        for (k, (id, data)) in loads.iter().enumerate() {
            assert_eq!(data.len() % 512, 0);
            let blk = (k + 3) as u32;
            let pages = (data.len() / 512) as u32;
            let e = 0x20 + 0x20 * k;
            dir[e..e + 4].copy_from_slice(&id.to_be_bytes());
            dir[e + 4..e + 8].copy_from_slice(&blk.to_be_bytes());
            dir[e + 8..e + 12].copy_from_slice(&pages.to_be_bytes());
        }
        write_tap_record(&mut t, &dir);
        for (_, data) in loads {
            write_tap_record(&mut t, data);
        }
        t.extend([0u8; 4]);
        std::fs::File::create(path).unwrap().write_all(&t).unwrap();
    }

    fn write_synthetic_disk(path: &Path, loads: &[(u32, Vec<u8>)]) {
        use std::io::Write;
        let total_pages: usize = 2 + loads.iter().map(|(_, d)| d.len() / 512).sum::<usize>() + 2;
        let mut img = vec![0u8; total_pages * 520];
        let put_page = |img: &mut Vec<u8>, sector: usize, data: &[u8]| {
            img[sector * 520 + 8..sector * 520 + 8 + data.len()].copy_from_slice(data);
        };

        let mut imd1 = vec![0xC9, 0xD4, 0xC4, 0xF1];
        imd1.resize(0x200, 0);
        imd1[0x0A] = 1; // 1-page directory
        imd1[0x0C..0x0E].copy_from_slice(&1u16.to_be_bytes());
        put_page(&mut img, 0, &imd1);

        let mut dir = vec![0u8; 0x200];
        dir[0..4].copy_from_slice(&(0x8000_0000u32 | loads.len() as u32).to_be_bytes());
        let mut sector = 2u32;
        for (k, (id, data)) in loads.iter().enumerate() {
            assert_eq!(data.len() % 512, 0);
            let pages = (data.len() / 512) as u32;
            let e = 0x20 + 0x20 * k;
            dir[e..e + 4].copy_from_slice(&id.to_be_bytes());
            dir[e + 4..e + 8].copy_from_slice(&sector.to_be_bytes());
            dir[e + 8..e + 12].copy_from_slice(&pages.to_be_bytes());
            for p in 0..pages as usize {
                put_page(&mut img, sector as usize + p, &data[p * 512..(p + 1) * 512]);
            }
            sector += pages;
        }
        put_page(&mut img, 1, &dir);
        std::fs::File::create(path).unwrap().write_all(&img).unwrap();
    }

    #[test]
    fn pseudomodel_00b_resolves_v3r2_tables_from_tape_and_disk_leaving_existing_models_unchanged() {
        let cards = MainStoreCards::of(8).unwrap();
        let mt_bytes = synthetic_v3r2_model_table();
        let ft_bytes = synthetic_extended_model_feature_table();
        let expected_record = expected_9404_200_record();

        let vpd_200 = SystemVpd::new("200", "2030")
            .with_pseudomodel("00B")
            .with_cs_lid(0x8480_0030)
            .with_processor_pseudomodel("00B");
        let vpd_f02 = SystemVpd::new("F02", "2584");

        // Direct table lookup helpers.
        let (lid, mt) = model_table(&vpd_200, |id| (id == 0x8180_02F0).then(|| mt_bytes.clone())).expect("00B resolves 818002F0");
        assert_eq!(lid, 0x8180_02F0);
        assert!(mt.lists("00B"));
        let (ft_lid, rec) = model_feature_record(&vpd_200, |id| (id == 0x8180_02F1).then(|| ft_bytes.clone())).expect("00B resolves 818002F1");
        assert_eq!(ft_lid, 0x8180_02F1);
        assert_eq!(rec.bytes(), &expected_record);
        assert_eq!(model_feature_record(&vpd_f02, |id| (id == 0x8180_02F1).then(|| ft_bytes.clone())), None, "existing F02 stays unchanged");

        // End-to-end from install tape (D IPL).
        let cat = vec![0xAA; 0x200];
        let mut vlic = cat.clone();
        vlic.extend(vec![0u8; 0x600]);
        let overlay = vec![0u8; 0x200];
        let tap_path = std::env::temp_dir().join(format!("solstice-env-m200-{}.tap", std::process::id()));
        write_synthetic_tape(
            &tap_path,
            &[
                (0x8070_0800, vlic.clone()),
                (0x8070_0810, cat.clone()),
                (0x8070_0820, overlay.clone()),
                (0x8180_02F0, mt_bytes.clone()),
                (0x8180_02F1, ft_bytes.clone()),
            ],
        );

        let placed_200 = CiscPlacement::from_cartridge(&tap_path, cards, &vpd_200).unwrap();
        assert!(placed_200.contract.model_table.as_ref().unwrap().lists("00B"));
        assert!(placed_200.lines.iter().any(|l| l.contains("load 818002F0") && l.contains("00B (model 200)")));
        assert!(placed_200.lines.iter().any(|l| l.contains("load 818002F1")));
        let mem_200 = placed_200.contract.main_store_image(&placed_200.bundle).unwrap();
        assert_eq!(&mem_200[0x1A40..0x1A4C], &[0x84, 0x80, 0x00, 0x30, 0xF2, 0xF0, 0xF3, 0xF0, 0x40, 0xF0, 0xF0, 0xC2]);
        assert_eq!(&mem_200[0x1BE0..0x1C00], &expected_record);
        assert_eq!(&mem_200[0x1C00..0x1E00], &mt_bytes[..]);

        // Existing F02 on the exact same tape (which includes 818002F1) keeps legacy VPD bytes.
        let placed_f02 = CiscPlacement::from_cartridge(&tap_path, cards, &vpd_f02).unwrap();
        let mem_f02 = placed_f02.contract.main_store_image(&placed_f02.bundle).unwrap();
        assert_eq!(&mem_f02[0x1BE0..0x1BE9], &[0; 9]);
        assert_eq!(&mem_f02[0x1BE9..0x1BEC], &ebcdic("F02", 3)[..]);
        assert_eq!(mem_f02[0x1BF2], 0x08);
        assert_eq!(&mem_f02[0x1BF4..0x1BF8], &ebcdic("2584", 4)[..]);
        let _ = std::fs::remove_file(&tap_path);

        // End-to-end from load-source disk (Side A and Side B, with and without 818002F1).
        let disk_path = std::env::temp_dir().join(format!("solstice-env-m200-{}.img", std::process::id()));
        for (side, ipl_type) in [(Side::A, 0u8), (Side::B, 1u8)] {
            let ab = side.lid_bit();
            write_synthetic_disk(
                &disk_path,
                &[
                    (DISK_CAT | ab, cat.clone()),
                    (DISK_NUCLEUS | ab, vlic.clone()),
                    (DISK_OVERLAY | ab, overlay.clone()),
                    (0x8180_02F0 | ab, mt_bytes.clone()),
                    (0x8180_02F1 | ab, ft_bytes.clone()),
                ],
            );
            let placed = CiscPlacement::from_disk(&disk_path, cards, &vpd_200, side, ipl_type).unwrap();
            assert!(placed.contract.model_table.as_ref().unwrap().lists("00B"));
            let mem = placed.contract.main_store_image(&placed.bundle).unwrap();
            assert_eq!(&mem[0x1A40..0x1A4C], &[0x84, 0x80, 0x00, 0x30, 0xF2, 0xF0, 0xF3, 0xF0, 0x40, 0xF0, 0xF0, 0xC2]);
            assert_eq!(&mem[0x1BE0..0x1C00], &expected_record);
        }

        // Disk without 818002F1 falls back cleanly to structured VPD fields.
        write_synthetic_disk(
            &disk_path,
            &[
                (DISK_CAT, cat),
                (DISK_NUCLEUS, vlic),
                (DISK_OVERLAY, overlay),
                (0x8180_02F0, mt_bytes),
            ],
        );
        let fallback = CiscPlacement::from_disk(&disk_path, cards, &vpd_200, Side::A, 0).unwrap();
        assert!(fallback.contract.model_table.as_ref().unwrap().lists("00B"));
        let mem = fallback.contract.main_store_image(&fallback.bundle).unwrap();
        assert_eq!(&mem[0x1BE4..0x1BE8], &ebcdic("2030", 4)[..]);
        assert_eq!(&mem[0x1BE8..0x1BEC], &[0x40, 0xF0, 0xF0, 0xC2]);
        assert_eq!(&mem[0x1BEC..0x1BF0], &[0x40, 0xF2, 0xF0, 0xF0]);
        assert_eq!(mem[0x1BF2], 0x01);
        assert_eq!(&mem[0x1BF4..0x1BF8], &ebcdic("2030", 4)[..]);
        let _ = std::fs::remove_file(&disk_path);
    }

    #[test]
    fn model_feature_table_rejects_oversized_or_corrupt_media_without_silent_fallback() {
        let cards = MainStoreCards::of(8).unwrap();
        let vpd_200 = SystemVpd::new("200", "2030").with_pseudomodel("00B").with_cs_lid(0x8480_0030).with_processor_pseudomodel("00B");

        // Mismatched display model or zero bus-table count is rejected by `model_feature_record`.
        let wrong_display = ModelFeatureRecord::from_fields([0x02, 0, 0, 0], "2030", "00B", "999", [0x00, 0x19, 0x01, 0x01], "2030", [0; 8]).to_table_row();
        assert_eq!(model_feature_record(&vpd_200, |_| Some(wrong_display.to_vec())), None);
        let zero_bus = ModelFeatureRecord::from_fields([0x02, 0, 0, 0], "2030", "00B", "200", [0x00, 0x19, 0x00, 0x01], "2030", [0; 8]).to_table_row();
        assert_eq!(model_feature_record(&vpd_200, |_| Some(zero_bus.to_vec())), None);

        // Crafted tape declaring huge `818002F1` page count is ignored before allocation.
        let cat = vec![0xAA; 0x200];
        let mut vlic = cat.clone();
        vlic.extend(vec![0u8; 0x600]);
        let overlay = vec![0u8; 0x200];
        let mt_bytes = synthetic_v3r2_model_table();
        let tap_path = std::env::temp_dir().join(format!("solstice-env-m200-oversized-{}.tap", std::process::id()));
        {
            use std::io::Write;
            let loads = vec![
                (0x8070_0800u32, vlic.clone(), (vlic.len() / 512) as u32),
                (0x8070_0810u32, cat.clone(), 1),
                (0x8070_0820u32, overlay.clone(), 1),
                (0x8180_02F0u32, mt_bytes.clone(), 1),
                (0x8180_02F1u32, vec![0u8; 0x200], 0x00FF_FFFF),
            ];
            let mut t = Vec::new();
            let mut imd1 = vec![0xC9, 0xD4, 0xC4, 0xF1];
            imd1.resize(0x200, 0);
            imd1[0x0C..0x0E].copy_from_slice(&2u16.to_be_bytes());
            write_tap_record(&mut t, &imd1);
            write_tap_record(&mut t, &[0x40; 0x200]);
            let mut dir = vec![0u8; 0x20 + 0x20 * loads.len()];
            dir[0..4].copy_from_slice(&(0x8000_0000u32 | loads.len() as u32).to_be_bytes());
            for (k, (id, _, pages)) in loads.iter().enumerate() {
                let blk = (k + 3) as u32;
                let e = 0x20 + 0x20 * k;
                dir[e..e + 4].copy_from_slice(&id.to_be_bytes());
                dir[e + 4..e + 8].copy_from_slice(&blk.to_be_bytes());
                dir[e + 8..e + 12].copy_from_slice(&pages.to_be_bytes());
            }
            write_tap_record(&mut t, &dir);
            for (_, data, _) in &loads {
                write_tap_record(&mut t, data);
            }
            t.extend([0u8; 4]);
            std::fs::File::create(&tap_path).unwrap().write_all(&t).unwrap();
        }
        let placed = CiscPlacement::from_cartridge(&tap_path, cards, &vpd_200).unwrap();
        assert!(placed.lines.iter().any(|l| l.contains("no extended model-feature table")));
        let _ = std::fs::remove_file(&tap_path);

        // Corrupt/oversized Side B `818082F1` emits an IML warning instead of silently falling back to Side A.
        let disk_path = std::env::temp_dir().join(format!("solstice-env-m200-corrupt-b-{}.img", std::process::id()));
        {
            use std::io::Write;
            let ft_a = synthetic_extended_model_feature_table();
            let ab = Side::B.lid_bit();
            let mut corrupt_lz1 = vec![0u8; 0x200];
            corrupt_lz1[4..8].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
            let loads: Vec<(u32, Vec<u8>, u32, u32)> = vec![
                (DISK_CAT | ab, cat, 1, 0),
                (DISK_NUCLEUS | ab, vlic, 4, 0),
                (DISK_OVERLAY | ab, overlay, 1, 0),
                (0x8180_02F0 | ab, mt_bytes, 1, 0),
                (0x8180_02F1, ft_a, 1, 0),
                (0x8180_02F1 | ab, corrupt_lz1, 1, 0x8000_0000), // marked compressed with huge ulen
            ];
            let total_pages: usize = 2 + loads.iter().map(|(_, d, _, _)| d.len() / 512).sum::<usize>() + 2;
            let mut img = vec![0u8; total_pages * 520];
            let put_page = |img: &mut Vec<u8>, sector: usize, data: &[u8]| {
                img[sector * 520 + 8..sector * 520 + 8 + data.len()].copy_from_slice(data);
            };
            let mut imd1 = vec![0xC9, 0xD4, 0xC4, 0xF1];
            imd1.resize(0x200, 0);
            imd1[0x0A] = 1;
            imd1[0x0C..0x0E].copy_from_slice(&1u16.to_be_bytes());
            put_page(&mut img, 0, &imd1);
            let mut dir = vec![0u8; 0x200];
            dir[0..4].copy_from_slice(&(0x8000_0000u32 | loads.len() as u32).to_be_bytes());
            let mut sector = 2u32;
            for (k, (id, data, pages, flags)) in loads.iter().enumerate() {
                let e = 0x20 + 0x20 * k;
                dir[e..e + 4].copy_from_slice(&id.to_be_bytes());
                dir[e + 4..e + 8].copy_from_slice(&sector.to_be_bytes());
                dir[e + 8..e + 12].copy_from_slice(&pages.to_be_bytes());
                dir[e + 12..e + 16].copy_from_slice(&flags.to_be_bytes());
                for p in 0..(data.len() / 512) {
                    put_page(&mut img, sector as usize + p, &data[p * 512..(p + 1) * 512]);
                }
                sector += (data.len() / 512) as u32;
            }
            put_page(&mut img, 1, &dir);
            std::fs::File::create(&disk_path).unwrap().write_all(&img).unwrap();
        }
        let placed_b = CiscPlacement::from_disk(&disk_path, cards, &vpd_200, Side::B, 1).unwrap();
        assert!(placed_b.lines.iter().any(|l| l.contains("load 818082F1: ignored")));
        assert!(placed_b.lines.iter().any(|l| l.contains("no extended model-feature table")));
        let _ = std::fs::remove_file(&disk_path);

        // Truncated LZ1 block extent fails closed in `decode_lz1_bounded`.
        let mut trunc = vec![0u8; 0x20];
        trunc[4..8].copy_from_slice(&32u32.to_be_bytes());
        trunc[0x10..0x14].copy_from_slice(&solstice_media::lz1::MAGIC.to_be_bytes());
        trunc[0x14..0x18].copy_from_slice(&0x100u32.to_be_bytes()); // extent past blob.len()
        trunc[0x18..0x1C].copy_from_slice(&32u32.to_be_bytes());
        assert!(decode_lz1_bounded(&trunc, ModelFeatureTable::MAX_LEN).is_err());

        // A valid 512-byte ModelTable stored across 2 compressed pages (1024 raw bytes) still
        // decodes cleanly when `max_len == ModelTable::LEN`.
        let mt_raw = synthetic_v3r2_model_table();
        let mut bits: Vec<u8> = Vec::new();
        let mut cur = 0u8;
        let mut used = 0u8;
        let mut push_bit = |b: u8| {
            cur = (cur << 1) | (b & 1);
            used += 1;
            if used == 8 {
                bits.push(cur);
                cur = 0;
                used = 0;
            }
        };
        for &byte in &mt_raw {
            push_bit(0); // literal flag
            for shift in (0..8).rev() {
                push_bit((byte >> shift) & 1);
            }
        }
        if used > 0 {
            bits.push(cur << (8 - used));
        }
        let block_extent = 0x0C + bits.len();
        let mut comp = vec![0u8; 0x400]; // 2 full pages (> 512 bytes)
        comp[4..8].copy_from_slice(&(mt_raw.len() as u32).to_be_bytes());
        comp[0x10..0x14].copy_from_slice(&solstice_media::lz1::MAGIC.to_be_bytes());
        comp[0x14..0x18].copy_from_slice(&(block_extent as u32).to_be_bytes());
        comp[0x18..0x1C].copy_from_slice(&(mt_raw.len() as u32).to_be_bytes());
        comp[0x1C..0x1C + bits.len()].copy_from_slice(&bits);
        assert_eq!(decode_lz1_bounded(&comp, ModelTable::LEN).unwrap(), mt_raw);
    }
}
