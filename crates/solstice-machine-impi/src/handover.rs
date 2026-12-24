//! The IML loads and the hand-over: what the service processor and the horizontal microcode
//! (HLIC) leave in main store before the first VLIC instruction runs.
//!
//! **Concepts.** At IPL the AS/400's service processor (SP) loads the horizontal microcode into
//! the processor's control store and the vertical licensed internal code (VLIC, itself IMPI) into
//! main store, then starts the processor; HLIC builds its own tables and dispatches the first
//! task on the prime task dispatching queue.  Three IML loads of the V3R2 install
//! tape go into main store:
//!
//! | Load | Real address | What |
//! |---|---|---|
//! | 80700810 | 0 | page 0 of the bundle again: the CAT/MCA (HLIC's control area), byte-identical to the bundle's first 512 bytes |
//! | 80700820 | 0x10000 | 64 KB of zeros: the HMC overlay area (CAT+0x0A) |
//! | 80700800 | 0x60000 | the VLIC pre-paging bundle (446,464 bytes) |
//!
//! Everything else VLIC reads before writing it is what HLIC and the SP leave:
//! [`Contract`] holds those values.  [`Contract::processor`] builds the IMPI processor over
//! main store as the hand-over leaves it.

use std::path::Path;

use solstice_cpu_impi::address::RealAddress;
use solstice_cpu_impi::system::{observe::Observer, Bus, HlicLayout, SysImpi, VR};

/// Where the bundle (80700800) is placed (the module map reads it there).
pub use crate::modules::BASE;
/// 8 MB: the smallest main store an A02 or F02 takes.
pub const MS_DEFAULT: u64 = 8 << 20;

/// The three IML loads.
#[derive(Clone)]
pub struct Bundle {
    /// 80700800: the VLIC pre-paging bundle.
    pub vlic: Vec<u8>,
    /// 80700810: the CAT/MCA page (falls back to the bundle's page 0 when absent).
    pub cat: Vec<u8>,
    /// 80700820: the HMC overlay area, if present.
    pub overlay: Option<Vec<u8>>,
}

impl Bundle {
    /// Read `80700800.load`, `80700810.load` and `80700820.load` from `dir`.
    pub fn load(dir: &Path) -> std::io::Result<Self> {
        let vlic = std::fs::read(dir.join("80700800.load"))?;
        if vlic.len() < 0x200 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "80700800 is shorter than its first page"));
        }
        let cat =
            std::fs::read(dir.join("80700810.load")).unwrap_or_else(|_| vlic[..0x200].to_vec());
        let overlay = std::fs::read(dir.join("80700820.load")).ok();
        if cat.len() < 0x200 || vlic.len() < 0x200 || cat[..0x200] != vlic[..0x200] {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "80700810 != bundle page 0",
            ));
        }
        Ok(Bundle { vlic, cat, overlay })
    }
}

/// One hand-over value: where, the bytes, and what the field is.
#[derive(Clone, Debug)]
pub struct Poke {
    pub at: u64,
    pub bytes: Vec<u8>,
    pub why: &'static str,
}

/// Why the IML loads do not fit the main store they are placed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageError {
    /// The VLIC bundle (80700800) runs past the end of main store from [`BASE`].
    Bundle { len: usize, room: usize },
    /// The HMC overlay area (80700820) runs into the bundle at [`BASE`].
    Overlay { len: usize, room: usize },
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImageError::Bundle { len, room } => write!(f, "the VLIC bundle is {len:#x} bytes and main store holds {room:#x} from {BASE:#x}"),
            ImageError::Overlay { len, room } => write!(f, "the HMC overlay is {len:#x} bytes and {room:#x} lie between 0x10000 and the bundle"),
        }
    }
}

impl std::error::Error for ImageError {}

/// The SP/HLIC hand-over contract.  Each [`Poke`] says what its field is and what its value
/// means.
#[derive(Clone, Debug)]
pub struct Contract {
    /// Main store size in bytes.
    pub main_store: u64,
    /// The main-storage VPD at real 0x1A00 (MCA+0xB2 points there): 8 entries of
    /// `(flags, first 64 KB block, flags, last block)`; byte 0 bit 0x80 = entry unused (as
    /// VLIC's walk skips 0x80).
    pub vpd: Vec<(u16, u16, u16, u16)>,
    /// The primary directory's real address (64 KB aligned, above the bundle).
    pub pd: u64,
    /// Where HLIC keeps its tables: the private hash table (in the HMC overlay area; VLIC
    /// reaches it only through HWA/LHTEA) and its own area for incoming bus messages when the
    /// CAT+0xB8 pool is empty.
    pub hlic: HlicLayout,
    /// The SP's own storage, read by VLIC with bus command 03: fields set (the rest zero).
    pub sp: Vec<Poke>,
    /// The system VPD fields beside the main-storage VPD (`Contract::system_vpd`): empty in
    /// [`Contract::new`].
    pub system_vpd: Vec<Poke>,
    /// The model table at system VPD +200 ([`Contract::with_model_table`]); none in
    /// [`Contract::new`].
    pub model_table: Option<ModelTable>,
}

/// A main store the hand-over cannot present: not whole megabytes, below
/// [`Contract::MIN_MB`], or a size no cards present ([`MainStoreCards::of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MainStoreError(pub u64);

impl std::fmt::Display for MainStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "main store {} bytes: the CISC hand-over presents whole megabytes, {} to {}, as 1 to {} main-storage cards of one size",
            self.0,
            Contract::MIN_MB,
            MainStoreCards::MAX_MB,
            MainStoreCards::SLOTS
        )
    }
}

impl std::error::Error for MainStoreError {}

/// How main store is presented: 1 to 8 main-storage cards of one size, whole megabytes each,
/// of the storage subsystem type MCA+49 names -- type 0 (00), cards of at most 32 MB, up to
/// 256 MB of main store; type 1 (10), cards of at most 256 MB, above it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MainStoreCards {
    /// The number of cards, 1 to 8.
    pub cards: u32,
    /// Each card's size, MB.
    pub card_mb: u32,
    /// MCA+49: 0x00 (type 0) or 0x10 (type 1).
    pub storage_type: u8,
}

impl MainStoreCards {
    /// The main-storage VPD's entries.
    pub const SLOTS: u32 = 8;
    /// The largest main store type 0 presents, MB, and its largest card.
    pub const TYPE0_MAX_MB: u32 = 256;
    pub const TYPE0_CARD_MB: u32 = 32;
    /// The largest card type 1 presents, MB.
    pub const TYPE1_CARD_MB: u32 = 256;
    /// The largest main store presented, MB: 8 cards of 255 MB, the largest whole size below
    /// 2 GB that 8 cards present.
    pub const MAX_MB: u32 = 2040;

    /// The cards that present `mb` MB of main store -- the fewest of one size -- or `None`
    /// when `mb` MB cannot be presented.
    pub fn of(mb: u32) -> Option<MainStoreCards> {
        if mb == 0 || mb > Self::MAX_MB {
            return None;
        }
        let (card_max, storage_type) = if mb <= Self::TYPE0_MAX_MB { (Self::TYPE0_CARD_MB, 0x00) } else { (Self::TYPE1_CARD_MB, 0x10) };
        (1..=Self::SLOTS).find(|n| mb % n == 0 && mb / n <= card_max).map(|cards| MainStoreCards { cards, card_mb: mb / cards, storage_type })
    }

    /// `mb` MB of main store as one entry of the main-storage VPD, storage subsystem type 0,
    /// whatever its size, from [`Contract::MIN_MB`] to [`MainStoreCards::TYPE0_MAX_MB`]: what
    /// the hand-over presented at every size before cards were modelled.  The B10's: OS/400
    /// V1R1 takes main store's extent from the VPD, not its cards (described as two cards, the
    /// same storage IPLs and runs the same), and runs at sizes no cards present (255 MB).
    pub fn whole(mb: u32) -> Option<MainStoreCards> {
        (Contract::MIN_MB..=Self::TYPE0_MAX_MB).contains(&mb).then_some(MainStoreCards { cards: 1, card_mb: mb, storage_type: 0x00 })
    }

    /// The main store the cards present, bytes.
    pub fn bytes(self) -> u64 {
        u64::from(self.cards * self.card_mb) << 20
    }
}

