//! A 9404 B10 whose 2507 MFIOP runs its own code (`[mfiop] code`): which code the card runs,
//! the card built over the machine's disks and tape, and the IPL exchange
//! ([`solstice_machine_impi::prestart`]) that leaves main storage for the engine.

use std::path::Path;

use solstice_environment::cisc::{CiscPlacement, DISK_CAT, DISK_NUCLEUS, DISK_NUCLEUS_REST, DISK_OVERLAY};
use solstice_machine_impi::handover::{ModelTable, BASE, MODEL_TABLE_AT};
use solstice_machine_impi::mfiop::DiskUnit;
use solstice_machine_impi::mfiop_2507::{Card2507, ImageStore};
use solstice_machine_impi::prestart::{prestart, Load, SystemProcessor};

use crate::config::{self, IplType, Keylock, MfiopCode, MfiopRom};
use crate::vm::Chassis;

/// The most of the card's time the IPL exchange may take: 5 minutes (the card's start-up
/// takes about a minute of it).
const PRESTART_LIMIT_NS: u64 = 300_000_000_000;

/// The user's files, when the B10's 2507 runs its own code: the control panel's firmware when
/// the panel runs on it (`[mfiop] panel = "image"`), and the card's ROM image when the card
/// starts from one (`[mfiop] rom = "image"`).  Neither is needed: the emulator stands in for
/// both.
pub struct Images {
    pub panel: Option<Vec<u8>>,
    pub rom: Option<Vec<u8>>,
}

/// Whose code the B10's 2507 runs: the user's files when its own, and the line the run's
/// banner carries for it; `None` on another model.  The card's own code is its program from
/// the machine's media, on the card's processor.  In the place of the card's ROM is the
/// emulator's stand-in ([`solstice_mfiop_2507::rom_standin`]), or with `[mfiop] rom = "image"`
/// the user's ROM image; its control panel is the emulator's stand-in
/// ([`solstice_mfiop_2507::panel_standin`]), or with `[mfiop] panel = "image"` the panel's
/// processor on the user's firmware.  An image declared and not in the machine's storage is
/// refused; undeclared, the card runs its own code when the panel's firmware is in the
/// machine's storage.
pub fn code(chassis: &Chassis) -> Result<Option<(Option<Images>, String)>, String> {
    if config::CiscModel::of(&chassis.config.machine.model) != Some(config::CiscModel::B10) {
        return Ok(None);
    }
    let machine = &chassis.session.machine;
    let read = |p: &Path| match std::fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    };
    let panel_path = crate::assets::panel_rom(machine);
    let firmware = read(&panel_path)?;
    let section = chassis.config.mfiop.unwrap_or_default();
    let (own, why) = match chassis.config.mfiop.map(|m| m.code) {
        Some(MfiopCode::StandIn) => return Ok(Some((None, "MFIOP| the 2507 MFIOP: the stand-ins answer for it ([mfiop] code = \"stand-in\")".to_string()))),
        Some(MfiopCode::Own) => (true, "[mfiop] code = \"own\""),
        None => (firmware.is_some(), "undeclared, and the panel's firmware is in the machine's storage"),
    };
    if !own {
        return Ok(Some((None, format!("MFIOP| the 2507 MFIOP: the stand-ins answer for it ([mfiop] code undeclared; code = \"own\" runs the card's own program, and so does {} in the machine's storage)", panel_path.display()))));
    }
    let (rom, on) = match section.rom {
        MfiopRom::StandIn => (None, "on the emulator's stand-in for the card's ROM".to_string()),
        MfiopRom::Image => {
            let rom_path = crate::assets::mfiop_rom(machine);
            let Some(rom) = read(&rom_path)? else {
                return Err(format!(
                    "[mfiop] rom = \"image\": {} not in the machine's storage: `{} init DIR --mfiop-rom FILE --force` copies the user's image there, or leave rom undeclared for the emulator's stand-in",
                    rom_path.display(),
                    config::PROGRAM
                ));
            };
            let on = format!("on the user's ROM image {} ({} bytes; [mfiop] rom = \"image\")", rom_path.display(), rom.len());
            (Some(rom), on)
        }
    };
    let (panel, with) = match section.panel {
        config::MfiopPanel::StandIn => (None, "its control panel the emulator's stand-in".to_string()),
        config::MfiopPanel::Image => {
            let Some(firmware) = firmware else {
                return Err(format!(
                    "[mfiop] panel = \"image\": {} not in the machine's storage: `{} init DIR --panel-rom FILE --force` copies the user's image there, or leave panel undeclared for the emulator's stand-in",
                    panel_path.display(),
                    config::PROGRAM
                ));
            };
            let with = format!("its control panel on the user's firmware {} ({} bytes; [mfiop] panel = \"image\")", panel_path.display(), firmware.len());
            (Some(firmware), with)
        }
    };
    let line = format!("MFIOP| the 2507 MFIOP runs its own program from the machine's media ({why}), {on}; {with}; [mfiop] rate = {} (card seconds per second of the machine's)", rate(chassis));
    Ok(Some((Some(Images { panel, rom }), line)))
}

