//! The load source's objects placed in real storage, and what is declared into the placed
//! image at the image's own addresses.
//!
//! * **Placement** -- the load source's objects written into real storage, as the vector page's
//!   load table names them (16-byte entries: object id u32, size u32, real address u64), and
//!   replaced by the copies an installed load source carries when the IPL runs from it.
//! * **The IPL declaration** -- what the service processor delivers into the hypervisor area:
//!   the IPL parameter block (IPL type, keylock, load-source unit), the environment and console
//!   mode bytes, the processor counter, and the main-store size field and main-store cards of
//!   the placed image's memory configuration.
//! * **The system unit's vital product data** -- model and processor feature.
//! * **The service processor's records** -- what the system writes to the service processor's
//!   store (the system record with its serial, type, unique ID and load-source disk, the panel's
//!   copy of it, the system unit's VPD), written back at the next power-on into the buffers the
//!   system reads them from, whichever disks it is given.
//!
//! Every write into guest storage goes through the [`Storage`] the system hands in -- the
//! system's write, which attaches main store where the placement reaches storage nothing is
//! attached to yet.  Nothing here prints: each act returns a record and the caller reports it.
//! Where things are in the placed image is the [`Layout`] the image profile declares.

use std::collections::BTreeMap;
use std::fmt;

use solstice_formats::ebcdic;
use solstice_media::loadsource::{self, TableLayout};
use solstice_media::medium::{MediumError, ObjectDirectory, Refusal};
use solstice_media::profile::{Profile, ProfileError};

use crate::models;

const MB: u64 = 1 << 20;
/// A real address held in a doubleword pointer.
pub const REAL: u64 = (1 << 52) - 1;
/// The real address an E=R pointer of the boot control block names: its low 48 bits.
const E_R_REAL: u64 = (1 << 48) - 1;

/// The name of an IPL type as the parameter block carries it.
pub fn ipl_type_name(ipl_type: u64) -> &'static str {
    match ipl_type & 3 {
        0 => "A",
        1 => "B",
        2 => "C",
        _ => "D",
    }
}

/// Why the placement refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlacementError {
    /// The placed objects are not one image: the vector page's boot control block names a
    /// hypervisor area whose declaration pointers leave the object that holds it.
    NotOneImage(String),
    /// A model or feature the system unit's VPD cannot carry.
    Asset(String),
    /// The vector object's load table cannot be followed, or names an object whose copy does
    /// not fit its entry.
    NotPlaceable(String),
    /// Anything else the placement will not do, or cannot.
    Refused(String),
}

impl PlacementError {
    pub fn message(&self) -> &str {
        match self {
            PlacementError::NotOneImage(m)
            | PlacementError::Asset(m)
            | PlacementError::NotPlaceable(m)
            | PlacementError::Refused(m) => m,
        }
    }
}

impl fmt::Display for PlacementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for PlacementError {}

impl From<MediumError> for PlacementError {
    fn from(e: MediumError) -> Self {
        match e.refusal {
            Refusal::NotPlaceable => PlacementError::NotPlaceable(e.message),
            _ => PlacementError::Refused(e.message),
        }
    }
}

fn refused<T>(message: String) -> Result<T, PlacementError> {
    Err(PlacementError::Refused(message))
}

/// Guest storage, as the placement reaches it: the system's.
pub trait Storage {
    /// `n` bytes at real `real`.
    fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String>;
    /// Write `data` at real `real` as the placer, attaching storage there first where none is
    /// attached yet.
    fn place(&mut self, real: u64, data: &[u8]) -> Result<(), String>;
    /// The system's write; `source` labels it for the tag-provenance ledger.
    fn write(&mut self, real: u64, data: &[u8], source: Option<u8>) -> Result<(), String>;
}

fn read(g: &dyn Storage, real: u64, n: usize) -> Result<Vec<u8>, PlacementError> {
    match g.read_real(real, n) {
        Ok(b) if b.len() == n => Ok(b),
        Ok(b) => refused(format!("real {real:#x}: {} of {n} bytes read", b.len())),
        Err(e) => refused(e),
    }
}

fn read_u64(g: &dyn Storage, real: u64) -> Result<u64, PlacementError> {
    let b = read(g, real, 8)?;
    Ok(u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

fn read_u32(g: &dyn Storage, real: u64) -> Result<u32, PlacementError> {
    let b = read(g, real, 4)?;
    Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn place(g: &mut dyn Storage, real: u64, data: &[u8]) -> Result<(), PlacementError> {
    g.place(real, data).or_else(refused)
}

fn write(g: &mut dyn Storage, real: u64, data: &[u8], source: Option<u8>) -> Result<(), PlacementError> {
    g.write(real, data, source).or_else(refused)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Where the declarations land in the placed image (real addresses and offsets).  The image
/// supplies them; the environment names none of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// The boot control block's doubleword that holds the load table's real address.
    pub load_table_pointer: u64,
    /// Entries read at most (a table, not a chain).
    pub load_table_max: u64,
    /// Real doubleword -> the hypervisor area.
    pub hypervisor_area_pointer: u64,
    /// Hypervisor area + slot -> the IPL parameter block.
    pub ipl_parameters_slot: u64,
    /// Hypervisor area + slot -> the system unit's VPD area.
    pub system_vpd_slot: u64,
    /// Hypervisor area + slots -> (hardware, operator) records.
    pub asset_record_slots: (u64, u64),
    /// Real doubleword -> the memory-configuration area.
    pub configuration_pointer: u64,
    /// Offset in that area of the u32 count of MB of main store.
    pub main_store_field: u64,
    // The main-store cards in the same area: a byte of present bits and a byte of functional
    // bits (card i is bit 0x80 >> i), one doubleword pointer per card to its record, and the
    // area's leading bytes a record must lie in; in a record, the card's size in MB (u32) and
    // its status byte (0 = operational).
    pub card_present_byte: u64,
    pub card_functional_byte: u64,
    pub card_pointers: u64,
    pub card_slots: u64,
    pub card_record_length: u64,
    pub card_size_field: u64,
    pub card_status_byte: u64,
    pub card_area_copied: u64,
    pub environment_mode_byte: u64,
    pub console_mode_byte: u64,
    /// Doubleword the processors count themselves in.
    pub processor_counter: u64,
    /// The boot control block's pointer to the first processor area, and the offset in a
    /// processor area of the processor's cache description.
    pub processor_area_pointer: u64,
    pub processor_cache_vpd: u64,
    /// The offsets in a processor area of the processor's cycle time and time-base period.
    pub processor_cycle_time: u64,
    pub processor_time_base_period: u64,
    /// The offset in a processor area of the processor's type (4 EBCDIC bytes), which the
    /// service tools show as the system processor's type: the processor feature.
    pub processor_type_vpd: u64,
    /// The boot control block's and the NACA's pointers to the I/O VPD blob.
    pub io_vpd_pointer: u64,
    pub io_vpd_naca_pointer: u64,
    /// Object-id high bytes a load table may name.
    pub model_ids: Vec<u64>,
    /// The high byte that stands for the declared model.
    pub model_wildcard: u64,
    /// System VPD: 4 EBCDIC bytes, right-justified.
    pub vpd_model_field: u64,
    /// System VPD: 4 EBCDIC bytes.
    pub vpd_feature_field: u64,
    /// The part of the system VPD the store keeps ...
    pub unit_record_offset: u64,
    /// ... as the system writes it to the service processor.
    pub unit_record_length: u64,
    /// The operator (panel) copy of the system record.
    pub asset_record_length: u64,
    /// The service processor's copy.
    pub system_record_length: u64,
    /// The hypervisor area's slots the placed image leaves null because its own code computes
    /// them, (slot, offset in the area): such a slot names area + offset.  Empty when every
    /// slot is filled in the image (derived from the image's SP-areas mapper, `Image::place`).
    pub area_offsets: Vec<(u64, u64)>,
}

impl Layout {
    /// What the hypervisor area's slot `off` names, its doubleword in the image being `raw`:
    /// the doubleword, or, null, area + the offset the image's code computes for it.
    pub fn slot_value(&self, area: u64, off: u64, raw: u64) -> u64 {
        if raw != 0 {
            return raw;
        }
        self.area_offsets.iter().find(|(slot, _)| *slot == off).map_or(0, |(_, k)| area + k)
    }
}

/// The SP-areas header (u64 per area at area + 8 * i) as V4R4's image carries it (hypervisor area
/// real 0x9d480 on the V4R4 install disc), staged by the hardware environment's service
/// processor for an image whose areas its own mapper lays out and whose header it leaves zero
/// (V4R3's directed IPL moves the IPL parameters with entry 8's length).  Not decoded for
/// V4R3's service processor: declared as V4R4's table (V4R5's differs only in entries 12 and 18).
const SP_AREA_HEADER: [u64; 24] = [
    0x200, 0x100, 0x80, 0x40, 0x80, 0x80, 0x80, 0x80, 0x40, 0x40, 0x400, 0x400, 0x80, 0x3c80, 0x800, 0x800, 0x800, 0x100, 0x40,
    0x280, 0, 0, 0x400, 0,
];

impl Layout {
    /// The image's layout, from the image profile's `[image.layout]`.
    pub fn from_profile(profile: &Profile) -> Result<Layout, ProfileError> {
        let lay = profile.layout("layout")?;
        let slots = lay.ints("asset_record_slots")?;
        let (hardware, operator) = match slots.as_slice() {
            [hardware, operator] => (*hardware, *operator),
            _ => return Err(ProfileError("[image.layout] asset_record_slots is not a pair".to_string())),
        };
        Ok(Layout {
            load_table_pointer: lay.int("load_table_pointer")?,
            load_table_max: lay.int("load_table_max")?,
            hypervisor_area_pointer: lay.int("hypervisor_area_pointer")?,
            ipl_parameters_slot: lay.int("ipl_parameters_slot")?,
            system_vpd_slot: lay.int("system_vpd_slot")?,
            asset_record_slots: (hardware, operator),
            configuration_pointer: lay.int("configuration_pointer")?,
            main_store_field: lay.int("main_store_field")?,
            card_present_byte: lay.int("card_present_byte")?,
            card_functional_byte: lay.int("card_functional_byte")?,
            card_pointers: lay.int("card_pointers")?,
            card_slots: lay.int("card_slots")?,
            card_record_length: lay.int("card_record_length")?,
            card_size_field: lay.int("card_size_field")?,
            card_status_byte: lay.int("card_status_byte")?,
            card_area_copied: lay.int("card_area_copied")?,
            environment_mode_byte: lay.int("environment_mode_byte")?,
            console_mode_byte: lay.int("console_mode_byte")?,
            processor_counter: lay.int("processor_counter")?,
            processor_area_pointer: lay.int("processor_area_pointer")?,
            processor_cache_vpd: lay.int("processor_cache_vpd")?,
            processor_cycle_time: lay.int("processor_cycle_time")?,
            processor_time_base_period: lay.int("processor_time_base_period")?,
            processor_type_vpd: lay.int("processor_type_vpd")?,
            io_vpd_pointer: lay.int("io_vpd_pointer")?,
            io_vpd_naca_pointer: lay.int("io_vpd_naca_pointer")?,
            model_ids: lay.ints("model_ids")?,
            model_wildcard: lay.int("model_wildcard")?,
            vpd_model_field: 0x31,
            vpd_feature_field: 0x35,
            unit_record_offset: UNIT_RECORD_OFFSET as u64,
            unit_record_length: UNIT_RECORD_LENGTH as u64,
            asset_record_length: ASSET_RECORD_LENGTH as u64,
            system_record_length: 0x100,
            area_offsets: Vec::new(),
        })
    }
}

/// The image as its profile describes it: the vector page and the nucleus, where the first
/// instruction is fetched from, the layout of its declarations, the words of its requests, and
/// the two architected blocks the environment reaches it through.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Image {
    pub layout: Layout,
    /// The load source's vector page object.
    pub vector_object: String,
    pub vector_base: u64,
    pub nucleus_object: String,
    pub nucleus_base: u64,
    /// The real address the first instruction is fetched from.
    pub entry: u64,
    /// Who sets the processor up for that first instruction.
    pub cold_start: ColdStart,
    /// The image's reserved-opcode words: the halt and the log record.
    pub requests: (u64, u64),
    /// The `sc` code of the guest's power-off call.
    pub power_off_call: u64,
    /// The interrupt controller's block: (base, size).
    pub interrupt_controller: (u64, u64),
    /// The direct-store error interrupt's entry, an offset from the vector base.
    pub error_vector: u64,
    /// In the processor area, the byte that says a direct-store error is expected.
    pub error_expected_offset: u64,
    /// The processor's cache description the machine presents, whose data-cache line is the
    /// line `dcbz` zeroes: the modelled processor's, with the declared model's cache lines under
    /// the hardware environment ([`Image::for_declaration`]).
    pub processor_cache: ProcessorCacheVpd,
    /// The model whose cache lines `processor_cache` carries, under the hardware environment;
    /// None = the modelled processor's own.
    pub cache_model: Option<String>,
    /// Where the image leaves its requests to the service processor before an `attn`
    /// (`[image.attention]`); None = every `attn` ends the machine.
    pub attention: Option<Attention>,
}

/// The attention area an image publishes for the service processor: what the guest writes there
/// before it executes `attn` (the PowerPC AS "service processor attention", primary opcode 0,
/// extended opcode 256), and so what tells a request the processor is resumed after from a
/// termination it is not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attention {
    /// The boot control block's doubleword holding the area's address.
    pub area_pointer: u64,
    /// Offsets in the area: the request slot, the command byte in it, the terminate slot.
    pub request: u64,
    pub command: u64,
    pub terminate: u64,
    /// The halfword the terminate slot holds once a termination is signalled.
    pub terminate_mark: u64,
    /// The commands the machine answers and resumes the processor after.
    pub resume: Vec<u64>,
}

impl Attention {
    /// The request slot's length: the processor's id (u8), the command (u8), a halfword and a
    /// doubleword.
    pub const SLOT: u64 = 12;

    /// From `[image.attention]`, when the role table has one.  The command byte must lie in the
    /// request slot, or every `attn` would read past it.
    fn from_profile(profile: &Profile) -> Result<Option<Attention>, ProfileError> {
        let img = profile.image();
        if img.table().table("attention").is_none() {
            return Ok(None);
        }
        let a = img.sub("attention")?;
        let at = Attention {
            area_pointer: a.int("area_pointer")?,
            request: a.int("request")?,
            command: a.int("command")?,
            terminate: a.int("terminate")?,
            terminate_mark: a.int("terminate_mark")?,
            resume: a.ints("resume")?,
        };
        if at.command < at.request || at.command >= at.request + Attention::SLOT {
            return Err(ProfileError(format!(
                "[image.attention] command = {:#x} is not a byte of the request slot (request = {:#x}, {} bytes)",
                at.command,
                at.request,
                Attention::SLOT
            )));
        }
        Ok(Some(at))
    }

    /// The command byte's offset in the request slot.
    pub fn command_in_slot(&self) -> usize {
        (self.command - self.request) as usize
    }
}

impl Image {
    /// From the profile's `[image]`, `[image.layout]` and `[image.requests]`.
    pub fn from_profile(profile: &Profile) -> Result<Image, ProfileError> {
        let img = profile.image();
        let lay = profile.layout("layout")?;
        let req = profile.layout("requests")?;
        Ok(Image {
            layout: Layout::from_profile(profile)?,
            vector_object: img.text("vector_object")?.to_string(),
            vector_base: img.int("vector_base")?,
            nucleus_object: img.text("nucleus_object")?.to_string(),
            nucleus_base: img.int("nucleus_base")?,
            entry: img.int("entry")?,
            cold_start: ColdStart::VectorCode,
            requests: (req.int("halt")?, req.int("log_record")?),
            power_off_call: req.int("power_off_call")?,
            interrupt_controller: (lay.int("interrupt_controller")?, lay.int("interrupt_controller_size")?),
            error_vector: lay.int("direct_store_error_entry")?,
            error_expected_offset: lay.int("processor_area_error_expected")?,
            processor_cache: ProcessorCacheVpd::MODELLED,
            cache_model: None,
            attention: Attention::from_profile(profile)?,
        })
    }
}

impl Image {
    /// The image a declaration places: [`Image::for_machine`] of its hardware model
    /// ([`Declaration::hardware`]) presenting its VPD model's cache lines.  A model the profile
    /// names no vector object for is refused by the key that chose it; a VPD model
    /// [`models::MODELS`] does not name, over a system unit it does not name either, by `model`.
    pub fn for_declaration(profile: &Profile, decl: &Declaration) -> Result<Image, ProfileError> {
        let key = if decl.hardware_model.is_some() { "hardware_model" } else { "model" };
        Image::placed(profile, decl.environment, decl.hardware(), &decl.model, |chose, refusal| match chose {
            Chose::SystemUnit => format!("[machine] {key} = {:?}: {refusal}", decl.hardware()),
            Chose::Processor => format!("[machine] model = {:?}: {refusal}", decl.model.trim()),
        })
    }

    /// The image an IPL under `environment` places on a machine of `model`: the profile's, and
    /// under the hardware environment the model's own vector object at real 0
    /// (`[image.hardware]`), entered past its start of page with the processor set up by the
    /// machine, and the model's cache lines ([`models::MODELS`]) in the processor's cache
    /// description.  A model with no vector object or no row is refused, naming those known.
    pub fn for_machine(profile: &Profile, environment: MachineEnvironment, model: &str) -> Result<Image, ProfileError> {
        Image::placed(profile, environment, model, model, |_, refusal| refusal)
    }

    /// [`Image::for_machine`] of the system unit `hardware` presenting the cache lines of the
    /// VPD model `vpd` -- of the system unit's model where [`models::MODELS`] does not name
    /// `vpd` -- each refusal worded by `refused`.
    fn placed(
        profile: &Profile, environment: MachineEnvironment, hardware: &str, vpd: &str, refused: impl Fn(Chose, String) -> String,
    ) -> Result<Image, ProfileError> {
        let mut image = Image::from_profile(profile)?;
        if environment == MachineEnvironment::Hardware {
            let (hardware, vpd) = (hardware.trim(), vpd.trim());
            let hw = profile.layout("hardware")?;
            let vectors = hw.sub("vector_objects")?;
            let known: Vec<&str> = vectors.table().keys().collect();
            let Ok(vector) = vectors.text(hardware) else {
                return Err(ProfileError(refused(
                    Chose::SystemUnit,
                    format!(
                        "the hardware environment places the vector object of the declared model, and the image profile names \
                         none for model {hardware:?} -- it knows {}",
                        if known.is_empty() { "none".to_string() } else { known.iter().map(|m| format!("{m:?}")).collect::<Vec<_>>().join(", ") }
                    ),
                )));
            };
            let Some(lines) = models::model(vpd).or_else(|| models::model(hardware)) else {
                return Err(ProfileError(refused(
                    Chose::Processor,
                    format!(
                        "the hardware environment presents the cache lines of the declared model, else of its system unit's, \
                         and the machine knows neither model {vpd:?} nor model {hardware:?} -- it knows {}",
                        models::known()
                    ),
                )));
            };
            image.vector_object = vector.to_string();
            image.entry = hw.int("entry")?;
            image.cold_start = ColdStart::Machine;
            image.processor_cache =
                ProcessorCacheVpd { instruction_block: lines.instruction_block, data_line: lines.data_line, ..ProcessorCacheVpd::MODELLED };
            image.cache_model = Some(lines.model.to_string());
        }
        Ok(image)
    }
}

/// Which declared model a refusal of [`Image::placed`] is about.
#[derive(Clone, Copy)]
enum Chose {
    /// The system unit's: its vector object.
    SystemUnit,
    /// The VPD's: its processor's cache lines.
    Processor,
}

/// Who sets the processor up for the image's first instruction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColdStart {
    /// The vector object's own start-up code, at the image's entry.
    #[default]
    VectorCode,
    /// The machine: the vector object carries no start-up code, so the machine does what that
    /// code does -- the machine state register, the real-address window base in r13, the
    /// processor counter counted and the processor's area in SPRG0 -- and enters at the entry.
    Machine,
}