/// What the system VPD says of the machine: the model (and optional pseudomodel for model-table
/// lookup), the model-unique LIC piece, the processor's control-store load id, its feature,
/// optional processor-entry model/pseudomodel text, and optional 32-byte extended model-feature
/// record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemVpd {
    /// 3 characters: the display/password model (and, when `pseudomodel` is `None`, also the
    /// lookup model at `0x1A00+0x1E9` and in [`ModelTable`]).
    pub model: String,
    /// Optional 3-character pseudomodel used for [`ModelTable`] lookup and `0x1A00+0x1E9` when
    /// distinct from `model` (e.g. `"00B"` for a 9404-200 feature 2030).  `None` defaults to
    /// `model`, leaving older models (`A02`/`F02`/`F04`/`D02`/`B10`) unchanged.
    pub pseudomodel: Option<String>,
    /// 4 characters, 0x1A00+0x1F4 (the MULIC key's piece).
    pub piece: String,
    /// 0x1A40: the processor's control-store load id (the MULIC header +0x1C and the install
    /// table +0x81C must equal it; e.g. `0x8180_00E1`, `0x8174_0110`, or `0x8480_0030`).
    pub cs_lid: u32,
    /// 4 characters, 0x1A44: the processor feature (compared with 2030/2114, the no-MULIC
    /// models).
    pub feature: String,
    /// The model again, 3 characters at 0x1A49, in the processor's entry: OS/400 V1R1's
    /// layout.  V1R1's #RJSAUBD names the model-unique LIC tape's file QFILEMCD.ffff.mmm from
    /// the feature at 0x1A44 and the model at 0x1A49.
    pub processor_model: bool,
    /// Optional pseudomodel text in processor 1's VPD entry at `0x1A48..0x1A4B` (4-byte EBCDIC
    /// right-aligned with leading blank, e.g. `"00B"` -> `" 00B"` = `40 F0 F0 C2`, so
    /// `0x1A49..0x1A4B` holds `"00B"`).  When `Some`, takes precedence over `processor_model`.
    pub processor_pseudomodel: Option<String>,
    /// Whether the environment loader should consult [`ModelFeatureTable`] (`818002F1`) when
    /// present on the install tape or load-source disk to populate `0x1A00+0x1E0..0x1FF`.
    /// Defaults to `false` in [`SystemVpd::new`] (so existing models are unchanged) and is
    /// implied whenever `pseudomodel` is `Some`.
    pub extended_model_table: bool,
    /// Optional full 32-byte system VPD model-feature record (`0x1A00+0x1E0..0x1FF`), either
    /// loaded dynamically from `818002F1` or constructed structurally via
    /// [`ModelFeatureRecord`].
    pub model_feature_record: Option<ModelFeatureRecord>,
    /// Whether the hand-over writes the model at `0x1A00+0x1EC` (four characters, blank first)
    /// on a machine with neither a pseudomodel nor a model-feature record.  The licensed internal
    /// code records the model it finds there with the disk configuration and in the system's
    /// record, and stops an IPL at A600 5090 when the two disagree.  A machine installed while
    /// the hand-over wrote nothing there recorded four zero bytes, so it is handed the VPD it was
    /// installed with: `false` leaves `+1EC` as the IML left it.  `true` in [`SystemVpd::new`].
    pub model_at_1ec: bool,
}

impl SystemVpd {
    /// The processor's control-store load id the system VPD carries: 818000E1, which the install
    /// tape's own IPL directory names as its build machine's MULIC (taken for the A02 and the
    /// F02 alike).
    pub const CS_LID: u32 = 0x8180_00E1;

    /// A 9402's: `model`, its processor `feature`, the piece the feature (as the F02's, 2584
    /// both), [`SystemVpd::CS_LID`].
    pub fn new(model: &str, feature: &str) -> SystemVpd {
        SystemVpd {
            model: model.into(),
            pseudomodel: None,
            piece: feature.into(),
            cs_lid: Self::CS_LID,
            feature: feature.into(),
            processor_model: false,
            processor_pseudomodel: None,
            extended_model_table: false,
            model_feature_record: None,
            model_at_1ec: true,
        }
    }

    /// The VPD of a machine whose system record names no model: `+1EC` left as the IML left
    /// it ([`SystemVpd::model_at_1ec`]).
    pub fn without_model_at_1ec(mut self) -> Self {
        self.model_at_1ec = false;
        self
    }

    /// The 3-character model used to look up [`ModelTable`] (`818002F0` et al.) and placed at
    /// `0x1A00+0x1E9`: `pseudomodel` when set, otherwise `model`.
    pub fn lookup_model(&self) -> &str {
        self.pseudomodel.as_deref().unwrap_or(&self.model)
    }

    /// The 3-character display/password model exposed to OS/400 (at `0x1A00+0x1EC..0x1EF` in the
    /// 32-byte model-feature record).
    pub fn display_model(&self) -> &str {
        &self.model
    }

    /// Whether the hand-over should consult [`ModelFeatureTable`] (`818002F1`) when present on
    /// the install tape or load-source disk.
    pub fn uses_extended_model_table(&self) -> bool {
        self.extended_model_table
    }

    /// Set a distinct pseudomodel for model-table lookup and `0x1A00+0x1E9` (also enabling
    /// [`ModelFeatureTable`] lookup when present on media).
    pub fn with_pseudomodel(mut self, pseudomodel: &str) -> Self {
        self.pseudomodel = Some(pseudomodel.into());
        self.extended_model_table = true;
        self
    }

    /// Set processor 1's control-store load id (`0x1A40`), e.g. `0x8480_0030` (read from a live
    /// 9404-200 `#2030` main-storage VPD capture at `M+0x40`; `#RJSAUBD` selects processor 1's
    /// record and reads `+0` as the expected `QFILEMCD.2030.00B` load id, which lives in
    /// `QFILEMCD` outside the V3R2 master tape's `QFILEIML` directory).
    pub fn with_cs_lid(mut self, cs_lid: u32) -> Self {
        self.cs_lid = cs_lid;
        self
    }

    /// Set optional pseudomodel text in processor 1's VPD entry (`0x1A48..0x1A4B`, e.g. `" 00B"`
    /// observed at `M+0x48..+0x4B` in a live 9404-200 `#2030` main-storage VPD capture).
    pub fn with_processor_pseudomodel(mut self, pseudomodel: &str) -> Self {
        self.processor_pseudomodel = Some(pseudomodel.into());
        self
    }

    /// Opt in (or out) of loading [`ModelFeatureTable`] (`818002F1`) from media.
    pub fn with_extended_model_table(mut self, enabled: bool) -> Self {
        self.extended_model_table = enabled;
        self
    }

    /// Attach an explicit 32-byte system VPD model-feature record (`0x1A00+0x1E0..0x1FF`).
    pub fn with_model_feature_record(mut self, record: ModelFeatureRecord) -> Self {
        self.model_feature_record = Some(record);
        self
    }
}

/// Where the 32-byte system VPD model-feature record goes: system VPD +1E0 (real `0x1BE0..0x1BFF`).
pub const MODEL_FEATURE_RECORD_AT: u64 = 0x1A00 + 0x1E0;

/// The 32-byte system VPD model-feature record at real `0x1BE0..0x1BFF` (system VPD `+1E0..+1FF`).
///
/// Rearranged from a 32-byte row of the extended model-feature table (`818002F1`):
///
/// - `+0x00..+0x08` (`+1E0..+1E7`) = `row[0x18..0x20]` (4-byte prefix word, 4-char processor feature)
/// - `+0x08..+0x20` (`+1E8..+1FF`) = `row[0x00..0x18]` (4-char pseudomodel, 4-char display model,
///   4-byte rating/bus metadata with system I/O bus count at `+1F2`, 4-char MULIC piece,
///   and 8 trailing attribute bytes)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelFeatureRecord(pub [u8; Self::LEN]);

impl ModelFeatureRecord {
    pub const LEN: usize = 32;

    /// Rearrange a 32-byte row from the extended model-feature table (`818002F1`) into the
    /// main-storage layout at system VPD `+1E0..+1FF`.
    pub fn from_table_row(row: &[u8; Self::LEN]) -> Self {
        let mut out = [0u8; Self::LEN];
        out[..8].copy_from_slice(&row[0x18..0x20]);
        out[8..].copy_from_slice(&row[0x00..0x18]);
        Self(out)
    }