/// `[mfiop] rate`: the card's seconds per second of the machine's time.
pub fn rate(chassis: &Chassis) -> u32 {
    chassis.config.mfiop.map_or(config::MFIOP_RATE, |m| m.rate)
}

/// `[mfiop] line_speed`: the 6152 line's bits a second.
pub fn line_speed(chassis: &Chassis) -> u32 {
    chassis.config.mfiop.map_or(config::MFIOP_LINE_SPEED, |m| m.line_speed)
}

/// `[mfiop] line`: the 6152 line's far end, if it has one.
pub fn line(chassis: &Chassis) -> Option<config::LineEnd> {
    chassis.config.mfiop.and_then(|m| m.line)
}

/// The card's 6152 Comm Adaptor fitted, its line at `bits_per_second` and its far end `far`
/// (its UDP address taken now, or Meridian's end of the line, `meridian`); the banner's line
/// for it.
pub fn fit_line(card: &mut Card2507, bits_per_second: u32, far: Option<config::LineEnd>, meridian: Option<Box<dyn solstice_host::net::pseudowire::Line>>) -> Result<String, String> {
    card.fit_line_adapter(bits_per_second);
    let end = match far {
        None => "nothing at the line's far end".to_string(),
        Some(config::LineEnd::Meridian) => {
            card.connect_line(meridian.ok_or("[mfiop] line = \"meridian\": Meridian has no line for the 6152")?);
            "the line to Meridian in this run ([mfiop] line, [meridian])".to_string()
        }
        Some(config::LineEnd::Udp(config::MfiopLine { local: a, peer })) => {
            let d = solstice_host::net::pseudowire::Datagrams::bind(a, peer).map_err(|e| format!("[mfiop] line = \"{}\": {e}", config::MfiopLine { local: a, peer }.spelled()))?;
            card.connect_line(Box::new(d));
            match peer {
                Some(p) => format!("the line carried over UDP from {a} to its far end at {p} ([mfiop] line)"),
                None => format!("the line carried over UDP on {a}, to whichever far end sends first ([mfiop] line)"),
            }
        }
    };
    Ok(format!(
        "MFIOP| slot {}: the 6152 Comm Adaptor, EIA-232 / V.24 (its identification data the emulator's), one port, the line at {bits_per_second} bits a second ([mfiop] line_speed); {end}",
        solstice_machine_impi::mfiop_2507::LINE_SLOT
    ))
}

/// What the card's code performs from a power-on: an IPL of type A or B from the load-source
/// disk, or D from the tape, with the keylock in Normal or Manual (the operator chooses the
/// type at the panel, function 02, before the power-on); C is reserved on the B10.
pub fn performs(ipl_type: IplType, keylock: Keylock) -> Result<(), String> {
    match ipl_type {
        IplType::A | IplType::B | IplType::D => Ok(()),
        _ => Err(format!(
            "not yet on the card's own code: an IPL of type {ipl_type} with the keylock in {keylock} (the card's operator does A, B or D) -- or [mfiop] code = \"stand-in\""
        )),
    }
}