/// Where the IPL declaration writes, as the placed image names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HypervisorArea {
    /// The hypervisor area.
    pub area: u64,
    /// The IPL parameter block its slot names.
    pub parameters: u64,
    /// The system unit's VPD area its slot names.
    pub vpd: u64,
    /// The placed object that holds all three.
    pub holder: String,
    pub base: u64,
    pub end: u64,
}

/// Follow the boot control block's pointer to the hypervisor area and the area's two slots the
/// IPL declaration writes through, without writing.  `read(real)` reads a doubleword of the
/// placed image; `objects` is (object id, real base, size) for each placed object.  The IPL
/// parameter block and the system VPD area belong to the object that holds the area: a vector
/// page and the object placed at the address it names are one image only then.
pub fn hypervisor_area(
    read: &dyn Fn(u64) -> Result<u64, PlacementError>, objects: &[(String, u64, u64)], layout: &Layout,
) -> Result<HypervisorArea, PlacementError> {
    let q = |real: u64| read(real).map(|v| v & REAL);
    let not_one = |message: String| Err(PlacementError::NotOneImage(message));
    let area = q(layout.hypervisor_area_pointer)?;
    if area == 0 {
        return not_one(format!(
            "the boot control block's hypervisor-area pointer (real {:#x}) is null",
            layout.hypervisor_area_pointer
        ));
    }
    let top = layout.ipl_parameters_slot.max(layout.system_vpd_slot) + 8;
    let Some((oid, base, size)) = objects.iter().find(|(_, base, size)| *base <= area && area + top <= base + size)
    else {
        return not_one(format!(
            "the vector page names a hypervisor area at real {area:#x}, and no placed object holds it"
        ));
    };
    let (parms, vpd) = (
        layout.slot_value(area, layout.ipl_parameters_slot, q(area + layout.ipl_parameters_slot)?),
        layout.slot_value(area, layout.system_vpd_slot, q(area + layout.system_vpd_slot)?),
    );
    let bad: Vec<String> = [("IPL parameter block", parms), ("system VPD", vpd)]
        .iter()
        .filter(|(_, v)| !(*v != 0 && *base <= *v && *v < base + size))
        .map(|(what, v)| format!("its {what} pointer holds {v:#x}"))
        .collect();
    if !bad.is_empty() {
        return not_one(format!(
            "the vector page names a hypervisor area at real {area:#x}, in {oid} (real {base:#x}..{:#x}), and {}, \
             outside that object",
            base + size,
            bad.join(" and ")
        ));
    }
    Ok(HypervisorArea { area, parameters: parms, vpd, holder: oid.clone(), base: *base, end: base + size })
}

/// The IPL parameter block: offset -> (size in bytes, value).
pub type ParameterBlock = BTreeMap<u64, (u8, u64)>;

/// The IPL parameter block the service processor delivers, offset -> (size, value): +0x00 the
/// flags (a directed IPL), +0x01 the format (0), +0x15 the keylock (one-hot, manual), +0x16 the
/// IPL type (low two bits, D), +0x1a the IPL source.
pub fn ipl_parameters() -> ParameterBlock {
    [(0x00, (1, 0x02)), (0x01, (1, 0x00)), (0x15, (1, 0x02)), (0x16, (1, 0x03)), (0x1A, (2, 0x0000))].into_iter().collect()
}

/// The IPL source a format-0 IPL parameter block presents under the hardware environment.
/// The licensed internal code derives the source from three bytes of the block: a non-zero
/// reason at +0x2a decides first and marks main store preserved, so it is declared 0 (the
/// service processor clears main store for the IPL); with +0x1d bit 0x80 set, +0x1a selects the
/// source (0x08 source 1, 0x01 source 4), each with power-on reset.  With +0x1d bit 0x80 clear
/// the code falls into its default arm, which gives source 1 under the simulator environment
/// and traps under the hardware's -- so the hardware environment always declares the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatZeroIplSource {
    /// Source 1, an IPL from the installed load source (types A, B and C): +0x1d 0x80, +0x1a
    /// 0x08 -- the source the simulator environment's default arm gives every IPL.
    One,
    /// Source 4, the IPL from the install media (type D): +0x1d 0x80, +0x1a 0x01.
    Four,
}