    /// Convert back to the 32-byte row order used in `818002F1`.
    pub fn to_table_row(&self) -> [u8; Self::LEN] {
        let mut row = [0u8; Self::LEN];
        row[0x00..0x18].copy_from_slice(&self.0[8..]);
        row[0x18..0x20].copy_from_slice(&self.0[..8]);
        row
    }

    /// Construct a 32-byte model-feature record structurally from clean VPD metadata fields.
    pub fn from_fields(
        prefix: [u8; 4],
        feature: &str,
        pseudomodel: &str,
        display_model: &str,
        model_info: [u8; 4],
        piece: &str,
        trailing: [u8; 8],
    ) -> Self {
        let mut out = [0u8; Self::LEN];
        out[0x00..0x04].copy_from_slice(&prefix);
        out[0x04..0x08].copy_from_slice(&ebcdic(feature, 4));
        out[0x08..0x0C].copy_from_slice(&ebcdic_model4(pseudomodel));
        out[0x0C..0x10].copy_from_slice(&ebcdic_model4(display_model));
        out[0x10..0x14].copy_from_slice(&model_info);
        out[0x14..0x18].copy_from_slice(&ebcdic(piece, 4));
        out[0x18..0x20].copy_from_slice(&trailing);
        Self(out)
    }

    pub fn bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// The 4-byte EBCDIC processor feature at `+1E4..+1E7`.
    pub fn feature_bytes(&self) -> &[u8] {
        &self.0[0x04..0x08]
    }

    /// The 4-byte EBCDIC lookup/pseudomodel at `+1E8..+1EB` (3 characters at `+1E9..+1EB`).
    pub fn pseudomodel_bytes(&self) -> &[u8] {
        &self.0[0x08..0x0C]
    }

    /// The 4-byte EBCDIC display/password model at `+1EC..+1EF`.
    pub fn display_model_bytes(&self) -> &[u8] {
        &self.0[0x0C..0x10]
    }

    /// The byte at `+1F2`: the model's system I/O bus count (`0x01` in `818002F1` for a
    /// single-bus 9404-200; legacy hand-over without `818002F1` writes `0x08`).
    pub fn io_register_tables(&self) -> u8 {
        self.0[0x12]
    }

    /// Override the byte at `+1F2` (system I/O bus count).
    pub fn with_io_register_tables(mut self, count: u8) -> Self {
        self.0[0x12] = count;
        self
    }

    /// The 4-byte EBCDIC MULIC piece / feature at `+1F4..+1F7`.
    pub fn piece_bytes(&self) -> &[u8] {
        &self.0[0x14..0x18]
    }
}

/// The extended model-feature table load (`818002F1`), carrying plain 32-byte rows from offset 0
/// (ending at a `9F9F9F9F` terminator row) mapping a pseudomodel and processor feature to the
/// system VPD's 32-byte model-feature record (`0x1A00+0x1E0..0x1FF`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelFeatureTable(Vec<u8>);

impl ModelFeatureTable {
    /// The extended model-feature table load id for 9402/9404 small systems.
    pub const LIDS: [u32; 1] = [0x8180_02F1];
    /// Each model-feature row is 32 bytes.
    pub const ROW_LEN: usize = ModelFeatureRecord::LEN;
    /// Upper bound on an untrusted `818002F1` load (16 KiB / 32 pages / 512 rows; the V3R2
    /// master tape carries 48 rows = 1,536 bytes).
    pub const MAX_LEN: usize = 0x4000;
    /// Row-prefix sentinel marking the end of `818002F1`'s row table.
    const END_MARK: [u8; 4] = [0x9F; 4];

    /// The table in `bytes`, if it holds at least one 32-byte row and does not exceed
    /// [`Self::MAX_LEN`].
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        (bytes.len() >= Self::ROW_LEN && bytes.len() <= Self::MAX_LEN).then_some(Self(bytes))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// Look up `pseudomodel` (and optionally `feature`) in the plain 32-byte rows from offset 0,
    /// stopping at the `9F9F9F9F` end-of-table row, and return the rearranged 32-byte system VPD
    /// record (`M+1E0..1FF`).
    ///
    /// When `feature` is given, matches `row[0x1C..0x20]` (processor feature) and falls back to
    /// `row[0x0C..0x10]` (legacy MULIC piece) only when `row[0x1C..0x20]` is blank or zero, so a
    /// row carrying a different processor feature at `+1C` is never selected.
    pub fn record(&self, pseudomodel: &str, feature: Option<&str>) -> Option<ModelFeatureRecord> {
        if pseudomodel.trim().is_empty() {
            return None;
        }
        let pseudo4 = ebcdic_model4(pseudomodel);
        let feat4 = feature.filter(|f| !f.trim().is_empty()).map(|f| ebcdic(f, 4));
        let mut legacy_match: Option<ModelFeatureRecord> = None;

        for row in self.0.chunks_exact(Self::ROW_LEN) {
            if row[0x00..0x04] == Self::END_MARK {
                break;
            }
            if row[0x00..0x04] != pseudo4 || !is_valid_ebcdic_model4(&row[0x04..0x08]) {
                continue;
            }
            let arr: &[u8; Self::ROW_LEN] = row.try_into().ok()?;
            match feat4.as_deref() {
                None => return Some(ModelFeatureRecord::from_table_row(arr)),
                Some(f) if &row[0x1C..0x20] == f => return Some(ModelFeatureRecord::from_table_row(arr)),
                Some(f) if (row[0x1C..0x20] == [0x40; 4] || row[0x1C..0x20] == [0x00; 4]) && &row[0x0C..0x10] == f => {
                    legacy_match.get_or_insert_with(|| ModelFeatureRecord::from_table_row(arr));
                }
                Some(_) => {}
            }
        }
        legacy_match
    }
}

fn is_ebcdic_alnum(b: u8) -> bool {
    matches!(b, 0xC1..=0xC9 | 0xD1..=0xD9 | 0xE2..=0xE9 | 0xF0..=0xF9)
}

fn is_valid_ebcdic_model4(b: &[u8]) -> bool {
    if b.len() != 4 {
        return false;
    }
    let start = match b.iter().position(|&c| c != 0x40) {
        Some(i) => i,
        None => return false,
    };
    let end = b.iter().rposition(|&c| c != 0x40).unwrap() + 1;
    b[start..end].iter().all(|&c| is_ebcdic_alnum(c))
}

/// A model table load as the IML leaves it at system VPD +200 (real 0x1C00; 818002F0 lists the
/// 9402/9404 models, 808002F0 the 9406's): at +0 a count and 5-byte model rows (a byte, the 3
/// model characters, a byte), at +0x100 a count and 5-byte storage-card rows (the card type, its
/// 4-character feature).  VLIC looks the model at VPD +1E9
/// up in the first list (machine check 0624 when it is absent) and each storage card's type
/// (main-storage VPD byte 1) in the second (0623).  VLIC reads the load's layout byte for byte
/// at +200.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelTable(Vec<u8>);

impl ModelTable {
    /// The load ids: the small systems' table, the large systems', and OS/400 V1R1's one table
    /// (8070011E: the A10-A40 and B10-B60 rows, the same layout).
    pub const LIDS: [u32; 3] = [0x8180_02F0, 0x8080_02F0, 0x8070_011E];
    pub const LEN: usize = 0x200;

    /// The table in `bytes`, if it is a whole page.
    pub fn new(bytes: Vec<u8>) -> Option<ModelTable> {
        (bytes.len() == Self::LEN).then_some(ModelTable(bytes))
    }

    fn rows(&self, at: usize) -> impl Iterator<Item = &[u8]> {
        let n = self.0[at] as usize;
        (0..n).map_while(move |k| self.0.get(at + 1 + 5 * k..at + 6 + 5 * k))
    }

    /// Whether the table lists `model`.
    pub fn lists(&self, model: &str) -> bool {
        let m = ebcdic(model, 3);
        self.rows(0).any(|r| r[1..4] == m[..])
    }