/// The disks with their images taken out: the card holds the images, the stand-in it replaces
/// must not open them too.
pub fn without_images(disks: &[DiskUnit]) -> Vec<DiskUnit> {
    disks.iter().map(|d| DiskUnit { image: None, ..d.clone() }).collect()
}

/// What the card keeps of the machine's: its nonvolatile storage and its clock.
pub struct Kept<'a> {
    /// Where the nonvolatile storage is kept ([`crate::assets::mfiop_nvram`]); `None` for a
    /// machine that keeps nothing from one run to the next (the copy is then built every time).
    pub nvram: Option<&'a Path>,
    /// The system's serial as the system keeps it, from the machine's store; `None` when it
    /// has none (the system asks for it).
    pub serial: Option<[u8; 8]>,
    /// The machine's model (`[machine] model`).
    pub model: &'a str,
    /// The machine's time of day at the card's power-on: its battery clock's.
    pub clock: crate::service_processor::Fields,
    /// Where the panel's battery-backed bytes are kept ([`crate::assets::panel_memory`]).
    pub panel_memory: Option<&'a Path>,
}

/// The card with its standby power on, its nonvolatile storage and its clock (`kept`), its
/// disks at SCSI targets from 0 (the load source first), the tape unit with `tape`'s cartridge.
pub fn card(images: &Images, disks: &[DiskUnit], tape: Option<&Path>, kept: &Kept, panel: Option<&[u8]>) -> Result<(Card2507, Vec<String>), String> {
    use solstice_machine_impi::mfiop_2507::{card_record, clock_time, system_record};
    let mut card = match &images.rom {
        Some(rom) => Card2507::with_rom_image(rom, images.panel.as_deref())?,
        None => Card2507::new(images.panel.as_deref())?,
    };
    let mut lines = Vec::new();
    // the panel that stayed on standby power goes on as it was; else it starts cold with the card
    if let Some(state) = panel {
        card.resume_panel(state).map_err(|e| format!("the panel kept over the standby: {e}"))?;
        lines.push("MFIOP| the 2507's control panel stayed on its standby power: it goes on as it was (no cold start)".to_string());
    } else if let Some(path) = kept.panel_memory {
        // all power was off: the panel starts again, its battery-backed bytes as they were kept
        match std::fs::read(path) {
            Ok(b) if b.len() == 2 => {
                card.restore_panel_memory([b[0], b[1]]);
                lines.push(format!("MFIOP| the 2507's control panel starts with its battery-backed storage from {} (2Eh {:02X}, 2Fh {:02X}: IPL type {})", path.display(), b[0], b[1], solstice_machine_impi::mfiop_2507::type_letter(b[1] & 3)));
            }
            Ok(b) => return Err(format!("{}: the panel's kept storage is two bytes; this is {}", path.display(), b.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => lines.push(format!("MFIOP| the 2507's control panel starts with its storage empty (none kept yet in {}): IPL type A", path.display())),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    let records = (card_record(), system_record(kept.serial, kept.model));
    match kept.nvram {
        Some(path) => lines.push(card.keep_nonvolatile(path, (&records.0, &records.1))?),
        None => {
            card.set_nonvolatile(&records.0, &records.1);
            lines.push("MFIOP| the 2507's nonvolatile storage built from the machine's (the machine keeps no store: not kept)".to_string());
        }
    }
    let f = &kept.clock;
    card.set_clock(clock_time(f.year, f.month, f.day, f.hour, f.minute, f.second));
    lines.push(format!(
        "MFIOP| the 2507's real-time clock set to {:02}-{:02} {:02}:{:02}:{:02}, the battery clock's (the chip keeps no year: the card's code holds it, as the system sets it)",
        f.month, f.day, f.hour, f.minute, f.second
    ));
    let mut order: Vec<&DiskUnit> = disks.iter().filter(|d| d.load_source).collect();
    order.extend(disks.iter().filter(|d| !d.load_source));
    for (target, d) in order.into_iter().enumerate() {
        let Some(path) = &d.image else {
            return Err(format!("disk unit {}-{} has no image for the card's target {target}", d.part.ccin, d.part.model));
        };
        let store = ImageStore::open(path, d.sectors).map_err(|e| format!("{}: {e}", path.display()))?;
        lines.push(format!("MFIOP| SCSI target {target}: disk unit {}-{} serial {}{}, {} ({} sectors)", d.part.ccin, d.part.model, d.serial, if d.load_source { " (the load source)" } else { "" }, path.display(), d.sectors));
        card.attach_disk(target, Box::new(store), &d.part.model, &d.serial);
    }
    let cart = match tape {
        Some(p) => {
            let (c, unit) = solstice_machine_impi::mfiop_2507::tape_file(p)?;
            lines.push(format!("MFIOP| SCSI target {}: the tape unit, {} ({} records and marks{})", solstice_machine_impi::mfiop_2507::TAPE_TARGET, p.display(), c.records.len(), if c.write_protected { ", write-protected" } else { "" }));
            Some((c, unit))
        }
        None => {
            lines.push(format!("MFIOP| SCSI target {}: the tape unit, no cartridge", solstice_machine_impi::mfiop_2507::TAPE_TARGET));
            None
        }
    };
    card.attach_tape(cart);
    Ok((card, lines))
}

/// Where the card's code finds the loads: the load-source disk's IPL directory (an A or B
/// IPL) or the install tape's QFILEIML (a D IPL).
pub enum LoadSource<'a> {
    Disk(&'a Path),
    Tape(&'a Path),
}

/// The loads the processor's microcode stand-in asks for, in its order, and where it puts
/// them: the CAT/MCA page at 0, the overlay area at 0x10000, the nucleus at [`BASE`], the
/// model table at system VPD +200 -- where the engine's own hand-over places each
/// (`placement`, from the load source `from`, side A or B by `side_bit`; a tape's are side A).
pub fn loads(placement: &CiscPlacement, from: LoadSource, side_bit: u32) -> Result<Vec<Load>, String> {
    match from {
        LoadSource::Disk(disk) => {
            let mut d = solstice_media::v3r2::DiskIplDirectory::open(disk).map_err(|e| format!("the load-source disk: {e}"))?;
            // V3's directory holds the nucleus in two loads, the second LZ1-compressed: its
            // first pages go to the nucleus' address, the rest right after them (the card's
            // own code expands it and hands the expanded sectors over)
            if d.entry(DISK_NUCLEUS_REST | side_bit).is_ok() {
                let first = d.load_expanded(DISK_NUCLEUS | side_bit).map_err(|e| format!("the load-source disk: {e}"))?.len();
                let mut v = wanted(placement, side_bit, |lid| d.load_expanded(lid).ok(), "the load-source disk's directory")?;
                let Some(n) = v.iter().position(|l| l.id == DISK_NUCLEUS | side_bit) else { return Err("the nucleus is not among the loads".into()) };
                v[n].max = first;
                v[n].what = "the VLIC nucleus' first pages, to real 0x60000";
                let rest = Load { id: DISK_NUCLEUS_REST | side_bit, at: BASE as usize + first, max: placement.bundle.vlic.len().saturating_sub(first), what: "the rest of the VLIC nucleus, which the card expands, right after its first pages" };
                v.insert(n + 1, rest);
                return Ok(v);
            }
            wanted(placement, side_bit, |lid| d.load_expanded(lid).ok(), "the load-source disk's directory")
        }
        LoadSource::Tape(tape) => {
            let mut f = solstice_media::v3r2::ImlFile::open(tape).map_err(|e| format!("the install tape: {e}"))?;
            wanted(placement, 0, |lid| f.load(lid).ok(), "the install tape's QFILEIML")
        }
    }
}

fn wanted(placement: &CiscPlacement, side_bit: u32, mut load: impl FnMut(u32) -> Option<Vec<u8>>, from: &str) -> Result<Vec<Load>, String> {
    let mut v = vec![
        Load { id: DISK_CAT | side_bit, at: 0, max: 0x200, what: "the CAT/MCA page, to real 0" },
        Load { id: DISK_OVERLAY | side_bit, at: 0x1_0000, max: 0x1_0000, what: "the HMC overlay area, its first 64 KB to real 0x10000" },
        Load { id: DISK_NUCLEUS | side_bit, at: BASE as usize, max: placement.bundle.vlic.len(), what: "the VLIC nucleus, to real 0x60000" },
    ];
    if let Some(t) = &placement.contract.model_table {
        let lid = ModelTable::LIDS.into_iter().find(|&lid| load(lid).as_deref() == Some(t.bytes()));
        match lid {
            Some(id) => v.push(Load { id, at: MODEL_TABLE_AT, max: ModelTable::LEN, what: "the model table, to system VPD +200" }),
            None => return Err(format!("the model table's load is not in {from}")),
        }
    }
    Ok(v)
}

/// The IPL exchange from the operator's Power On to the engine's start: main storage as the
/// microcode's stand-in leaves it, and the trace's lines.
///
/// A card whose code reset the processor while the system ran ([`Card2507::take_reset`]) goes on
/// from that reset, with no operator; else the operator powers on.
pub fn ipl(card: &mut Card2507, ipl_type: IplType, keylock: Keylock, cs_id: u32, wanted: Vec<Load>, placement: &CiscPlacement) -> (Result<Vec<u8>, String>, Vec<String>) {
    let unit0 = SystemProcessor::new(cs_id, wanted, placement.contract.clone());
    let mut unit0 = if card.take_reset() {
        unit0.reset_by_the_card()
    } else {
        card.power_on(ipl_type.code(), keylock == Keylock::Manual);
        unit0
    };
    let mut log = Vec::new();
    let limit = solstice_machine_impi::prestart::Time::from_ns(card.now().ns() + PRESTART_LIMIT_NS);
    let r = prestart(card, &mut unit0, limit, &mut log);
    let mut lines: Vec<String> = log.into_iter().map(|l| format!("PRESTART| {l}")).collect();
    lines.extend(card.keep_stored().map(|l| format!("PRESTART| {l}")));
    match r {
        Ok(h) => {
            for (id, at, len) in &h.placed {
                lines.push(format!("IML| load {id:08X} from the 2507: {len:#x} bytes at real {at:#x}"));
            }
            lines.push(compare(&h.main_store, placement));
            lines.push(format!("IML| the engine starts at the card's {:.3} s; the panel shows |{}|", h.at.ns() as f64 / 1e9, card.display()));
            (Ok(h.main_store), lines)
        }
        Err(e) => (Err(format!("the 2507's IPL exchange: {e}; the panel shows |{}|", card.display())), lines),
    }
}

/// Main storage from the card against the stand-in's placement for the same disk.
fn compare(got: &[u8], placement: &CiscPlacement) -> String {
    let want = match placement.contract.main_store_image(&placement.bundle) {
        Ok(w) => w,
        Err(e) => return format!("IML| the stand-in's placement for comparison: {e}"),
    };
    let fnv = |b: &[u8]| b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| (h ^ u64::from(x)).wrapping_mul(0x100_0000_01b3));
    if got == want.as_slice() {
        return format!("IML| main storage from the 2507 equals the stand-in's placement byte for byte ({:#x} bytes, fnv64 {:016X})", got.len(), fnv(got));
    }
    let pages: Vec<usize> = (0..got.len().min(want.len()) / 512).filter(|&p| got[p * 512..p * 512 + 512] != want[p * 512..p * 512 + 512]).collect();
    let first: Vec<String> = pages.iter().take(8).map(|p| format!("{:#x}", p * 512)).collect();
    format!("IML| main storage from the 2507 DIFFERS from the stand-in's placement: {} pages of 512 bytes (first at {}); fnv64 {:016X} against {:016X}", pages.len(), first.join(" "), fnv(got), fnv(&want))
}