impl FormatZeroIplSource {
    /// The source for an IPL of `ipl_type` (0 A, 1 B, 2 C, 3 D).
    pub fn for_ipl(ipl_type: u64) -> FormatZeroIplSource {
        if ipl_type == 3 {
            FormatZeroIplSource::Four
        } else {
            FormatZeroIplSource::One
        }
    }

    /// The source the licensed internal code reads from the block.
    pub fn source(self) -> u16 {
        match self {
            FormatZeroIplSource::One => 1,
            FormatZeroIplSource::Four => 4,
        }
    }

    /// The block's bytes: (+0x1d, +0x1a).
    pub fn flags(self) -> (u8, u8) {
        match self {
            FormatZeroIplSource::One => (0x80, 0x08),
            FormatZeroIplSource::Four => (0x80, 0x01),
        }
    }
}

/// The firmware environment the licensed internal code runs under, as its environment-mode
/// byte selects it.  Under the simulator environment the code calls on the firmware through
/// the reserved opcode and the machine supplies those services; under the hardware environment
/// it runs as on a real system unit: the service processor is a unit of the bus, and the
/// machine presents what that unit's firmware and service processor present -- the hardware
/// I/O VPD, the processor's cache description, the format-0 IPL source, the model's vector
/// object.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MachineEnvironment {
    #[default]
    Simulator,
    Hardware,
}

impl MachineEnvironment {
    pub const ALL: [MachineEnvironment; 2] = [MachineEnvironment::Simulator, MachineEnvironment::Hardware];

    /// The name the chassis file gives it (`[machine] environment`).
    pub const fn name(self) -> &'static str {
        match self {
            MachineEnvironment::Simulator => "simulator",
            MachineEnvironment::Hardware => "hardware",
        }
    }

    /// The environment-mode byte the image reads.
    pub const fn byte(self) -> u8 {
        match self {
            MachineEnvironment::Simulator => 0,
            MachineEnvironment::Hardware => 1,
        }
    }
}

impl std::fmt::Display for MachineEnvironment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.name())
    }
}

impl std::str::FromStr for MachineEnvironment {
    type Err = ();

    /// The name the chassis file gives it, and no other spelling.
    fn from_str(s: &str) -> Result<MachineEnvironment, ()> {
        MachineEnvironment::ALL.into_iter().find(|e| e.name() == s).ok_or(())
    }
}

/// What the chassis declares and the environment writes into the image: the facts about the
/// modelled machine that nothing inside the guest can derive.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Declaration {
    pub main_store_mb: u64,
    /// The main-store cards the machine presents, MB each, in card order.
    pub main_store_cards: Vec<u64>,
    pub ipl_parameters: Option<ParameterBlock>,
    /// 0 A, 1 B, 2 C, 3 D; `None` = the block's own.
    pub ipl_type: Option<u64>,
    /// One-hot: 1 secure, 2 manual, 4 normal, 8 auto.
    pub keylock: Option<u64>,
    /// The bus the load source's IOP is on.
    pub load_source_bus: Option<i64>,
    pub load_source_unit: Option<i64>,
    /// The load-source device's address behind its IOP (its resource's key, high halfword:
    /// `0x0101` IOA 1 device 1), at block `+0x06`.  Written on every IPL type and in both
    /// environments, as the service processor writes it: the address of the device the IPL
    /// reads (the disk on an A or B IPL, the optical on a D IPL).  What the system does with it:
    /// on an A or B IPL the IOP marks the resource of that address as the load source; on a D
    /// IPL it keeps the bit its own table carries, so the field is read and not decisive.
    pub load_source_device: Option<u16>,
    /// The environment the image runs under: the byte it reads, and what the machine presents
    /// beside it.
    pub environment: MachineEnvironment,
    pub console_mode: Option<u64>,
    pub processor_counter: Option<i64>,
    pub model: String,
    pub feature: String,
    /// The model whose system unit the hardware environment presents (its vector object), when
    /// it is not `model`'s own; None = `model`'s.  `model` and `feature` are the VPD's either way.
    pub hardware_model: Option<String>,
    /// The processor's time base, ticks a second: the hardware environment's service processor
    /// presents its period and the processor's cycle time ([`ProcessorTiming`]).
    pub time_base_rate: Option<u64>,
}

impl Declaration {
    /// The model whose vector object the hardware environment places: `hardware_model`, or
    /// `model` where none is declared.
    pub fn hardware(&self) -> &str {
        self.hardware_model.as_deref().unwrap_or(&self.model).trim()
    }

    /// The system unit as the IPL's environment line names it: the model whose vector object is
    /// placed, and the VPD's model too where it is another.
    pub fn system_unit(&self) -> String {
        let (hardware, vpd) = (self.hardware(), self.model.trim());
        if hardware == vpd {
            format!("model {hardware:?}")
        } else {
            format!("model {hardware:?} (VPD model {vpd:?})")
        }
    }
}

/// The processor's cache description, 32 bytes at a processor area's cache-VPD offset: the
/// licensed internal code copies them into the processor VPD record and strides its storage
/// clears by the data-cache line, one `dcbz` a line, so the line presented is the line `dcbz`
/// zeroes.  On hardware the service processor leaves them there before
/// the first instruction; under the simulator environment the image's own code writes them.
/// The field names say what each word holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessorCacheVpd {
    pub instruction_cache_kb: u32,
    pub instruction_block: u32,
    pub data_cache_kb: u32,
    pub data_line: u32,
    pub l2: u64,
    pub l3: u64,
}

impl ProcessorCacheVpd {
    /// The modelled processor's: 4 KB of instruction cache in 64-byte blocks, 4 KB of data
    /// cache in 32-byte lines, no L2, no L3 -- the words the image's simulator-environment code
    /// stores for itself.  The hardware environment presents them with the declared model's
    /// cache lines ([`models::MODELS`]).
    pub const MODELLED: ProcessorCacheVpd =
        ProcessorCacheVpd { instruction_cache_kb: 4, instruction_block: 0x40, data_cache_kb: 4, data_line: 0x20, l2: 0, l3: 0 };

    /// The words as the processor area holds them.
    pub fn to_be_bytes(&self) -> [u8; 32] {
        let mut b = [0u8; 32];
        b[0..4].copy_from_slice(&self.instruction_cache_kb.to_be_bytes());
        b[4..8].copy_from_slice(&self.instruction_block.to_be_bytes());
        b[8..12].copy_from_slice(&self.data_cache_kb.to_be_bytes());
        b[12..16].copy_from_slice(&self.data_line.to_be_bytes());
        b[16..24].copy_from_slice(&self.l2.to_be_bytes());
        b[24..32].copy_from_slice(&self.l3.to_be_bytes());
        b
    }
}

/// The processor's cycle time and time-base period as a processor area holds them: u32 each, the
/// period in 2^-20 time-of-day units (4.096e9 a second) per time-base tick, the cycle time in
/// 2^-22 units -- four times the period's number, as the system's own measurement of the time
/// base gives it.  On hardware the service processor leaves them before the first instruction,
/// and the licensed internal code times its intervals by the period until it has measured the
/// time base itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessorTiming {
    pub cycle_time: u32,
    pub time_base_period: u32,
}

impl ProcessorTiming {
    /// Time-of-day units a second.
    const TOD_PER_SECOND: u128 = 4_096_000_000;

    /// The timing of a time base of `rate` ticks a second, rounded to the nearest unit; `None`
    /// for a rate whose words do not fit.
    pub fn of_rate(rate: u64) -> Option<ProcessorTiming> {
        if rate == 0 {
            return None;
        }
        let period = ((Self::TOD_PER_SECOND << 20) + u128::from(rate) / 2) / u128::from(rate);
        let time_base_period = u32::try_from(period).ok().filter(|p| *p != 0)?;
        let cycle_time = time_base_period.checked_mul(4)?;
        Some(ProcessorTiming { cycle_time, time_base_period })
    }
}

/// The modelled processor's.
impl Default for ProcessorCacheVpd {
    fn default() -> ProcessorCacheVpd {
        ProcessorCacheVpd::MODELLED
    }
}

/// The I/O VPD blob of the hardware environment: a record count, then 0x150-byte records of
/// one bus control adapter each -- a type byte, a tagged copper-bus entry carrying the bus
/// number, three tagged bus-expansion entries.  A 9401-150 has one bus control adapter, one SPD
/// bus and no expansion cards; the first record's bus is the service processor's bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareIoVpd {
    /// The one SPD bus's number.
    pub bus: u16,
}

impl HardwareIoVpd {
    /// The blob's size: what the licensed internal code reads of it (records 0..2).  The image
    /// may keep live data right behind the area, so the blob is never larger.
    pub const SIZE: usize = 0x450;
    /// The copper bus entry's tag.  Record 0 may carry 0x100a or 0x101b on V4R5; V3R6's
    /// `createHardwareObjects` builds the copper bus controller for 0x100a only and otherwise
    /// ends the machine (SRC 5121), so 0x100a is the tag both take.
    pub const COPPER_TAG: u32 = 0x100a;
    const ADAPTER_TYPE: u8 = 1;
    /// The blob as the area holds it.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = vec![0u8; Self::SIZE];
        b[0..4].copy_from_slice(&1u32.to_be_bytes()); // one bus control adapter
        b[0x60] = Self::ADAPTER_TYPE;
        b[0x70..0x74].copy_from_slice(&Self::COPPER_TAG.to_be_bytes());
        b[0x74..0x76].copy_from_slice(&self.bus.to_be_bytes());
        b
    }
}

/// What `declare_ipl` wrote: the IPL parameter block and the bytes beside it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IplDeclaration {
    pub parameters_at: Option<u64>,
    /// Real address the processor's cache description was placed at (the hardware
    /// environment's; not saved).
    pub processor_cache_vpd_at: Option<u64>,
    /// The processor area the cycle time and time-base period were placed in, and the words
    /// (the hardware environment's; not saved).
    pub processor_timing: Option<(u64, ProcessorTiming)>,
    /// Real address the hardware I/O VPD blob was placed at (the hardware environment's; not
    /// saved).
    pub hardware_io_vpd_at: Option<u64>,
    /// The doubleword at the NACA's I/O VPD slot when the image keeps its own there (no NACA:
    /// V4R3's vector object has code at that address), left as it is (not saved).
    pub io_vpd_naca_kept: Option<u64>,
    /// The hardware environment's service processor's work in an image whose SP areas its own
    /// mapper lays out: (null slots filled, header entries staged) (not saved).
    pub sp_areas_filled: Option<(usize, usize)>,
    pub ipl_type: Option<u64>,
    pub keylock: Option<u64>,
    pub environment_mode: Option<u64>,
    pub console_mode: Option<u64>,
    pub processor_counter: Option<i64>,
}

/// What `declare_vpd` wrote into the system unit's VPD area.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VpdDeclaration {
    pub area: u64,
    pub model: String,
    pub feature: String,
}

// ---- the service processor's records ----------------------------------------------------

/// The records the system writes to the service processor's store, by the VPD-write message
/// type that carries each: the system unit's VPD, the system record (the service processor's
/// copy, which also names the load-source disk) and the operator panel's copy of the system
/// record.
pub const NV_UNIT: u32 = 0x451;
pub const NV_SYSTEM: u32 = 0x851;
pub const NV_PANEL: u32 = 0x951;
pub const ASSET_RECORD_LENGTH: usize = 0x80;
/// The system unit's VPD as the store keeps it: the area from +0x1c, 0x64 bytes, and in it the
/// model and processor feature (4 EBCDIC bytes each, right-justified).
pub const UNIT_RECORD_OFFSET: usize = 0x1c;
pub const UNIT_RECORD_LENGTH: usize = 0x64;
pub const UNIT_FIELDS: [(&str, usize); 2] = [("model", 0x31 - UNIT_RECORD_OFFSET), ("feature", 0x35 - UNIT_RECORD_OFFSET)];

/// The store's records, by message type.
pub type Records = BTreeMap<u32, Vec<u8>>;