    /// The storage-card types the table knows, in its order.
    pub fn card_types(&self) -> impl Iterator<Item = u8> + '_ {
        self.rows(0x100).map(|r| r[0])
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// `s` in code page 037 (letters, digits and blanks: what VPD fields hold), blank-padded or cut
/// to `n` bytes.
pub fn ebcdic(s: &str, n: usize) -> Vec<u8> {
    let mut v: Vec<u8> = s
        .bytes()
        .map(|c| match c {
            b'0'..=b'9' => 0xF0 + (c - b'0'),
            b'A'..=b'I' => 0xC1 + (c - b'A'),
            b'J'..=b'R' => 0xD1 + (c - b'J'),
            b'S'..=b'Z' => 0xE2 + (c - b'S'),
            b'a'..=b'i' => 0x81 + (c - b'a'),
            b'j'..=b'r' => 0x91 + (c - b'j'),
            b's'..=b'z' => 0xA2 + (c - b's'),
            b'.' => 0x4B,
            _ => 0x40,
        })
        .collect();
    v.resize(n, 0x40);
    v
}

/// `s` in code page 037, right-aligned in 4 bytes with leading blanks (`0x40`): the 4-byte form
/// system VPD model fields hold (e.g. `"00B"` -> `" 00B"`, `"200"` -> `" 200"`).
pub fn ebcdic_model4(s: &str) -> [u8; 4] {
    let trimmed = s.trim();
    let raw = ebcdic(trimmed, trimmed.len().min(4));
    let mut out = [0x40u8; 4];
    let start = 4 - raw.len();
    out[start..].copy_from_slice(&raw);
    out
}

impl Contract {
    /// The smallest main store the hand-over presents, MB (the D02's smallest).
    pub const MIN_MB: u32 = 4;

    /// How far a frame word is its frame's real address shifted right in a main store of `ms`
    /// bytes: the least shift that keeps every frame word within the 24 bits a page link holds
    /// -- 0 (the real address) up to 16 MB, 1 up to 32 MB, 7 up to 2 GB.
    pub fn frame_word_shift(ms: u64) -> u32 {
        (u64::BITS - ms.saturating_sub(1).leading_zeros()).saturating_sub(24)
    }

    /// Where HLIC's own storage starts: the HMC overlay area, which VLIC leaves alone for the
    /// length MCA+08 gives.
    pub const OVERLAY: u64 = 0x10000;

    /// The hash table's entries for a main store of `ms` bytes: about one for every four
    /// frames, a power of two from 0x2000 (up to 16 MB) to 0x10000 (from 128 MB), so that the
    /// chains the translator walks stay short as main store grows.  At 0x10000 the table and
    /// the spare message area end at 0x58000, below the nucleus at [`BASE`].
    pub fn hash_entries(ms: u64) -> u64 {
        (ms / 512 / 4).next_power_of_two().clamp(0x2000, 0x1_0000)
    }

    /// HLIC's layout for a main store of `ms` bytes: the hash table at [`Contract::OVERLAY`]
    /// ([`Contract::hash_entries`] of 4 bytes), the spare message area right after it, and
    /// the frame-word unit.
    pub fn hlic_layout(ms: u64) -> HlicLayout {
        let entries = Self::hash_entries(ms);
        HlicLayout {
            hash_table: RealAddress::new(Self::OVERLAY as u32),
            hash_entries: entries,
            spare_messages: RealAddress::new((Self::OVERLAY + 4 * entries) as u32),
            frame_word_shift: Self::frame_word_shift(ms),
        }
    }

    /// The HMC overlay area's length in 512-byte pages (MCA+08): HLIC's hash table and spare
    /// message area, 0x80 pages (64 KB) up to 16 MB.
    pub fn overlay_pages(&self) -> u16 {
        let end = u64::from(self.hlic.spare_messages.bits()) + 0x40 * HlicLayout::SPARE_SLOTS;
        ((end - Self::OVERLAY) / 512) as u16
    }

    /// The contract for a main store of `ms` bytes, presented as [`MainStoreCards::of`] lays
    /// it out, or why it cannot be.
    pub fn new(ms: u64) -> Result<Self, MainStoreError> {
        let l = u32::try_from(ms >> 20)
            .ok()
            .filter(|&mb| ms & 0xF_FFFF == 0 && mb >= Self::MIN_MB)
            .and_then(MainStoreCards::of)
            .ok_or(MainStoreError(ms))?;
        Ok(Self::of_cards(l))
    }

    /// The contract for the main store the cards `l` present ([`MainStoreCards::of`] or, on
    /// the B10, [`MainStoreCards::whole`]).
    pub fn of_cards(l: MainStoreCards) -> Self {
        let ms = l.bytes();
        // every block number fits the VPD's halfwords: 8 cards of 255 MB end at block 0x7F7F
        const _: () = assert!(MainStoreCards::MAX_MB * 16 <= u16::MAX as u32);
        let card_blocks = l.card_mb * 16;
        let mut vpd: Vec<(u16, u16, u16, u16)> = (0..l.cards).map(|c| (0x2007, (c * card_blocks) as u16, 0x2007, ((c + 1) * card_blocks - 1) as u16)).collect();
        vpd.extend(std::iter::repeat((0x8000, 0, 0x8000, 0)).take((MainStoreCards::SLOTS - l.cards) as usize));
        let sp = vec![
            Poke { at: 0x0908, bytes: vec![0x10, 0xA0, 0xFE, 0x10], why: "the I/O configuration word: 0x10A0FE00 with 0x10 set, the load source on the service processor's SCSI bus" },
            Poke {
                at: 0x0A9E,
                bytes: vec![0x01, 0x00],
                why: "IPL parameters +1E: 0x0100 = the load source is on the service processor's own SCSI bus",
            },
            Poke {
                at: 0x0A83,
                bytes: vec![0x10],
                why: "IPL parameters +3: the address of the IOP the next IPL step loads from: 0x10 = bus 0 unit 1, the MFIOP",
            },
            Poke {
                at: 0x0AA0,
                bytes: vec![0x26, 0x42],
                why: "IPL parameters +20: the load-source IOP's card type: 2642, the MFIOP, which makes the machine a 9402",
            },
        ];
        Contract {
            main_store: ms,
            vpd,
            pd: Self::D_IPL_PD,
            hlic: Self::hlic_layout(ms),
            sp,
            system_vpd: Vec::new(),
            model_table: None,
        }
    }

    /// The primary directory's address for an IPL from tape (D): 0x100000.
    pub const D_IPL_PD: u64 = 0x10_0000;

    /// The primary directory's address for a disk IPL: **0x120000**.  The run-time VLIC reserves 0x600 frames from 0x60000 for
    /// itself (range 4 of its reserved-storage table = MCA+0x66, `A1 1EC,0600`),
    /// i.e. up to 0x11FFFF, and its marking walk starts a range only when the
    /// previous one is used up -- so a PD at 0x100000 is never reserved, the page-replacement
    /// lists take PD frames and a page-in overwrites the PD.  The D IPL keeps 0x100000.
    pub const DISK_IPL_PD: u64 = 0x12_0000;

    /// The contract of a disk (A/B) IPL: the PD moved to [`Contract::DISK_IPL_PD`], the bad
    /// page table after it (MCA+02, MCA+1A follow).
    pub fn disk_ipl(mut self) -> Self {
        self.pd = Self::DISK_IPL_PD;
        self
    }

    /// The MCA fields VLIC reads before writing, from the main store and the primary
    /// directory: MCA+02 bad page table, +08 HMC overlay length, +14 PD entries - 1, +1A PD
    /// address, +49 storage subsystem type, +B9 bus-unit presence map.
    pub fn mca(&self) -> Vec<Poke> {
        let frames = self.main_store / 512;
        let storage_type = u32::try_from(self.main_store >> 20).ok().and_then(MainStoreCards::of).map_or(0, |l| l.storage_type);
        let pd = self.pd;
        // The bad page table follows the directory.  OS/400 V1R1 (#SMMSHST) adds its offset into
        // the table to the address's low 16 bits only, so the table must start on a 64 KB
        // boundary: it does for a main store of whole MB (the directory is main store / 16).
        let bpt = pd + frames * 32;
        debug_assert_eq!(bpt & 0xFFFF, 0, "the bad page table at {bpt:#X} is off a 64 KB boundary");
        let a6 = |v: u64| v.to_be_bytes()[2..].to_vec();
        vec![
            Poke { at: 0x02, bytes: a6(VR | bpt), why: "MCA+02: the bad page table's address (it follows the primary directory)" },
            Poke {
                at: 0x08,
                bytes: self.overlay_pages().to_be_bytes().to_vec(),
                why: "MCA+08: the HMC overlay area's length in 512-byte pages: HLIC's hash table and spare message area, which VLIC does not page into",
            },
            Poke {
                at: 0x14,
                bytes: ((frames - 1) as u32).to_be_bytes().to_vec(),
                why: "MCA+14: the number of page-directory entries less one (one per 512-byte frame)",
            },
            Poke { at: 0x1A, bytes: a6(VR | pd), why: "MCA+1A: the primary directory's address (32-byte entries)" },
            Poke {
                at: 0x49,
                bytes: vec![storage_type],
                why: if storage_type == 0 { "MCA+49: the storage subsystem type: 0, cards of up to 32 MB" } else { "MCA+49: the storage subsystem type: 1, cards of up to 256 MB" },
            },
            Poke {
                at: 0xB9,
                bytes: vec![0x80],
                why: "MCA+B9: the bus-unit presence map: 0x80 = bus unit 1 present",
            },
        ]
    }

    /// The contract with the system VPD `v` written beside the main-storage VPD.
    pub fn with_system_vpd(mut self, v: &SystemVpd) -> Self {
        if let Some(record) = v.model_feature_record {
            self.system_vpd = vec![
                Poke {
                    at: MODEL_FEATURE_RECORD_AT,
                    bytes: record.bytes().to_vec(),
                    why: "system VPD +1E0..+1FF: the 32-byte model-feature record (feature, pseudomodel, display model, bus count, piece)",
                },
                Poke {
                    at: 0x1A40,
                    bytes: v.cs_lid.to_be_bytes().to_vec(),
                    why: "system VPD processor 1 +0: the control-store load id",
                },
                Poke {
                    at: 0x1A44,
                    bytes: ebcdic(&v.feature, 4),
                    why: "system VPD processor 1 +4: the processor feature (2030 and 2114 have no model-unique LIC)",
                },
            ];
        } else if let Some(ref pseudo) = v.pseudomodel {
            self.system_vpd = vec![
                Poke { at: 0x1A00 + 0x1E4, bytes: ebcdic(&v.feature, 4), why: "system VPD +1E4: the processor feature (4 characters)" },
                Poke {
                    at: 0x1A00 + 0x1E8,
                    bytes: ebcdic_model4(pseudo).to_vec(),
                    why: "system VPD +1E8: the lookup pseudomodel (4 characters, 3 at +1E9)",
                },
                Poke {
                    at: 0x1A00 + 0x1EC,
                    bytes: ebcdic_model4(v.display_model()).to_vec(),
                    why: "system VPD +1EC: the display/password model (4 characters)",
                },
                Poke { at: 0x1A00 + 0x1F4, bytes: ebcdic(&v.piece, 4), why: "system VPD +1F4: the model-unique LIC piece (4 characters)" },
                Poke {
                    at: 0x1A40,
                    bytes: v.cs_lid.to_be_bytes().to_vec(),
                    why: "system VPD processor 1 +0: the control-store load id",
                },
                Poke {
                    at: 0x1A44,
                    bytes: ebcdic(&v.feature, 4),
                    why: "system VPD processor 1 +4: the processor feature (2030 and 2114 have no model-unique LIC)",
                },
                Poke {
                    at: 0x1A00 + 0x1F2,
                    bytes: vec![0x01],
                    why: "system VPD +1F2: the system I/O bus count (1 on a single-bus 9404-200, matching 818002F1)",
                },
            ];
        } else {
            self.system_vpd = vec![
                Poke { at: 0x1A00 + 0x1E9, bytes: ebcdic(&v.model, 3), why: "system VPD +1E9: the model (3 characters)" },
                Poke {
                    at: 0x1A00 + 0x1EC,
                    bytes: ebcdic(&format!("{:>4}", v.model), 4),
                    why: "system VPD +1EC: the model again, 4 characters, blank first (the service processor's record takes it)",
                },
                Poke { at: 0x1A00 + 0x1F4, bytes: ebcdic(&v.piece, 4), why: "system VPD +1F4: the model-unique LIC piece (4 characters)" },
                Poke {
                    at: 0x1A40,
                    bytes: v.cs_lid.to_be_bytes().to_vec(),
                    why: "system VPD processor 1 +0: the control-store load id",
                },
                Poke { at: 0x1A44, bytes: ebcdic(&v.feature, 4), why: "system VPD processor 1 +4: the processor feature (2030 and 2114 have no model-unique LIC)" },
                Poke {
                    at: 0x1A00 + 0x1F2,
                    bytes: vec![0x08],
                    why: "system VPD +1F2: the number of 0x200-byte I/O register tables the disk IPL sets up: 8",
                },
            ];
        }
        if v.model_feature_record.is_none() && v.pseudomodel.is_none() && !v.model_at_1ec {
            self.system_vpd.retain(|p| p.at != 0x1A00 + 0x1EC);
        }
        if let Some(ref pseudo) = v.processor_pseudomodel {
            self.system_vpd.push(Poke {
                at: 0x1A48,
                bytes: ebcdic_model4(pseudo).to_vec(),
                why: "system VPD processor 1 +8: the processor pseudomodel (4 characters, 3 at +9)",
            });
        } else if v.processor_model {
            self.system_vpd.push(Poke { at: 0x1A49, bytes: ebcdic(v.lookup_model(), 3), why: "system VPD processor 1 +9: the model (V1R1's layout)" });
        }
        self
    }

    /// Replace the 32-byte system VPD model-feature region (`0x1A00+0x1E0..0x1FF`) with `record`.
    pub fn with_model_feature_record(mut self, record: ModelFeatureRecord) -> Self {
        let end = MODEL_FEATURE_RECORD_AT + ModelFeatureRecord::LEN as u64;
        self.system_vpd.retain(|p| p.at + p.bytes.len() as u64 <= MODEL_FEATURE_RECORD_AT || p.at >= end);
        self.system_vpd.push(Poke {
            at: MODEL_FEATURE_RECORD_AT,
            bytes: record.bytes().to_vec(),
            why: "system VPD +1E0..+1FF: the 32-byte model-feature record (feature, pseudomodel, display model, bus count, piece)",
        });
        self
    }

    /// The contract with the model table `t` at system VPD +200, and the storage cards of the
    /// main-storage VPD typed as the table's first card type (type 07 is in no table, and VLIC
    /// stops the IPL with machine check 0623 for a type the table lacks).
    pub fn with_model_table(mut self, t: ModelTable) -> Self {
        if let Some(card) = t.card_types().next() {
            for (f1, _, f2, _) in self.vpd.iter_mut().filter(|e| e.0 & 0x8000 == 0) {
                *f1 = (*f1 & 0xFF00) | card as u16;
                *f2 = (*f2 & 0xFF00) | card as u16;
            }
        }
        self.model_table = Some(t);
        self
    }

    /// The IMPI processor over main store as the hand-over leaves it ([`Contract::main_store_image`]),
    /// in the wait state, nothing dispatched yet, its run observed by `observer`:
    /// `SysImpi::start` does the HLIC hand-over.
    pub fn processor<B: Bus, O: Observer>(&self, bundle: &Bundle, bus: B, observer: O) -> Result<SysImpi<B, O>, ImageError> {
        Ok(SysImpi::from_image_observed(self.main_store_image(bundle)?, self.hlic, bus, observer))
    }

    /// Main store as the hand-over leaves it: the three loads placed, the VPD and the MCA
    /// fields written.  (The SP storage fields are the bus's: [`Contract::sp`].)
    pub fn main_store_image(&self, b: &Bundle) -> Result<Vec<u8>, ImageError> {
        let ms = self.main_store as usize;
        let base = BASE as usize;
        if base + b.vlic.len() > ms {
            return Err(ImageError::Bundle { len: b.vlic.len(), room: ms.saturating_sub(base) });
        }
        if let Some(o) = &b.overlay {
            if 0x10000 + o.len() > base {
                return Err(ImageError::Overlay { len: o.len(), room: base - 0x10000 });
            }
        }
        let mut m = vec![0u8; ms];
        m[base..base + b.vlic.len()].copy_from_slice(&b.vlic);
        m[..0x200].copy_from_slice(&b.cat[..0x200]);
        if let Some(o) = &b.overlay {
            m[0x10000..0x10000 + o.len()].copy_from_slice(o);
        }
        if let Some(t) = &self.model_table {
            m[MODEL_TABLE_AT..MODEL_TABLE_AT + ModelTable::LEN].copy_from_slice(t.bytes());
        }
        self.microcode_fields(&mut m);
        Ok(m)
    }