pub fn nv_name(record: u32) -> Option<&'static str> {
    match record {
        NV_UNIT => Some("unit"),
        NV_SYSTEM => Some("system"),
        NV_PANEL => Some("panel"),
        _ => None,
    }
}

/// A model or processor feature as the VPD holds it: 4 EBCDIC bytes, right-justified.
pub fn unit_field(value: &str, what: &str) -> Result<[u8; 4], PlacementError> {
    let value = value.trim();
    if value.chars().count() > 4 {
        return Err(PlacementError::Asset(format!("{what} '{value}': the field is 4 characters")));
    }
    let bytes = ebcdic::cp037_encode(&format!("{value:>4}"))
        .map_err(|c| PlacementError::Asset(format!("{what} '{value}': {c:?} is not a character the field holds")))?;
    Ok([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// What `supply_nv` did with the store's records.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NvSupply {
    /// (record, real, bytes) written in.
    pub supplied: Vec<(&'static str, u64, usize)>,
    /// Why nothing was written in.
    pub refused: Option<String>,
}

/// One per machine.  The storage is handed to each act; the placement keeps what it placed and
/// what it declared.
#[derive(Clone, Debug, Default)]
pub struct Placement {
    pub image: Image,
    pub decl: Declaration,
    /// (object id, real base, size, why) as placed.
    pub objects: Vec<(String, u64, u64, String)>,
    pub ipl: IplDeclaration,
}

impl Placement {
    pub fn new(image: Image, decl: Declaration) -> Placement {
        Placement { image, decl, objects: Vec::new(), ipl: IplDeclaration::default() }
    }

    pub fn layout(&self) -> &Layout {
        &self.image.layout
    }

    fn main_store_bytes(&self) -> u64 {
        self.decl.main_store_mb * MB
    }

    // -- placement --------------------------------------------------------------------------

    /// The fields a load table is read with.
    pub fn table_layout(&self) -> TableLayout {
        let lay = &self.image.layout;
        TableLayout {
            load_table_pointer: lay.load_table_pointer,
            load_table_max: lay.load_table_max,
            model_wildcard: lay.model_wildcard,
            model_ids: lay.model_ids.clone(),
        }
    }

    /// Place every object the vector page's load table names.  The vector page lands first: the
    /// table is in it, where its boot control block says.  An object whose copy is longer than
    /// the table's entry is placed at the entry's size when the excess is zeros.  Returns the
    /// placed objects, (object id, real base, size, why).
    pub fn place_objects(
        &mut self, g: &mut dyn Storage, directory: &dyn ObjectDirectory,
    ) -> Result<&[(String, u64, u64, String)], PlacementError> {
        let (vector, vector_base) = (self.image.vector_object.clone(), self.image.vector_base);
        let blob = directory.read(directory.get(&vector)?)?;
        place(g, vector_base, &blob)?;
        self.objects.clear();
        for (label, size, real_base) in loadsource::load_table(&blob, vector_base, &self.table_layout(), &vector)? {
            if real_base == vector_base {
                // already placed, above -- and named by the object placed, not by the table's
                // model-wildcard spelling of it (a model's vector object may name its own slot
                // through the wildcard, an id no object on the load source has)
                self.objects.push((vector.clone(), real_base, size, "vector page".to_string()));
                continue;
            }
            let data = directory.read(directory.get(&label)?)?;
            let mut why = label.clone();
            if data.len() as u64 != size {
                why = format!("{label} (its copy {:#x} bytes, the tail past {size:#x} zeros)", data.len());
            }
            place(g, real_base, loadsource::fitted(&label, &data, size)?)?;
            self.objects.push((label, real_base, size, why));
        }
        Ok(&self.objects)
    }

    /// The real address of the placed image's main-store size field: the memory-configuration
    /// area the boot control block points at, plus the field's offset.  Read from the image
    /// placed, so it follows whichever copy was placed.
    pub fn main_store_field(&self, g: &dyn Storage) -> Result<u64, PlacementError> {
        let lay = &self.image.layout;
        let ptr = read_u64(g, lay.configuration_pointer)?;
        let area = ptr & REAL;
        if area == 0 || area >= self.main_store_bytes() {
            return refused(format!(
                "the memory-configuration pointer at real {:#x} holds {ptr:#x} -- not an address in main store; the \
                 image is not placed, or its layout is not this one",
                lay.configuration_pointer
            ));
        }
        Ok(area + lay.main_store_field)
    }

    /// Write the declared size into the placed image's main-store field, so the image agrees
    /// with the storage the system mapped.  Returns (at, before, after); before == after when
    /// the shipped value already agrees (nothing written).  Verified by read-back.
    pub fn declare_main_store_size(&self, g: &mut dyn Storage) -> Result<(u64, u64, u64), PlacementError> {
        let (at, mb) = (self.main_store_field(g)?, self.decl.main_store_mb);
        let before = read_u32(g, at)? as u64;
        if mb == before {
            return Ok((at, before, before));
        }
        write(g, at, &(mb as u32).to_be_bytes(), None)?;
        let after = read_u32(g, at)? as u64;
        if after != mb {
            return refused(format!("the main-store size: wrote {mb} to real {at:#x} and read back {after}"));
        }
        Ok((at, before, after))
    }

    /// Present the declared main-store cards in the memory-configuration area: each card's
    /// present and functional bits, and in its record (which the image ships, zeroed, and names
    /// by pointer) its size and an operational status.  Type, model, part and serial stay zero:
    /// the system lists such a card by its size alone.  The declaration is checked here as the
    /// placement's own invariant (cards present, at most the slots, adding up to main store,
    /// every card's record inside the area), all before the first write, so a refusal leaves
    /// the image as placed.  Returns (card, record real, MB) per card.  Every byte written is
    /// verified by read-back.
    pub fn declare_main_store_cards(&self, g: &mut dyn Storage) -> Result<Vec<(usize, u64, u64)>, PlacementError> {
        let (cards, lay) = (&self.decl.main_store_cards, &self.image.layout);
        if cards.is_empty() {
            return refused("no main-store card declared: main store is presented as cards".to_string());
        }
        if cards.len() as u64 > lay.card_slots {
            return refused(format!(
                "{} main-store cards declared: the memory configuration holds {}",
                cards.len(),
                lay.card_slots
            ));
        }
        let total: u64 = cards.iter().sum();
        if total != self.decl.main_store_mb {
            return refused(format!(
                "the main-store cards add up to {total} MB, main store is {} MB",
                self.decl.main_store_mb
            ));
        }
        let area = self.main_store_field(g)? - lay.main_store_field;
        let mut out = Vec::new();
        for (i, mb) in cards.iter().enumerate() {
            let ptr = read_u64(g, area + lay.card_pointers + 8 * i as u64)? & REAL;
            if !(area < ptr && ptr + lay.card_record_length <= area + lay.card_area_copied) {
                return refused(format!(
                    "main-store card {i}: the image's record pointer holds {ptr:#x}, not a record inside the first \
                     {:#x} bytes of the memory configuration at real {area:#x}",
                    lay.card_area_copied
                ));
            }
            out.push((i, ptr, *mb));
        }
        let bits: u8 = out.iter().map(|(i, _, _)| 0x80u8 >> i).sum();
        let mut wanted: Vec<(String, u64, Vec<u8>)> = Vec::new();
        for (i, ptr, mb) in &out {
            wanted.push((format!("card {i} size"), ptr + lay.card_size_field, (*mb as u32).to_be_bytes().to_vec()));
            wanted.push((format!("card {i} status"), ptr + lay.card_status_byte, vec![0]));
        }
        wanted.push(("present bits".to_string(), area + lay.card_present_byte, vec![bits]));
        wanted.push(("functional bits".to_string(), area + lay.card_functional_byte, vec![bits]));
        for (_what, at, data) in &wanted {
            write(g, *at, data, None)?;
        }
        for (what, at, data) in &wanted {
            let got = read(g, *at, data.len())?;
            if got != *data {
                return refused(format!(
                    "main-store cards: the {what}, wrote {} at real {at:#x} and read back {}",
                    hex(data),
                    hex(&got)
                ));
            }
        }
        Ok(out)
    }

    // -- the IPL declaration ----------------------------------------------------------------

    fn area(&self, g: &dyn Storage) -> Result<u64, PlacementError> {
        Ok(read_u64(g, self.image.layout.hypervisor_area_pointer)? & REAL)
    }

    fn slot(&self, g: &dyn Storage, off: u64) -> Result<u64, PlacementError> {
        let area = self.area(g)?;
        Ok(self.image.layout.slot_value(area, off, read_u64(g, area + off)? & REAL))
    }

    /// The placed image's hypervisor area and the blocks the IPL declaration writes, checked to
    /// be one image ([`hypervisor_area`]).
    pub fn hypervisor_area(&self, g: &dyn Storage) -> Result<HypervisorArea, PlacementError> {
        let objects: Vec<(String, u64, u64)> =
            self.objects.iter().map(|(label, base, size, _)| (label.clone(), *base, *size)).collect();
        hypervisor_area(&|real| read_u64(g, real), &objects, &self.image.layout)
    }

    /// The IPL source the hardware environment's block presents, by the IPL's type; `None`
    /// under the simulator environment, whose block leaves the source to the code's default.
    pub fn hardware_ipl_source(&self) -> Result<Option<FormatZeroIplSource>, PlacementError> {
        match (self.decl.environment, self.decl.ipl_type) {
            (MachineEnvironment::Simulator, _) => Ok(None),
            (MachineEnvironment::Hardware, Some(ipl_type)) => Ok(Some(FormatZeroIplSource::for_ipl(ipl_type))),
            (MachineEnvironment::Hardware, None) => refused("the hardware environment's IPL parameters name their source by the IPL's type, and none is declared".to_string()),
        }
    }

    /// The IPL parameter block as declared.
    pub fn ipl_parameters(&self) -> Result<ParameterBlock, PlacementError> {
        let d = &self.decl;
        let mut block = d.ipl_parameters.clone().unwrap_or_default();
        if let Some(ipl_type) = d.ipl_type {
            block.insert(0x16, (1, ipl_type & 0x03));
        }
        if let Some(keylock) = d.keylock {
            block.insert(0x15, (1, keylock & 0x0F));
        }
        if let Some(source) = self.hardware_ipl_source()? {
            let (flags, select) = source.flags();
            block.insert(0x1D, (1, u64::from(flags)));
            block.insert(0x1A, (2, u64::from(select) << 8));
            block.insert(0x2A, (1, 0));
        }
        // format 0 carries the load source's address: its bus in the low nibble of byte 0x02,
        // its bus unit in the high nibble of byte 0x03; the other nibble is the block's own
        let mut nibble = |off: u64, shift: u32, value: i64, what: &str| -> Result<(), PlacementError> {
            if !(0..=0xF).contains(&value) {
                return refused(format!("the {what} {value} does not fit its nibble of the IPL parameters (0..15)"));
            }
            let old = block.get(&off).map_or(0, |(_, v)| *v);
            block.insert(off, (1, (old & !(0xF << shift) & 0xFF) | ((value as u64) << shift)));
            Ok(())
        };
        if let Some(bus) = d.load_source_bus {
            nibble(0x02, 0, bus, "load-source bus")?;
        }
        if let Some(unit) = d.load_source_unit {
            nibble(0x03, 4, unit, "load-source unit")?;
        }
        if let Some(device) = d.load_source_device {
            block.insert(0x06, (2, u64::from(device)));
        }
        Ok(block)
    }

    /// What the hardware environment's service processor leaves in the image before the first
    /// instruction: the processor's cache description in processor area 0, and the I/O VPD blob
    /// where the boot control block points, that pointer given to the NACA too.  Both pointers
    /// are E=R addresses (the real address is the low 48 bits).
    fn declare_hardware_vpd(&mut self, g: &mut dyn Storage, lay: &Layout) -> Result<(), PlacementError> {
        let area = read_u64(g, lay.processor_area_pointer)? & E_R_REAL;
        if area == 0 {
            return refused(format!("the boot control block names no processor area (real {:#x} is 0)", lay.processor_area_pointer));
        }
        let at = area + lay.processor_cache_vpd;
        place(g, at, &self.image.processor_cache.to_be_bytes())?;
        self.ipl.processor_cache_vpd_at = Some(at);
        if let Some(rate) = self.decl.time_base_rate {
            let Some(t) = ProcessorTiming::of_rate(rate) else {
                return refused(format!("a time base of {rate} ticks a second has no period the processor area holds"));
            };
            place(g, area + lay.processor_cycle_time, &t.cycle_time.to_be_bytes())?;
            place(g, area + lay.processor_time_base_period, &t.time_base_period.to_be_bytes())?;
            self.ipl.processor_timing = Some((area, t));
        }
        let feature = self.decl.feature.trim();
        if !feature.is_empty() {
            place(g, area + lay.processor_type_vpd, &unit_field(feature, "topology.feature")?)?;
        }
        let Some(bus) = self.decl.load_source_bus.and_then(|b| u16::try_from(b).ok()) else {
            return refused("the hardware environment's I/O VPD names the load source's bus, and none is declared".to_string());
        };
        let ptr = read_u64(g, lay.io_vpd_pointer)?;
        let blob = ptr & E_R_REAL;
        if blob == 0 {
            return refused(format!("the boot control block names no I/O VPD area (real {:#x} is 0)", lay.io_vpd_pointer));
        }
        place(g, blob, &HardwareIoVpd { bus }.to_bytes())?;
        // the NACA is given the pointer where the image keeps its slot empty; a doubleword
        // there is the image's own (V4R3 has no NACA: real 0x10000 is its vector object's code)
        match read_u64(g, lay.io_vpd_naca_pointer)? {
            0 => place(g, lay.io_vpd_naca_pointer, &ptr.to_be_bytes())?,
            kept => self.ipl.io_vpd_naca_kept = Some(kept),
        }
        self.ipl.hardware_io_vpd_at = Some(blob);
        Ok(())
    }

    /// Write what the service processor delivers before the first instruction: the processor
    /// counter, the environment's own (the hardware's VPD), the environment and console mode
    /// bytes, and (with `write_parameters`) the IPL parameter block, found through the
    /// hypervisor area.
    pub fn declare_ipl(&mut self, g: &mut dyn Storage, write_parameters: bool) -> Result<&IplDeclaration, PlacementError> {
        let lay = self.image.layout.clone();
        if let Some(counter) = self.decl.processor_counter {
            place(g, lay.processor_counter, &counter.to_be_bytes())?;
            self.ipl.processor_counter = Some(counter);
        }
        if self.decl.environment == MachineEnvironment::Hardware {
            self.declare_hardware_vpd(g, &lay)?;
        }
        let mode = self.decl.environment.byte();
        place(g, lay.environment_mode_byte, &[mode])?;
        self.ipl.environment_mode = Some(u64::from(mode));
        if self.decl.environment == MachineEnvironment::Hardware && !lay.area_offsets.is_empty() {
            self.declare_sp_areas(g, &lay)?;
        }
        if let Some(mode) = self.decl.console_mode {
            place(g, lay.console_mode_byte, &[mode as u8])?;
            self.ipl.console_mode = Some(mode & 0xFF);
        }
        if write_parameters && self.decl.ipl_parameters.is_some() {
            self.declare_ipl_parameters(g)?;
        }
        Ok(&self.ipl)
    }

    /// The hardware environment's service processor in an image whose SP areas its own mapper
    /// lays out (the image's slots null: V4R3's own mapper fills them itself only under the
    /// simulator environment): every null slot named with the E=R form of area + its offset,
    /// and the header entries the image leaves zero staged ([`SP_AREA_HEADER`]).
    fn declare_sp_areas(&mut self, g: &mut dyn Storage, lay: &Layout) -> Result<(), PlacementError> {
        let area = self.area(g)?;
        let (mut slots, mut header) = (0, 0);
        for (slot, k) in &lay.area_offsets {
            if read_u64(g, area + slot)? == 0 {
                place(g, area + slot, &(0x8000_0000_0000_0000u64 | (area + k)).to_be_bytes())?;
                slots += 1;
            }
        }
        for (i, v) in SP_AREA_HEADER.iter().enumerate() {
            let at = area + 8 * i as u64;
            if *v != 0 && read_u64(g, at)? == 0 {
                place(g, at, &v.to_be_bytes())?;
                header += 1;
            }
        }
        self.ipl.sp_areas_filled = Some((slots, header));
        Ok(())
    }

    /// The IPL parameter block's real address; refused when the chain is not there.
    pub fn ipl_parameters_block(&self, g: &dyn Storage) -> Result<u64, PlacementError> {
        let slot = self.image.layout.ipl_parameters_slot;
        match self.slot(g, slot)? {
            0 => refused(format!(
                "the IPL parameter block pointer (hypervisor area + {slot:#x}) is null - the chain moved, or the \
                 objects are not placed yet"
            )),
            parms => Ok(parms),
        }
    }

    /// Write the IPL parameter block (declared fields only).  Returns where it is.
    pub fn declare_ipl_parameters(&mut self, g: &mut dyn Storage) -> Result<u64, PlacementError> {
        let parms = self.ipl_parameters_block(g)?;
        self.ipl.parameters_at = Some(parms);
        let block = self.ipl_parameters()?;
        self.ipl.ipl_type = block.get(&0x16).map(|(_, v)| *v);
        self.ipl.keylock = block.get(&0x15).map(|(_, v)| *v);
        for (off, (size, value)) in &block {
            let bytes = value.to_be_bytes();
            let field = match size {
                1 | 2 | 4 | 8 => &bytes[8 - *size as usize..],
                other => return refused(format!("the IPL parameter at +{off:#x} is {other} bytes wide")),
            };
            place(g, parms + off, field)?;
        }
        Ok(parms)
    }

    /// Write the system unit's declared model and processor feature into its VPD area (the
    /// older layout: byte 0 clear).  `None` when neither is declared.
    pub fn declare_vpd(&self, g: &mut dyn Storage) -> Result<Option<VpdDeclaration>, PlacementError> {
        let lay = self.image.layout.clone();
        let (model, feature) = (self.decl.model.trim().to_string(), self.decl.feature.trim().to_string());
        if model.is_empty() && feature.is_empty() {
            return Ok(None);
        }
        let area = self.slot(g, lay.system_vpd_slot)?;
        if area == 0 {
            return refused(format!(
                "the system VPD pointer (hypervisor area + {:#x}) is null -- the chain moved, or the objects are \
                 not placed yet",
                lay.system_vpd_slot
            ));
        }
        if read(g, area, 1)?[0] != 0 {
            return refused(format!(
                "the system VPD at real {area:#x} already has byte 0 set (the NEW layout) -- the model/feature \
                 offsets are the OLD layout's; refusing to write"
            ));
        }
        for (off, value, what) in
            [(lay.vpd_model_field, &model, "topology.model"), (lay.vpd_feature_field, &feature, "topology.feature")]
        {
            if value.is_empty() {
                continue;
            }
            if value.chars().count() > 4 {
                return refused(format!("{what}='{value}': the field is 4 bytes"));
            }
            // right-justified, blank-padded: the console shows the last three model bytes
            place(g, area + off, &unit_field(value, what)?)?;
        }
        Ok(Some(VpdDeclaration { area, model, feature }))
    }

    // -- the service processor's records ------------------------------------------------------

    /// (service processor's copy, operator copy) reals of the system record; `None` for one the
    /// chain does not name yet.
    pub fn asset_records(&self, g: &dyn Storage) -> (Option<u64>, Option<u64>) {
        let slots = self.image.layout.asset_record_slots;
        match (self.slot(g, slots.0), self.slot(g, slots.1)) {
            (Ok(hw), Ok(op)) => (Some(hw).filter(|v| *v != 0), Some(op).filter(|v| *v != 0)),
            _ => (None, None),
        }
    }

    /// Before the first instruction: the store's records, written whole into the buffers the
    /// system reads them from -- the system record into the service processor's copy, the
    /// panel's copy into the operator copy, the system unit's VPD into its area.
    pub fn supply_nv(&self, g: &mut dyn Storage, records: &Records) -> Result<NvSupply, PlacementError> {
        let lay = self.image.layout.clone();
        let mut out = NvSupply::default();
        let (Some(hw), op) = self.asset_records(g) else {
            out.refused = Some("the record pointers are null".to_string());
            return Ok(out);
        };
        let has = |records: &Records, record: u32| records.get(&record).is_some_and(|r| !r.is_empty());
        let mut unit = if has(records, NV_UNIT) { self.slot(g, lay.system_vpd_slot)? } else { 0 };
        if unit != 0 && read(g, unit, 1)?[0] != 0 {
            // the newer layout: not the one the record was taken from
            unit = 0;
        }
        let unit_at = if unit != 0 { unit + lay.unit_record_offset } else { 0 };
        for (record, real, room) in [
            (NV_SYSTEM, hw, lay.system_record_length),
            (NV_PANEL, op.unwrap_or(0), lay.asset_record_length),
            (NV_UNIT, unit_at, lay.unit_record_length),
        ] {
            let Some(rec) = records.get(&record).filter(|r| !r.is_empty() && real != 0).cloned() else { continue };
            let n = rec.len().min(room as usize);
            place(g, real, &rec[..n])?;
            out.supplied.push((nv_name(record).unwrap_or("?"), real, n));
        }
        Ok(out)
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(IplDeclaration { parameters_at, ipl_type, keylock, environment_mode, console_mode, processor_counter } skip { processor_cache_vpd_at = None, processor_timing = None, hardware_io_vpd_at = None, io_vpd_naca_kept = None, sp_areas_filled = None });

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_formats::toml::{Table, Value};
    use solstice_media::profile;
    use std::collections::HashMap;

    /// Guest storage a test fills by hand: bytes by real address, zero where nothing was put.
    #[derive(Default)]
    struct Store {
        bytes: HashMap<u64, u8>,
        writes: Vec<(u64, usize, Option<u8>)>,
    }

    impl Store {
        fn put(&mut self, real: u64, data: &[u8]) {
            for (i, b) in data.iter().enumerate() {
                self.bytes.insert(real + i as u64, *b);
            }
        }

        /// A pointer as the image holds one: the real address with the high bit set.
        fn point(&mut self, at: u64, to: u64) {
            self.put(at, &(if to == 0 { 0 } else { to | 1 << 63 }).to_be_bytes());
        }

        fn get(&self, real: u64, n: usize) -> Vec<u8> {
            Storage::read_real(self, real, n).unwrap()
        }
    }

    impl Storage for Store {
        fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String> {
            Ok((0..n as u64).map(|i| *self.bytes.get(&(real + i)).unwrap_or(&0)).collect())
        }

        fn place(&mut self, real: u64, data: &[u8]) -> Result<(), String> {
            self.write(real, data, Some(4))
        }

        fn write(&mut self, real: u64, data: &[u8], source: Option<u8>) -> Result<(), String> {
            self.writes.push((real, data.len(), source));
            self.put(real, data);
            Ok(())
        }
    }

    fn layout() -> Layout {
        Layout::from_profile(profile::default()).unwrap()
    }

    fn placement(decl: Declaration) -> Placement {
        let image = Image {
            layout: layout(),
            vector_object: "80900702".to_string(),
            vector_base: 0,
            nucleus_object: "80900701".to_string(),
            nucleus_base: 0x20000,
            entry: 0,
            ..Image::default()
        };
        Placement::new(image, decl)
    }

    fn declaration() -> Declaration {
        Declaration {
            main_store_mb: 128,
            main_store_cards: Vec::new(),
            ipl_parameters: Some([(0x00, (1, 0x02)), (0x01, (1, 0x00)), (0x15, (1, 0x02)), (0x16, (1, 0x03)), (0x1A, (2, 0))].into_iter().collect()),
            ipl_type: None,
            keylock: None,
            load_source_bus: None,
            load_source_unit: None,
            load_source_device: None,
            environment: MachineEnvironment::Simulator,
            console_mode: None,
            processor_counter: None,
            model: String::new(),
            feature: String::new(),
            hardware_model: None,
            time_base_rate: None,
        }
    }

    const AREA: u64 = 0x10_0000;
    const PARMS: u64 = 0x10_0580;
    const VPD: u64 = 0x10_0500;

    /// Storage whose boot control block names a hypervisor area with its two slots filled.
    fn image(area: u64, parms: u64, vpd: u64) -> Store {
        let (mut s, lay) = (Store::default(), layout());
        s.point(lay.hypervisor_area_pointer, area);
        if area != 0 {
            s.point(area + lay.ipl_parameters_slot, parms);
            s.point(area + lay.system_vpd_slot, vpd);
        }
        s
    }

    fn objects() -> Vec<(String, u64, u64)> {
        vec![("80900702".to_string(), 0, 0x20000), ("80900701".to_string(), 0x20000, 0xFE_0000)]
    }

    fn area_of(s: &Store) -> Result<HypervisorArea, PlacementError> {
        hypervisor_area(&|real| read_u64(s, real), &objects(), &layout())
    }

    /// A medium of a vector (its load table at 0x8010, through the boot control block) and a
    /// nucleus object whose copy is `nucleus`.
    struct Medium {
        objs: Vec<solstice_media::medium::Obj>,
        data: Vec<std::rc::Rc<Vec<u8>>>,
    }

    impl Medium {
        fn new(nucleus: Vec<u8>) -> Medium {
            let mut v = vec![0u8; 0x10000];
            let ptr = layout().load_table_pointer as usize;
            v[ptr..ptr + 8].copy_from_slice(&((1u64 << 63) | 0x8010).to_be_bytes());
            for (i, (oid, size, real)) in [(0x8090_0702u32, 0x10000u32, 0u64), (0x8F90_0701, 0x2000, 0x20000)].iter().enumerate() {
                let e = 0x8010 + 16 * i;
                v[e..e + 4].copy_from_slice(&oid.to_be_bytes());
                v[e + 4..e + 8].copy_from_slice(&size.to_be_bytes());
                v[e + 8..e + 16].copy_from_slice(&real.to_be_bytes());
            }
            let objs = vec![
                solstice_media::medium::Obj::new("80900702", 0, 0x10000, 0x9A00_1000, false),
                solstice_media::medium::Obj::new("80900701", 0, nucleus.len() as u64, 0x9102_0000, false),
            ];
            Medium { objs, data: vec![std::rc::Rc::new(v), std::rc::Rc::new(nucleus)] }
        }
    }

    impl ObjectDirectory for Medium {
        fn objects(&self) -> &[solstice_media::medium::Obj] {
            &self.objs
        }

        fn read(&self, o: &solstice_media::medium::Obj) -> Result<std::rc::Rc<Vec<u8>>, MediumError> {
            Ok(self.data[usize::from(o.obj_id == "80900701")].clone())
        }

        fn cache_dir(&self) -> Option<&std::path::Path> {
            None
        }

        fn describe(&self) -> String {
            "a medium".to_string()
        }
    }

    #[test]
    fn the_load_table_is_followed_from_the_boot_control_block_and_a_zero_tail_is_cut() {
        let mut p = placement(declaration());
        let mut s = Store::default();
        let placed = p.place_objects(&mut s, &Medium::new([vec![0x5A; 0x2000], vec![0; 0x2000]].concat())).unwrap().to_vec();
        assert_eq!(placed[0], ("80900702".to_string(), 0, 0x10000, "vector page".to_string()));
        assert_eq!(placed[1], ("80900701".to_string(), 0x20000, 0x2000, "80900701 (its copy 0x4000 bytes, the tail past 0x2000 zeros)".to_string()));
        assert_eq!(s.get(0x21FFF, 2), [0x5A, 0]);
        assert_eq!(s.writes.last().unwrap(), &(0x20000, 0x2000, Some(4)));
        let placed = p.place_objects(&mut Store::default(), &Medium::new(vec![0x5A; 0x2000])).unwrap().to_vec();
        assert_eq!(placed[1].3, "80900701");
    }

    #[test]
    fn a_copy_that_does_not_fit_its_entry_is_not_placeable() {
        let refused = |nucleus: Vec<u8>| match placement(declaration()).place_objects(&mut Store::default(), &Medium::new(nucleus)) {
            Err(PlacementError::NotPlaceable(why)) => why,
            other => panic!("{other:?}"),
        };
        assert!(refused([vec![0x5A; 0x2000], vec![1; 0x10]].concat()).contains("the excess is not zeros - refusing to truncate"));
        assert!(refused(vec![0x5A; 0x1000]).contains("its copy is only 0x1000 - refusing to place it"));
    }

    #[test]
    fn a_whole_image_names_its_blocks_inside_the_object_that_holds_the_area() {
        let got = area_of(&image(AREA, PARMS, VPD)).unwrap();
        assert_eq!((got.area, got.parameters, got.vpd, got.holder.as_str()), (AREA, PARMS, VPD, "80900701"));
        assert_eq!((got.base, got.end), (0x20000, 0x100_0000));
    }

    #[test]
    fn a_chain_that_leaves_its_object_is_not_one_image() {
        let not_one = |s: Store| match area_of(&s) {
            Err(PlacementError::NotOneImage(message)) => message,
            other => panic!("{other:?}"),
        };
        let lay = layout();
        assert_eq!(
            not_one(image(0, 0, 0)),
            format!("the boot control block's hypervisor-area pointer (real {:#x}) is null", lay.hypervisor_area_pointer)
        );
        assert_eq!(
            not_one(image(0x200_0000, PARMS, VPD)),
            "the vector page names a hypervisor area at real 0x2000000, and no placed object holds it"
        );
        assert_eq!(
            not_one(image(AREA, PARMS, 0)),
            "the vector page names a hypervisor area at real 0x100000, in 80900701 (real 0x20000..0x1000000), and its \
             system VPD pointer holds 0x0, outside that object"
        );
        assert_eq!(
            not_one(image(AREA, 0x1000, 0)),
            "the vector page names a hypervisor area at real 0x100000, in 80900701 (real 0x20000..0x1000000), and its \
             IPL parameter block pointer holds 0x1000 and its system VPD pointer holds 0x0, outside that object"
        );
    }

    #[test]
    fn the_hardware_environments_block_presents_its_ipl_source_by_the_ipl_type() {
        // +0x1d 0x80 with +0x1a 0x08 -> source 1, with 0x01 -> 4; the reason 0 (main store not
        // preserved)
        assert_eq!(FormatZeroIplSource::for_ipl(0), FormatZeroIplSource::One);
        assert_eq!(FormatZeroIplSource::for_ipl(1), FormatZeroIplSource::One);
        assert_eq!(FormatZeroIplSource::for_ipl(3), FormatZeroIplSource::Four);
        for (ipl, f, sel) in [(0u64, 0x80u64, 0x0800u64), (3, 0x80, 0x0100)] {
            let mut d = declaration();
            d.ipl_type = Some(ipl);
            d.environment = MachineEnvironment::Hardware;
            let b = placement(d).ipl_parameters().unwrap();
            assert_eq!((b[&0x1D], b[&0x1A], b[&0x2A]), ((1, f), (2, sel), (1, 0)));
        }
        // under the simulator environment the base block's own source halfword stands and
        // +0x1d/+0x2a are not written
        let mut d = declaration();
        d.ipl_type = Some(3);
        let b = placement(d).ipl_parameters().unwrap();
        assert_eq!((b[&0x1A], b.contains_key(&0x1D), b.contains_key(&0x2A)), ((2, 0), false, false));
        // the hardware's names its source by the IPL's type: a block without one is refused
        let mut d = declaration();
        d.environment = MachineEnvironment::Hardware;
        assert!(placement(d).ipl_parameters().unwrap_err().message().contains("by the IPL's type"));
    }

    #[test]
    fn the_hardware_environment_places_the_declared_models_vector_object_and_refuses_a_model_it_has_none_for() {
        let prof = profile::default();
        let simulator = Image::for_machine(prof, MachineEnvironment::Simulator, "150").unwrap();
        assert_eq!((simulator.vector_object.as_str(), simulator.entry, simulator.cold_start), ("80900702", 0, ColdStart::VectorCode));
        assert_eq!(simulator, Image::from_profile(prof).unwrap());
        let hardware = Image::for_machine(prof, MachineEnvironment::Hardware, "150").unwrap();
        assert_eq!((hardware.vector_object.as_str(), hardware.entry, hardware.cold_start), ("81900703", 0x100, ColdStart::Machine));
        for model in ["170", ""] {
            let e = Image::for_machine(prof, MachineEnvironment::Hardware, model).unwrap_err().0;
            assert_eq!(
                e,
                format!(
                    "the hardware environment places the vector object of the declared model, and the image profile names none \
                     for model {model:?} -- it knows \"150\""
                )
            );
        }
        // the byte each environment is, and its one spelling
        assert_eq!((MachineEnvironment::Simulator.byte(), MachineEnvironment::Hardware.byte()), (0, 1));
        assert_eq!("hardware".parse::<MachineEnvironment>(), Ok(MachineEnvironment::Hardware));
        assert!("1".parse::<MachineEnvironment>().is_err());
    }

    #[test]
    fn a_declared_hardware_model_names_the_vector_object_and_the_vpd_keeps_the_model() {
        let prof = profile::default();
        let mut d = declaration();
        d.model = " 820 ".into();
        d.feature = "2395".into();
        // none declared: the model's own system unit, which the profile does not name
        assert_eq!((d.hardware(), d.system_unit().as_str()), ("820", "model \"820\""));
        assert!(Image::for_machine(prof, MachineEnvironment::Hardware, d.hardware()).is_err());
        // the 150's system unit under the 820's VPD
        d.hardware_model = Some("150".into());
        assert_eq!((d.hardware(), d.system_unit().as_str()), ("150", "model \"150\" (VPD model \"820\")"));
        let hardware = Image::for_machine(prof, MachineEnvironment::Hardware, d.hardware()).unwrap();
        assert_eq!((hardware.vector_object.as_str(), hardware.entry), ("81900703", 0x100));
        // the simulator environment places the simulator's vector object whatever the model
        let simulator = Image::for_machine(prof, MachineEnvironment::Simulator, d.hardware()).unwrap();
        assert_eq!(simulator, Image::from_profile(prof).unwrap());
        // a model the profile names no vector object for is refused, naming the key that chose it
        let mut unknown = declaration();
        unknown.environment = MachineEnvironment::Hardware;
        unknown.model = "820".into();
        let e = Image::for_declaration(prof, &unknown).unwrap_err().0;
        assert!(e.starts_with("[machine] model = \"820\": the hardware environment places"), "{e}");
        unknown.hardware_model = Some("999".into());
        let e = Image::for_declaration(prof, &unknown).unwrap_err().0;
        assert!(e.starts_with("[machine] hardware_model = \"999\": the hardware environment places"), "{e}");
        unknown.hardware_model = Some("150".into());
        assert_eq!(Image::for_declaration(prof, &unknown).unwrap().vector_object, "81900703");
        // a role table the hardware environment cannot place from is refused by its own table, not the key
        let mut bare = prof.clone();
        bare.image.insert("hardware", Value::Table(Table::new()));
        let e = Image::for_declaration(&bare, &unknown).unwrap_err().0;
        assert!(e.contains("vector_objects") && !e.contains("[machine]"), "{e}");
        let mut broken = prof.clone();
        broken.image.insert("vector_base", Value::String("none".into()));
        for environment in [MachineEnvironment::Simulator, MachineEnvironment::Hardware] {
            unknown.environment = environment;
            let e = Image::for_declaration(&broken, &unknown).unwrap_err().0;
            assert!(e.contains("vector_base") && !e.contains("[machine]"), "{e}");
        }
        // the same model declared twice is the model's own system unit
        unknown.model = "150".into();
        assert_eq!(unknown.system_unit(), "model \"150\"");
        let mut s = image(AREA, PARMS, VPD);
        let vpd = placement(d.clone()).declare_vpd(&mut s).unwrap().unwrap();
        assert_eq!((vpd.model.as_str(), vpd.feature.as_str()), ("820", "2395"));
        assert_eq!(s.get(VPD + 0x31, 8), ebcdic::cp037_encode(" 8202395").unwrap());
        // an 810's VPD over the same system unit
        let (mut d, mut s) = (d, image(AREA, PARMS, VPD));
        d.model = "810".into();
        d.feature = "2466".into();
        assert_eq!(Image::for_declaration(prof, &Declaration { environment: MachineEnvironment::Hardware, ..d.clone() }).unwrap().vector_object, "81900703");
        let vpd = placement(d).declare_vpd(&mut s).unwrap().unwrap();
        assert_eq!((vpd.model.as_str(), vpd.feature.as_str()), ("810", "2466"));
        assert_eq!(s.get(VPD + 0x31, 8), ebcdic::cp037_encode(" 8102466").unwrap());
    }

    /// The cache description the hardware environment leaves, placed through the declaration's
    /// own image: (the image's instruction block and data line, whose they are, the words for
    /// both caches written).
    fn presented(prof: &Profile, d: &Declaration) -> (u32, u32, Option<String>, Vec<u8>) {
        const AREAS: u64 = 0x20_0000;
        const BLOB: u64 = 0x30_0000;
        let lay = layout();
        let mut s = image(AREA, PARMS, VPD);
        s.point(lay.processor_area_pointer, AREAS);
        s.point(lay.io_vpd_pointer, BLOB);
        let mut p = Placement::new(Image::for_declaration(prof, d).unwrap(), d.clone());
        p.declare_ipl(&mut s, false).unwrap();
        let at = p.ipl.processor_cache_vpd_at.unwrap_or(AREAS + lay.processor_cache_vpd);
        let c = p.image.processor_cache;
        (c.instruction_block, c.data_line, p.image.cache_model.clone(), s.get(at, 16))
    }

    #[test]
    fn the_hardware_environment_presents_the_vpd_models_cache_lines() {
        let prof = profile::default();
        let mut d = declaration();
        d.environment = MachineEnvironment::Hardware;
        d.ipl_type = Some(3);
        d.load_source_bus = Some(0);
        d.model = "150".into();
        // the 150's own: the modelled processor's description, word for word
        let words = |block: u32, line: u32| [&[0, 0, 0, 4][..], &block.to_be_bytes(), &[0, 0, 0, 4], &line.to_be_bytes()].concat();
        assert_eq!(presented(prof, &d), (64, 32, Some("150".into()), words(64, 32)));
        assert_eq!(Image::for_declaration(prof, &d).unwrap().processor_cache, ProcessorCacheVpd::MODELLED);
        // an 820's VPD over the 150's system unit: the 820's lines, whichever key named the system unit
        d.model = " 820 ".into();
        d.hardware_model = Some("150".into());
        assert_eq!(presented(prof, &d), (128, 128, Some("820".into()), words(128, 128)));
        let image = Image::for_declaration(prof, &d).unwrap();
        assert_eq!(image.processor_cache, ProcessorCacheVpd { instruction_block: 128, data_line: 128, ..ProcessorCacheVpd::MODELLED });
        assert_eq!(Image::for_machine(prof, MachineEnvironment::Hardware, "150").unwrap().processor_cache, ProcessorCacheVpd::MODELLED);
        // an 810's: its processor's 128-byte lines too
        d.model = "810".into();
        d.feature = "2466".into();
        assert_eq!(presented(prof, &d), (128, 128, Some("810".into()), words(128, 128)));
        // a VPD model the machine does not know: its system unit's
        d.model = "170".into();
        assert_eq!(presented(prof, &d), (64, 32, Some("150".into()), words(64, 32)));
        // the simulator environment: the modelled processor's, whatever the model, and nothing written
        let mut sim = declaration();
        sim.model = "820".into();
        assert_eq!(presented(prof, &sim), (64, 32, None, vec![0; 16]));
        assert_eq!(Image::for_declaration(prof, &sim).unwrap().processor_cache, ProcessorCacheVpd::MODELLED);
    }

    #[test]
    fn a_vpd_model_over_a_system_unit_the_machine_does_not_know_is_refused() {
        // a role table naming a vector object for a system unit the machine does not know
        let mut prof = profile::default().clone();
        let mut hw = prof.image.table("hardware").unwrap().clone();
        let mut vectors = hw.get("vector_objects").unwrap().as_table().unwrap().clone();
        vectors.insert("170", Value::String("81900703".into()));
        hw.insert("vector_objects", Value::Table(vectors));
        prof.image.insert("hardware", Value::Table(hw));
        let mut d = declaration();
        d.environment = MachineEnvironment::Hardware;
        d.model = "270".into();
        d.hardware_model = Some("170".into());
        let e = Image::for_declaration(&prof, &d).unwrap_err().0;
        assert_eq!(
            e,
            "[machine] model = \"270\": the hardware environment presents the cache lines of the declared model, else of its \
             system unit's, and the machine knows neither model \"270\" nor model \"170\" -- it knows \"150\", \"810\", \"820\""
        );
        let e = Image::for_machine(&prof, MachineEnvironment::Hardware, "170").unwrap_err().0;
        assert!(e.ends_with("knows neither model \"170\" nor model \"170\" -- it knows \"150\", \"810\", \"820\""), "{e}");
        // ... and a VPD model it knows still presents its lines
        d.model = "820".into();
        assert_eq!(Image::for_declaration(&prof, &d).unwrap().cache_model.as_deref(), Some("820"));
        // the simulator environment reads no model
        d.environment = MachineEnvironment::Simulator;
        d.hardware_model = None;
        d.model = "270".into();
        assert_eq!(Image::for_declaration(&prof, &d).unwrap().processor_cache, ProcessorCacheVpd::MODELLED);
    }

    #[test]
    fn the_hardware_environment_leaves_the_processors_cache_description_and_the_io_vpd() {
        const AREAS: u64 = 0x20_0000;
        const BLOB: u64 = 0x30_0000;
        let lay = layout();
        let mut s = image(AREA, PARMS, VPD);
        s.point(lay.processor_area_pointer, AREAS);
        s.point(lay.io_vpd_pointer, BLOB);
        let mut d = declaration();
        d.environment = MachineEnvironment::Hardware;
        d.ipl_type = Some(3);
        d.load_source_bus = Some(0);
        let mut p = placement(d);
        p.declare_ipl(&mut s, false).unwrap();
        assert_eq!(s.get(lay.environment_mode_byte, 1), vec![1]);
        assert_eq!(p.ipl.processor_cache_vpd_at, Some(AREAS + lay.processor_cache_vpd));
        assert_eq!(s.get(AREAS + lay.processor_cache_vpd, 16), [0, 0, 0, 4, 0, 0, 0, 0x40, 0, 0, 0, 4, 0, 0, 0, 0x20]);
        assert_eq!(p.ipl.hardware_io_vpd_at, Some(BLOB));
        assert_eq!((s.get(BLOB, 4), s.get(BLOB + 0x60, 1), s.get(BLOB + 0x70, 6)), (vec![0, 0, 0, 1], vec![1], [&HardwareIoVpd::COPPER_TAG.to_be_bytes()[..], &[0, 0]].concat()));
        assert_eq!(s.get(lay.io_vpd_naca_pointer, 8), (BLOB | 1 << 63).to_be_bytes());
        // no time base declared: no timing either
        assert_eq!(p.ipl.processor_timing, None);
        assert_eq!(s.get(AREAS + lay.processor_cycle_time, 8), [0; 8]);
        // the simulator environment writes neither
        let mut s = image(AREA, PARMS, VPD);
        s.point(lay.processor_area_pointer, AREAS);
        let mut p = placement(declaration());
        p.declare_ipl(&mut s, false).unwrap();
        assert_eq!((s.get(lay.environment_mode_byte, 1), p.ipl.processor_cache_vpd_at, p.ipl.hardware_io_vpd_at), (vec![0], None, None));
    }

    #[test]
    fn the_hardware_environment_leaves_the_processors_cycle_time_and_time_base_period() {
        const AREAS: u64 = 0x20_0000;
        const BLOB: u64 = 0x30_0000;
        let lay = layout();
        let hardware = |rate: Option<u64>| {
            let mut s = image(AREA, PARMS, VPD);
            s.point(lay.processor_area_pointer, AREAS);
            s.point(lay.io_vpd_pointer, BLOB);
            let mut d = declaration();
            d.environment = MachineEnvironment::Hardware;
            d.load_source_bus = Some(0);
            d.time_base_rate = rate;
            let mut p = placement(d);
            let r = p.declare_ipl(&mut s, false).map(|ipl| ipl.processor_timing);
            (r, s.get(AREAS + lay.processor_cycle_time, 4), s.get(AREAS + lay.processor_time_base_period, 4))
        };
        // 51.2 MHz: 80 time-of-day units a tick, 320 a cycle
        let t = ProcessorTiming { cycle_time: 0x1400_0000, time_base_period: 0x0500_0000 };
        assert_eq!(hardware(Some(51_200_000)), (Ok(Some((AREAS, t))), vec![0x14, 0, 0, 0], vec![0x05, 0, 0, 0]));
        let e = hardware(Some(1)).0.unwrap_err().to_string();
        assert!(e.contains("a time base of 1 ticks a second has no period the processor area holds"), "{e}");
        // the simulator environment leaves them to the image's own code
        let mut s = image(AREA, PARMS, VPD);
        s.point(lay.processor_area_pointer, AREAS);
        let mut p = placement(Declaration { time_base_rate: Some(51_200_000), ..declaration() });
        p.declare_ipl(&mut s, false).unwrap();
        assert_eq!((p.ipl.processor_timing, s.get(AREAS + lay.processor_cycle_time, 8)), (None, vec![0; 8]));
    }

    #[test]
    fn a_time_bases_timing_is_its_period_in_time_of_day_units_and_four_periods_a_cycle() {
        assert_eq!(ProcessorTiming::of_rate(51_200_000), Some(ProcessorTiming { cycle_time: 0x1400_0000, time_base_period: 0x0500_0000 }));
        assert_eq!(ProcessorTiming::of_rate(81_920_000), Some(ProcessorTiming { cycle_time: 0x0C80_0000, time_base_period: 0x0320_0000 }));
        // 6.5 ns, rounded to the nearest unit
        assert_eq!(ProcessorTiming::of_rate(153_846_154).map(|t| t.time_base_period), Some(0x01a9_fbe7));
        // too slow for a cycle time in 32 bits, too slow for a period, no time base
        assert_eq!(ProcessorTiming::of_rate(4_000_000), None);
        assert_eq!(ProcessorTiming::of_rate(1), None);
        assert_eq!(ProcessorTiming::of_rate(0), None);
    }

    #[test]
    fn the_ipl_parameters_carry_the_type_the_keylock_and_the_load_sources_address() {
        let block = |f: &dyn Fn(&mut Declaration)| {
            let mut d = declaration();
            f(&mut d);
            placement(d).ipl_parameters()
        };
        let b = block(&|d| {
            d.ipl_type = Some(1);
            d.keylock = Some(4);
            d.load_source_bus = Some(0);
            d.load_source_unit = Some(1);
        })
        .unwrap();
        assert_eq!((b[&0x01], b[&0x16], b[&0x15]), ((1, 0x00), (1, 1), (1, 4)));
        assert_eq!((b[&0x02], b[&0x03]), ((1, 0x00), (1, 0x10)));
        assert!(!b.contains_key(&0x0E));
        // the bus is the low nibble of byte 2 and the unit the high nibble of byte 3; the other
        // nibble is the block's own
        for bus in [0i64, 1, 2, 15] {
            let b = block(&|d| {
                d.ipl_parameters = Some([(0x02, (1, 0xA0))].into_iter().collect());
                d.load_source_bus = Some(bus);
            })
            .unwrap();
            assert_eq!(b[&0x02], (1, 0xA0 | bus as u64));
        }
        let b = block(&|d| {
            d.ipl_parameters = Some([(0x03, (1, 0x0A))].into_iter().collect());
            d.load_source_bus = Some(0);
            d.load_source_unit = Some(1);
        })
        .unwrap();
        assert_eq!((b[&0x02], b[&0x03]), ((1, 0x00), (1, 0x1A)));
        assert_eq!(block(&|d| d.load_source_unit = Some(3)).unwrap()[&0x03], (1, 0x30));
        // the device's address is the halfword at +0x06, on every IPL type
        assert_eq!(block(&|d| d.load_source_device = Some(0x0101)).unwrap()[&0x06], (2, 0x0101));
        assert!(!block(&|_| {}).unwrap().contains_key(&0x06));
        assert_eq!(
            block(&|d| d.load_source_bus = Some(16)).unwrap_err().message(),
            "the load-source bus 16 does not fit its nibble of the IPL parameters (0..15)"
        );
        assert_eq!(
            block(&|d| d.load_source_unit = Some(-1)).unwrap_err().message(),
            "the load-source unit -1 does not fit its nibble of the IPL parameters (0..15)"
        );
        assert_eq!(ipl_parameters().get(&0x16), Some(&(1, 3)));
        assert_eq!(ipl_type_name(0x13), "D");
    }

    #[test]
    fn the_ipl_declaration_is_written_where_the_placed_image_names_it() {
        let mut s = image(AREA, PARMS, VPD);
        let mut d = declaration();
        d.ipl_type = Some(3);
        d.keylock = Some(2);
        d.load_source_bus = Some(0);
        d.load_source_unit = Some(1);
        d.console_mode = Some(1);
        d.processor_counter = Some(-1);
        d.model = "150".into();
        d.feature = "2270".into();
        let mut p = placement(d);
        let lay = layout();
        p.declare_ipl(&mut s, true).unwrap();
        assert_eq!(s.get(lay.processor_counter, 8), [0xff; 8]);
        assert_eq!((s.get(lay.environment_mode_byte, 1), s.get(lay.console_mode_byte, 1)), (vec![0], vec![1]));
        assert_eq!(p.ipl.parameters_at, Some(PARMS));
        assert_eq!((p.ipl.ipl_type, p.ipl.keylock, p.ipl.processor_counter), (Some(3), Some(2), Some(-1)));
        assert_eq!(s.get(PARMS, 4), [0x02, 0x00, 0x00, 0x10]);
        assert_eq!((s.get(PARMS + 0x15, 2), s.get(PARMS + 0x1A, 2)), (vec![0x02, 0x03], vec![0, 0]));
        // every write was the placer's
        assert!(s.writes.iter().all(|(_, _, source)| *source == Some(4)));

        let vpd = p.declare_vpd(&mut s).unwrap().unwrap();
        assert_eq!((vpd.area, vpd.model.as_str(), vpd.feature.as_str()), (VPD, "150", "2270"));
        assert_eq!(s.get(VPD + 0x31, 8), ebcdic::cp037_encode(" 1502270").unwrap());
        // the newer layout of the area (byte 0 set) is not written
        s.put(VPD, &[1]);
        assert!(p.declare_vpd(&mut s).unwrap_err().message().contains("already has byte 0 set"));
        // nothing declared, nothing written; a null chain is refused
        let blank = placement(declaration());
        assert_eq!(blank.declare_vpd(&mut s), Ok(None));
        assert!(blank.ipl_parameters_block(&image(AREA, 0, VPD)).unwrap_err().message().contains("is null"));
    }

    /// Storage with a memory-configuration area at `area` whose card pointers name records.
    fn configured(area: u64, shipped_mb: u32, records: &[u64]) -> Store {
        let (mut s, lay) = (Store::default(), layout());
        s.point(lay.configuration_pointer, area);
        s.put(area + lay.main_store_field, &shipped_mb.to_be_bytes());
        for (i, rec) in records.iter().enumerate() {
            s.point(area + lay.card_pointers + 8 * i as u64, *rec);
        }
        s
    }

    #[test]
    fn main_store_is_declared_into_the_image_as_a_size_and_as_cards() {
        let lay = layout();
        let area = 0x5000;
        let records = [area + 0x100, area + 0x100 + lay.card_record_length];
        let mut s = configured(area, 64, &records);
        let mut d = declaration();
        d.main_store_cards = vec![64, 64];
        let p = placement(d);
        assert_eq!(p.declare_main_store_size(&mut s), Ok((area + lay.main_store_field, 64, 128)));
        assert_eq!(p.declare_main_store_size(&mut s), Ok((area + lay.main_store_field, 128, 128)));
        assert_eq!(p.declare_main_store_cards(&mut s), Ok(vec![(0, records[0], 64), (1, records[1], 64)]));
        assert_eq!(s.get(records[1] + lay.card_size_field, 4), 64u32.to_be_bytes());
        assert_eq!((s.get(area + lay.card_present_byte, 1), s.get(area + lay.card_functional_byte, 1)), (vec![0xC0], vec![0xC0]));

        let refused = |cards: Vec<u64>, s: &mut Store| {
            let mut d = declaration();
            d.main_store_cards = cards;
            let before = s.writes.len();
            let e = placement(d).declare_main_store_cards(s).unwrap_err().message().to_string();
            assert_eq!(s.writes.len(), before, "a refusal leaves the image as placed");
            e
        };
        assert_eq!(refused(vec![], &mut s), "no main-store card declared: main store is presented as cards");
        assert_eq!(refused(vec![64, 32], &mut s), "the main-store cards add up to 96 MB, main store is 128 MB");
        assert!(refused(vec![8; 16], &mut s).starts_with("16 main-store cards declared: the memory configuration holds "));
        let mut stray = configured(area, 64, &[area + 0x100, 0x9_0000]);
        assert!(refused(vec![64, 64], &mut stray).starts_with("main-store card 1: the image's record pointer holds 0x90000, not a record inside"));
        let unplaced = Store::default();
        assert!(placement(declaration()).main_store_field(&unplaced).unwrap_err().message().contains("not an address in main store"));
        assert_eq!(unit_field(" 150 ", "model").unwrap().to_vec(), ebcdic::cp037_encode(" 150").unwrap());
        assert_eq!(unit_field("12345", "model").unwrap_err().message(), "model '12345': the field is 4 characters");
    }

    /// A store that drops the writes at the reals `dropped`: what a card that does not read
    /// back looks like.
    struct Lossy {
        store: Store,
        dropped: Vec<u64>,
    }

    impl Storage for Lossy {
        fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String> {
            self.store.read_real(real, n)
        }

        fn place(&mut self, real: u64, data: &[u8]) -> Result<(), String> {
            self.write(real, data, Some(4))
        }

        fn write(&mut self, real: u64, data: &[u8], source: Option<u8>) -> Result<(), String> {
            if self.dropped.contains(&real) {
                return Ok(());
            }
            self.store.write(real, data, source)
        }
    }

    /// The memory configuration as the image ships it: eight zeroed card records, each named by
    /// its pointer, and no card present.
    fn shipped(area: u64) -> (Store, Vec<u64>) {
        let lay = layout();
        let records: Vec<u64> = (0..lay.card_slots).map(|i| area + 0x88 + lay.card_record_length * i).collect();
        (configured(area, 128, &records), records)
    }

    fn cards(mb: u64, cards: &[u64]) -> Placement {
        let mut d = declaration();
        d.main_store_mb = mb;
        d.main_store_cards = cards.to_vec();
        placement(d)
    }

    #[test]
    fn two_cards_are_present_functional_and_sized_in_their_records_and_eight_fill_the_configuration() {
        let (lay, area) = (layout(), 0x12_4880);
        let (mut s, records) = shipped(area);
        assert_eq!(cards(128, &[64, 64]).declare_main_store_cards(&mut s), Ok(vec![(0, records[0], 64), (1, records[1], 64)]));
        assert_eq!((s.get(area + lay.card_present_byte, 1), s.get(area + lay.card_functional_byte, 1)), (vec![0xC0], vec![0xC0]));
        for rec in &records[..2] {
            let r = s.get(*rec, lay.card_record_length as usize);
            assert_eq!(r[lay.card_size_field as usize..lay.card_size_field as usize + 4], 64u32.to_be_bytes());
            assert_eq!(r[lay.card_status_byte as usize], 0, "operational");
            assert_eq!(r[..0x20], [0; 0x20], "no type, model, part or serial");
        }
        assert_eq!(s.get(records[2], lay.card_record_length as usize), vec![0; lay.card_record_length as usize]);
        let (mut s, records) = shipped(area);
        cards(512, &[64; 8]).declare_main_store_cards(&mut s).unwrap();
        assert_eq!((s.get(area + lay.card_present_byte, 1), s.get(area + lay.card_functional_byte, 1)), (vec![0xFF], vec![0xFF]));
        assert!(records.iter().all(|r| s.get(r + lay.card_size_field, 4) == 64u32.to_be_bytes()));
    }

    #[test]
    fn a_null_record_pointer_or_a_later_cards_bad_one_is_refused_before_any_card_is_written() {
        let (lay, area) = (layout(), 0x12_4880);
        let mut null = configured(area, 128, &[0, 0]);
        let e = cards(128, &[64, 64]).declare_main_store_cards(&mut null).unwrap_err().message().to_string();
        assert!(e.starts_with("main-store card 0: the image's record pointer holds 0x0"), "{e}");
        assert!(null.writes.is_empty(), "the image as shipped");
        let (mut s, _) = shipped(area);
        s.point(area + lay.card_pointers + 8 * 7, 0);
        let e = cards(512, &[64; 8]).declare_main_store_cards(&mut s).unwrap_err().message().to_string();
        assert!(e.starts_with("main-store card 7: the image's record pointer holds 0x0"), "{e}");
        assert!(s.writes.is_empty(), "the first seven cards' records and the bits as shipped");
        let (mut s, _) = shipped(area);
        s.point(area + lay.card_pointers + 8, area + lay.card_area_copied - 0x40);
        let e = cards(128, &[64, 64]).declare_main_store_cards(&mut s).unwrap_err().message().to_string();
        assert!(e.contains(&format!("not a record inside the first {:#x} bytes", lay.card_area_copied)), "{e}");
    }

    #[test]
    fn a_card_field_that_does_not_read_back_is_refused() {
        let (lay, area) = (layout(), 0x12_4880);
        let refusal = |dropped: Vec<u64>, f: &dyn Fn(&mut Store)| {
            let (mut store, _) = shipped(area);
            f(&mut store);
            let mut s = Lossy { store, dropped };
            cards(128, &[64, 64]).declare_main_store_cards(&mut s).unwrap_err().message().to_string()
        };
        let (_, records) = shipped(area);
        let e = refusal(vec![records[0] + lay.card_size_field], &|_| ());
        assert!(e.starts_with("main-store cards: the card 0 size, wrote 00000040 at real ") && e.ends_with("read back 00000000"), "{e}");
        let e = refusal(vec![area + lay.card_present_byte], &|_| ());
        assert!(e.starts_with("main-store cards: the present bits, wrote c0 ") && e.ends_with("read back 00"), "{e}");
        let e = refusal(vec![area + lay.card_functional_byte], &|_| ());
        assert!(e.starts_with("main-store cards: the functional bits, wrote c0 ") && e.ends_with("read back 00"), "{e}");
        let status = records[1] + lay.card_status_byte;
        let e = refusal(vec![status], &|s| s.put(status, &[0xFF]));
        assert!(e.starts_with("main-store cards: the card 1 status, wrote 00 ") && e.ends_with("read back ff"), "{e}");
    }

    #[test]
    fn the_shipped_table_declares_the_attention_area() {
        let a = Image::from_profile(profile::default()).unwrap().attention.expect("[image.attention]");
        assert_eq!((a.area_pointer, a.request, a.command, a.terminate, a.terminate_mark), (0x4040, 0x200, 0x201, 0x280, 0x0101));
        assert_eq!(a.resume, vec![0x11]);
        assert_eq!(a.command_in_slot(), 1);
    }

    #[test]
    fn an_attention_command_outside_the_request_slot_is_refused() {
        let with_command = |command: i128| {
            let mut prof = profile::default().clone();
            let mut at = prof.image.table("attention").unwrap().clone();
            at.insert("command", Value::Integer(command));
            prof.image.insert("attention", Value::Table(at));
            Image::from_profile(&prof).map(|i| i.attention.map(|a| a.command_in_slot()))
        };
        assert_eq!(with_command(0x20B).unwrap(), Some(11), "the slot's last byte");
        for (command, shown) in [(0x20C, "0x20c"), (0x1FF, "0x1ff")] {
            assert_eq!(
                with_command(command).unwrap_err().0,
                format!("[image.attention] command = {shown} is not a byte of the request slot (request = 0x200, 12 bytes)")
            );
        }
    }
}