    /// What the horizontal microcode writes into main store beside the loads it places: the
    /// private hash table emptied, the main-storage VPD, the MCA fields and the system VPD.
    /// `m` is main store with the loads in place (its length [`Contract::main_store`]).
    pub fn microcode_fields(&self, m: &mut [u8]) {
        // the private hash table (in the overlay area, ours as the HMC's) starts empty: V3R2's
        // overlay is zeros there, V2R1's is not (FFFFFFFF at 0x11428 reads as a chain
        // head and makes a hash chain loop)
        let (ht, n) = (self.hlic.hash_table.index(), self.hlic.hash_entries as usize);
        m[ht..ht + 4 * n].fill(0);
        let mut p = 0x1A00;
        for &(f1, lo, f2, hi) in &self.vpd {
            for (k, v) in [f1, lo, f2, hi].iter().enumerate() {
                m[p + 2 * k..p + 2 * k + 2].copy_from_slice(&v.to_be_bytes());
            }
            p += 8;
        }
        for k in self.mca().iter().chain(&self.system_vpd) {
            let a = k.at as usize;
            m[a..a + k.bytes.len()].copy_from_slice(&k.bytes);
        }
    }
}

/// Where the model table goes: system VPD +200.
pub const MODEL_TABLE_AT: usize = 0x1C00;

#[cfg(test)]
mod tests {
    use super::{ebcdic, Contract, MainStoreCards, MainStoreError, ModelTable, MS_DEFAULT};

    #[test]
    fn main_store_is_laid_out_as_the_fewest_cards_of_one_size() {
        let of = |mb| MainStoreCards::of(mb).map(|l| (l.cards, l.card_mb, l.storage_type));
        // type 0 up to 256 MB, cards of at most 32 MB
        assert_eq!(of(8), Some((1, 8, 0x00)));
        assert_eq!(of(24), Some((1, 24, 0x00)));
        assert_eq!(of(32), Some((1, 32, 0x00)));
        assert_eq!(of(64), Some((2, 32, 0x00)));
        assert_eq!(of(80), Some((4, 20, 0x00)), "3 does not divide 80");
        assert_eq!(of(256), Some((8, 32, 0x00)));
        assert_eq!(of(37), None, "no card count divides it into cards of 32 MB or less");
        // type 1 above, cards of at most 256 MB
        assert_eq!(of(512), Some((2, 256, 0x10)));
        assert_eq!(of(1280), Some((5, 256, 0x10)));
        assert_eq!(of(2040), Some((8, 255, 0x10)));
        assert_eq!(of(257), None);
        for mb in 2041..=2048 {
            assert_eq!(of(mb), None, "{mb}");
        }
        assert_eq!(of(0), None);
    }

    #[test]
    fn the_contract_presents_the_cards_and_their_storage_type() {
        let c = Contract::new(2040 << 20).unwrap();
        let used: Vec<_> = c.vpd.iter().filter(|e| e.0 & 0x8000 == 0).copied().collect();
        assert_eq!(used.len(), 8);
        assert_eq!((used[0].1, used[0].3, used[7].1, used[7].3), (0, 255 * 16 - 1, 7 * 255 * 16, 8 * 255 * 16 - 1));
        let mca49 = |c: &Contract| c.mca().into_iter().find(|p| p.at == 0x49).unwrap().bytes;
        assert_eq!(mca49(&c), [0x10]);
        let small = Contract::new(32 << 20).unwrap();
        assert_eq!(small.vpd.iter().filter(|e| e.0 & 0x8000 == 0).count(), 1);
        assert_eq!(mca49(&small), [0x00]);
        let four = Contract::new(4 << 20).unwrap();
        assert_eq!((four.vpd[0].1, four.vpd[0].3, mca49(&four)), (0, 63, vec![0x00]));
    }

    /// The B10 presents main store as one VPD entry at any size, as before cards were
    /// modelled: 255 MB, which no cards present, included.
    #[test]
    fn a_whole_main_store_is_one_entry_of_storage_type_0() {
        assert_eq!(MainStoreCards::of(255), None);
        let l = MainStoreCards::whole(255).unwrap();
        assert_eq!((l.cards, l.card_mb, l.storage_type, l.bytes()), (1, 255, 0x00, 255 << 20));
        let c = Contract::of_cards(l);
        assert_eq!(c.main_store, 255 << 20);
        assert_eq!(c.vpd[0], (0x2007, 0, 0x2007, 255 * 16 - 1));
        assert!(c.vpd[1..].iter().all(|e| e.0 & 0x8000 != 0));
        assert_eq!(c.mca().into_iter().find(|p| p.at == 0x49).unwrap().bytes, [0x00]);
        assert_eq!((MainStoreCards::whole(3), MainStoreCards::whole(257)), (None, None));
    }

    #[test]
    fn the_hash_table_grows_with_main_store_inside_the_overlay_area_vlic_leaves_alone() {
        let mca08 = |c: &Contract| c.mca().into_iter().find(|p| p.at == 0x08).unwrap().bytes;
        for (mb, entries, spare, pages) in [(4u64, 0x2000u64, 0x18000u32, 0x80u16), (16, 0x2000, 0x18000, 0x80), (32, 0x4000, 0x20000, 0xC0), (64, 0x8000, 0x30000, 0x140), (128, 0x1_0000, 0x50000, 0x240), (2040, 0x1_0000, 0x50000, 0x240)] {
            let c = Contract::new(mb << 20).unwrap();
            assert_eq!((c.hlic.hash_table.bits(), c.hlic.hash_entries, c.hlic.spare_messages.bits()), (0x10000, entries, spare), "{mb} MB");
            assert_eq!((c.overlay_pages(), mca08(&c)), (pages, pages.to_be_bytes().to_vec()), "{mb} MB");
            assert!(Contract::OVERLAY + u64::from(pages) * 512 <= super::BASE, "{mb} MB: below the nucleus");
        }
        // the whole table starts empty, whatever the overlay load held there
        let c = Contract::new(128 << 20).unwrap();
        let b = super::Bundle { vlic: vec![0; 0x2000], cat: vec![0; 0x200], overlay: Some(vec![0xFF; 0x10000]) };
        let m = c.main_store_image(&b).unwrap();
        assert!(m[0x10000..0x50000].iter().all(|&x| x == 0));
    }

    #[test]
    fn a_main_store_no_cards_present_is_refused() {
        for ms in [0, 1 << 20, 3 << 20, (8 << 20) + (64 << 10), 37 << 20, 257 << 20, 2048 << 20, 1 << 40] {
            assert_eq!(Contract::new(ms).err(), Some(MainStoreError(ms)), "{ms:#x}");
        }
        assert_eq!(
            MainStoreError(37 << 20).to_string(),
            "main store 38797312 bytes: the CISC hand-over presents whole megabytes, 4 to 2040, as 1 to 8 main-storage cards of one size"
        );
    }

    #[test]
    fn the_contract_sets_the_frame_word_unit_for_its_main_store() {
        for (mb, k) in [(4u64, 0), (16, 0), (24, 1), (32, 1), (64, 2), (128, 3), (300, 5), (2040, 7)] {
            assert_eq!(Contract::new(mb << 20).unwrap().hlic.frame_word_shift, k, "{mb} MB");
        }
        assert_eq!(Contract::frame_word_shift(17 << 20), 1);
    }

    fn table() -> ModelTable {
        let mut b = vec![0u8; ModelTable::LEN];
        b[0] = 2;
        b[1..6].copy_from_slice(&[[0x40].as_slice(), &ebcdic("A02", 3), &[0x08]].concat());
        b[6..11].copy_from_slice(&[[0x40].as_slice(), &ebcdic("F02", 3), &[0x08]].concat());
        b[0x100] = 1;
        b[0x101..0x106].copy_from_slice(&[[0xF2].as_slice(), &ebcdic("3147", 4)].concat());
        ModelTable::new(b).unwrap()
    }

    /// OS/400 V1R1 reads the model in the processor's VPD entry too (0x1A49); the other
    /// systems' VPD has nothing there.
    #[test]
    fn the_processors_vpd_entry_names_the_model_where_the_system_keeps_it_there() {
        let at = |c: &Contract| c.system_vpd.iter().find(|p| p.at == 0x1A49).map(|p| p.bytes.clone());
        let mut v = super::SystemVpd::new("B10", "2508");
        assert_eq!(at(&Contract::new(MS_DEFAULT).unwrap().with_system_vpd(&v)), None);
        v.processor_model = true;
        assert_eq!(at(&Contract::new(MS_DEFAULT).unwrap().with_system_vpd(&v)), Some(ebcdic("B10", 3)));
        assert!(ModelTable::LIDS.contains(&0x8070_011E), "V1R1's model table load");
    }

    /// VLIC builds the service processor's record with the model it finds at VPD +1EC, four
    /// characters with a blank first, and rewrites the record when the two differ.
    #[test]
    fn the_system_vpd_carries_the_four_character_model_the_record_takes() {
        let c = Contract::new(MS_DEFAULT).unwrap().with_system_vpd(&super::SystemVpd::new("B10", "2508"));
        let at = c.system_vpd.iter().find(|p| p.at == 0x1A00 + 0x1EC).map(|p| p.bytes.clone());
        assert_eq!(at, Some(vec![0x40, 0xC2, 0xF1, 0xF0]));
    }

    /// A machine installed while the hand-over wrote nothing at +1EC recorded four zero bytes
    /// there; it is handed the same VPD, +1EC left as the IML left it, and nothing else changes.
    #[test]
    fn a_machine_whose_record_names_no_model_keeps_plus_1ec_as_the_iml_left_it() {
        let v = super::SystemVpd::new("A02", "25A0");
        let with = Contract::new(MS_DEFAULT).unwrap().with_system_vpd(&v);
        let without = Contract::new(MS_DEFAULT).unwrap().with_system_vpd(&v.clone().without_model_at_1ec());
        assert!(without.system_vpd.iter().all(|p| p.at != 0x1A00 + 0x1EC), "no +1EC write");
        let pairs = |c: &Contract| c.system_vpd.iter().filter(|p| p.at != 0x1A00 + 0x1EC).map(|p| (p.at, p.bytes.clone())).collect::<Vec<_>>();
        assert_eq!(pairs(&without), pairs(&with), "the other writes unchanged");
    }

    #[test]
    fn a_model_table_goes_to_vpd_plus_200_and_types_the_storage_cards() {
        let t = table();
        assert!(t.lists("F02") && !t.lists("150"));
        assert!(ModelTable::new(vec![0; 10]).is_none());
        let c = Contract::new(MS_DEFAULT).unwrap().with_model_table(t.clone());
        assert_eq!(c.vpd[0].0 & 0xFF, 0xF2);
        assert!(c.vpd[1..].iter().all(|e| e.0 == 0x8000), "unused entries keep their flags");
        let b = super::Bundle { vlic: vec![0; 0x2000], cat: vec![0; 0x200], overlay: None };
        assert_eq!(&c.main_store_image(&b).unwrap()[0x1C00..0x1E00], t.bytes());
    }

    #[test]
    fn loads_that_do_not_fit_main_store_are_refused() {
        let c = Contract::new(4 << 20).unwrap();
        let big = super::Bundle { vlic: vec![0; (4 << 20) - super::BASE as usize + 1], cat: vec![0; 0x200], overlay: None };
        assert!(matches!(c.main_store_image(&big), Err(super::ImageError::Bundle { .. })));
        let wide = super::Bundle { vlic: vec![0; 0x2000], cat: vec![0; 0x200], overlay: Some(vec![0; 0x5_0001]) };
        assert!(matches!(c.main_store_image(&wide), Err(super::ImageError::Overlay { .. })));
    }

    /// The real V3R2 `818002F1` `00B` row rearranged into system VPD `M+1E0..1FF`
    /// (`40F0F0C2 40F2F0F0 00190101 F2F0F3F0 06060600 00000000 02000000 F2F0F3F0`).
    fn expected_9404_200_2030_record() -> [u8; 32] {
        [
            0x02, 0x00, 0x00, 0x00, // M+1E0
            0xF2, 0xF0, 0xF3, 0xF0, // M+1E4: "2030"
            0x40, 0xF0, 0xF0, 0xC2, // M+1E8: " 00B"
            0x40, 0xF2, 0xF0, 0xF0, // M+1EC: " 200"
            0x00, 0x19, 0x01, 0x01, // M+1F0: rating/bus count (+1F2 = 0x01)
            0xF2, 0xF0, 0xF3, 0xF0, // M+1F4: "2030"
            0x06, 0x06, 0x06, 0x00, // M+1F8
            0x00, 0x00, 0x00, 0x00, // M+1FC
        ]
    }

    /// The real V3R2 `818002F1` `00B` table row.
    fn v3r2_9404_200_row() -> [u8; 32] {
        super::ModelFeatureRecord::from_fields(
            [0x02, 0x00, 0x00, 0x00],
            "2030",
            "00B",
            "200",
            [0x00, 0x19, 0x01, 0x01],
            "2030",
            [0x06, 0x06, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00],
        )
        .to_table_row()
    }

    /// Existing models (A02/F02/F04/D02/B10) default to identical lookup and display models and
    /// produce the exact same VPD pokes as before (including the blank-first model at `+1EC`).
    #[test]
    fn existing_models_default_to_identical_lookup_and_display_model_and_unchanged_vpd() {
        let bundle = super::Bundle { vlic: vec![0; 0x2000], cat: vec![0; 0x200], overlay: None };
        for (model, feature, cs_lid, proc_model) in [
            ("A02", "25A0", super::SystemVpd::CS_LID, false),
            ("F02", "2584", super::SystemVpd::CS_LID, false),
            ("F04", "2584", super::SystemVpd::CS_LID, false),
            ("D02", "2584", super::SystemVpd::CS_LID, false),
            ("B10", "2508", 0x8174_0110, true),
        ] {
            let mut v = super::SystemVpd::new(model, feature);
            v.cs_lid = cs_lid;
            v.processor_model = proc_model;
            assert_eq!(v.lookup_model(), model, "{model}");
            assert_eq!(v.display_model(), model, "{model}");
            assert!(!v.uses_extended_model_table(), "{model}");

            let c = Contract::new(MS_DEFAULT).unwrap().with_system_vpd(&v);
            let m = c.main_store_image(&bundle).unwrap();
            assert_eq!(&m[0x1A40..0x1A44], &cs_lid.to_be_bytes(), "{model} cs_lid");
            assert_eq!(&m[0x1A44..0x1A48], &ebcdic(feature, 4)[..], "{model} feature");
            assert_eq!(m[0x1A48], 0, "{model} +48 stays untouched");
            if proc_model {
                assert_eq!(&m[0x1A49..0x1A4C], &ebcdic(model, 3)[..], "{model} +49");
            } else {
                assert_eq!(&m[0x1A49..0x1A4C], &[0, 0, 0], "{model} +49 stays zero");
            }
            assert_eq!(&m[0x1BE0..0x1BE9], &[0; 9], "{model} +1E0..+1E8 stays zero");
            assert_eq!(&m[0x1BE9..0x1BEC], &ebcdic(model, 3)[..], "{model} +1E9");
            assert_eq!(&m[0x1BEC..0x1BF0], &ebcdic(&format!("{model:>4}"), 4)[..], "{model} +1EC");
            assert_eq!(&m[0x1BF0..0x1BF2], &[0; 2], "{model} +1F0..+1F1 stays zero");
            assert_eq!(m[0x1BF2], 0x08, "{model} +1F2 stays 0x08");
            assert_eq!(&m[0x1BF4..0x1BF8], &ebcdic(feature, 4)[..], "{model} +1F4");
        }
    }

    /// Pseudomodel `"00B"` resolves the V3R2 small-systems model table without failing lookup,
    /// `ModelFeatureTable` rearranges the 32-byte `818002F1` row into the rearranged 9404-200
    /// feature 2030 VPD record (`M+1E0..1FF`), stops at the `9F9F9F9F` terminator row, rejects
    /// oversized tables or conflicting `+1C` features, and processor 1 carries CS LID `84800030`
    /// and pseudomodel `" 00B"`.
    #[test]
    fn pseudomodel_00b_resolves_model_table_and_produces_9404_200_vpd_record() {
        let mut tbytes = vec![0u8; ModelTable::LEN];
        tbytes[0] = 3;
        tbytes[1..6].copy_from_slice(&[[0x40].as_slice(), &ebcdic("A02", 3), &[0x08]].concat());
        tbytes[6..11].copy_from_slice(&[[0x40].as_slice(), &ebcdic("F02", 3), &[0x08]].concat());
        tbytes[11..16].copy_from_slice(&[[0x40].as_slice(), &ebcdic("00B", 3), &[0x08]].concat());
        tbytes[0x100] = 1;
        tbytes[0x101..0x106].copy_from_slice(&[[0xF2].as_slice(), &ebcdic("3147", 4)].concat());
        let mt = ModelTable::new(tbytes).unwrap();
        assert!(mt.lists("00B"), "00B must resolve in V3R2 small-systems model table");
        assert!(!mt.lists("200"), "display model 200 is not the table key");

        let row = v3r2_9404_200_row();
        assert_eq!(
            row,
            [
                0x40, 0xF0, 0xF0, 0xC2, 0x40, 0xF2, 0xF0, 0xF0,
                0x00, 0x19, 0x01, 0x01, 0xF2, 0xF0, 0xF3, 0xF0,
                0x06, 0x06, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x02, 0x00, 0x00, 0x00, 0xF2, 0xF0, 0xF3, 0xF0,
            ]
        );
        let expected = expected_9404_200_2030_record();

        // Plain 32-byte rows from offset 0, followed by the 9F9F9F9F end-of-table row.
        let mut page = vec![0u8; 0x200];
        page[0x20..0x40].copy_from_slice(&row);
        page[0x40..0x44].copy_from_slice(&[0x9F; 4]);
        let ft = super::ModelFeatureTable::new(page).unwrap();
        let rec = ft.record("00B", Some("2030")).expect("00B row not found");
        assert_eq!(rec.bytes(), &expected, "rotated record must match live 9404-200 VPD record");
        assert_eq!(rec.feature_bytes(), &ebcdic("2030", 4)[..]);
        assert_eq!(rec.pseudomodel_bytes(), &super::ebcdic_model4("00B")[..]);
        assert_eq!(rec.display_model_bytes(), &super::ebcdic_model4("200")[..]);
        assert_eq!(rec.io_register_tables(), 0x01);
        assert_eq!(rec.piece_bytes(), &ebcdic("2030", 4)[..]);
        assert_eq!(ft.record("00B", Some("9999")), None, "mismatched feature must not match");
        assert_eq!(ft.record("", Some("2030")), None, "blank pseudomodel must not match");
        assert_eq!(ft.record("   ", None), None, "whitespace pseudomodel must not match");

        // Rows after a 9F9F9F9F terminator row are ignored.
        let mut terminated = vec![0u8; 0x200];
        terminated[0x00..0x04].copy_from_slice(&[0x9F; 4]);
        terminated[0x20..0x40].copy_from_slice(&row);
        assert_eq!(super::ModelFeatureTable::new(terminated).unwrap().record("00B", Some("2030")), None);

        // A row with a different processor feature at +1C is never matched via +0C, while a legacy
        // row with blank +1C still matches via +0C.
        let wrong_feat_row = super::ModelFeatureRecord::from_fields(
            [0x02, 0x00, 0x00, 0x00],
            "2114",
            "00B",
            "200",
            [0x00, 0x19, 0x01, 0x01],
            "2030",
            [0x06, 0x06, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00],
        )
        .to_table_row();
        assert_eq!(super::ModelFeatureTable::new(wrong_feat_row.to_vec()).unwrap().record("00B", Some("2030")), None);

        let blank_feat_row = super::ModelFeatureRecord::from_fields(
            [0x02, 0x00, 0x00, 0x00],
            "    ",
            "00B",
            "200",
            [0x00, 0x19, 0x01, 0x01],
            "2030",
            [0x06, 0x06, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00],
        )
        .to_table_row();
        assert!(super::ModelFeatureTable::new(blank_feat_row.to_vec()).unwrap().record("00B", Some("2030")).is_some());

        // Oversized and undersized buffers are refused.
        assert!(super::ModelFeatureTable::new(vec![0u8; super::ModelFeatureTable::ROW_LEN - 1]).is_none());
        assert!(super::ModelFeatureTable::new(vec![0u8; super::ModelFeatureTable::MAX_LEN + 1]).is_none());

        // `with_extended_model_table(false)` opts out even when a pseudomodel is set.
        assert!(!super::SystemVpd::new("200", "2030").with_pseudomodel("00B").with_extended_model_table(false).uses_extended_model_table());

        let rec = super::ModelFeatureRecord::from_table_row(&row);
        assert_eq!(rec.with_io_register_tables(0x08).io_register_tables(), 0x08);

        let vpd = super::SystemVpd::new("200", "2030")
            .with_pseudomodel("00B")
            .with_cs_lid(0x8480_0030)
            .with_processor_pseudomodel("00B")
            .with_model_feature_record(rec);
        assert_eq!(vpd.lookup_model(), "00B");
        assert_eq!(vpd.display_model(), "200");
        assert!(mt.lists(vpd.lookup_model()));

        let contract = Contract::new(MS_DEFAULT).unwrap().with_system_vpd(&vpd).with_model_table(mt.clone());
        let bundle = super::Bundle { vlic: vec![0; 0x2000], cat: vec![0; 0x200], overlay: None };
        let mem = contract.main_store_image(&bundle).unwrap();

        // Processor 1 VPD entry (M+40..4B): CS LID 84800030, feature "2030", pseudomodel " 00B".
        assert_eq!(&mem[0x1A40..0x1A44], &[0x84, 0x80, 0x00, 0x30]);
        assert_eq!(&mem[0x1A44..0x1A48], &[0xF2, 0xF0, 0xF3, 0xF0]);
        assert_eq!(&mem[0x1A48..0x1A4C], &[0x40, 0xF0, 0xF0, 0xC2]);
        // Full 32-byte system VPD model-feature record (M+1E0..1FF).
        assert_eq!(&mem[0x1BE0..0x1C00], &expected);
        // Model table at VPD +200 (0x1C00..0x1E00).
        assert_eq!(&mem[0x1C00..0x1E00], mt.bytes());
    }

    /// Without `818002F1`, a distinct pseudomodel still populates feature, pseudomodel (`+1E8`),
    /// display/password model (`+1EC`), piece (`+1F4`), and single-bus count (`+1F2` = 1),
    /// and `Contract::with_model_feature_record` cleanly replaces that region if applied later.
    #[test]
    fn distinct_pseudomodel_populates_structured_fallback_and_record_override() {
        let vpd = super::SystemVpd::new("200", "2030")
            .with_pseudomodel("00B")
            .with_cs_lid(0x8480_0030)
            .with_processor_pseudomodel("00B");
        let bundle = super::Bundle { vlic: vec![0; 0x2000], cat: vec![0; 0x200], overlay: None };

        let fallback = Contract::new(MS_DEFAULT).unwrap().with_system_vpd(&vpd);
        let mem = fallback.main_store_image(&bundle).unwrap();
        assert_eq!(&mem[0x1BE4..0x1BE8], &ebcdic("2030", 4)[..]);
        assert_eq!(&mem[0x1BE8..0x1BEC], &[0x40, 0xF0, 0xF0, 0xC2]);
        assert_eq!(&mem[0x1BEC..0x1BF0], &[0x40, 0xF2, 0xF0, 0xF0]);
        assert_eq!(mem[0x1BF2], 0x01);
        assert_eq!(&mem[0x1BF4..0x1BF8], &ebcdic("2030", 4)[..]);

        let rec = super::ModelFeatureRecord::from_table_row(&v3r2_9404_200_row());
        let replaced = fallback.with_model_feature_record(rec);
        let mem2 = replaced.main_store_image(&bundle).unwrap();
        assert_eq!(&mem2[0x1BE0..0x1C00], &expected_9404_200_2030_record());
        assert_eq!(&mem2[0x1A40..0x1A4C], &[0x84, 0x80, 0x00, 0x30, 0xF2, 0xF0, 0xF3, 0xF0, 0x40, 0xF0, 0xF0, 0xC2]);
    }
}
