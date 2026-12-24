//! The environment of one placed image: what was placed and where its sites are, the sets
//! armed at them, and the seam through which an answer reaches the system.

use solstice_machine_ppcas::PowerPcMachine;
use std::path::Path;

use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_media::loadsource::{self, Block, LoadSourceDirectory, Side, StaticDirectory};
use solstice_media::medium::{MediumError, ObjectDirectory};
use solstice_media::profile::{self, Kind, Profile, ProfileError, Resolver};
use solstice_media::site_rules;
use solstice_media::symbols::{copy_tables, Formats, FunctionTable, PlacedSymbols, PlacedTable};

use crate::behaviours::{self as env_behaviours, EnvironmentBehaviours, HardwareModeAnswer, InterfaceObject, StaticDirectoryGate};
use crate::interface::SpInterface;
use crate::io_declarations::{IoDeclarations, IopVpdEntry};
use crate::patches::{Patch, PatchAction, Patches};
use crate::placement::{self, Declaration, Image, Placement, PlacementError, Storage};
use crate::sites::{Site, Sites};

pub(crate) const M64: u64 = 0xFFFF_FFFF_FFFF_FFFF;

/// A linked role's derivation: the functions found, and a site in each.
type LinkedDerivation<'a> = dyn Fn(&profile::Role) -> Result<(usize, Vec<site_rules::Site>), String> + 'a;

/// role -> the site derived from the placed image, with the operands its rule read.
type Derived = Vec<(String, site_rules::Site)>;

/// The site roles derived from one copy: the sites found, the roles left unarmed with why, and
/// why the heap check is not derived.
struct DerivedSites {
    found: Derived,
    unarmed: Vec<(String, String)>,
    heap_check_why: Option<String>,
}

/// Why the environment refuses: said once, by the system, in the STOP block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvironmentError(pub String);

impl std::fmt::Display for EnvironmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EnvironmentError {}

impl From<PlacementError> for EnvironmentError {
    fn from(e: PlacementError) -> Self {
        EnvironmentError(e.message().to_string())
    }
}

impl From<MediumError> for EnvironmentError {
    fn from(e: MediumError) -> Self {
        EnvironmentError(e.message)
    }
}

impl From<ProfileError> for EnvironmentError {
    fn from(e: ProfileError) -> Self {
        EnvironmentError(e.0)
    }
}

impl From<String> for EnvironmentError {
    fn from(e: String) -> Self {
        EnvironmentError(e)
    }
}

/// The system's side of the seam: what an answer at a site needs of the system -- its trace,
/// its stop, its front panel, its service processor's battery clock and store, its power.  The
/// environment answers the machine at the site and reports what it did through this.
pub trait Effects {
    /// A line of the trace.
    fn say(&mut self, line: &str);
    /// A machine event: the operator's log and the event stream.
    fn event(&mut self, kind: &str, text: &str);
    /// Instructions retired, as of the machine's last crossing into the system.
    fn steps(&self) -> u64;
    /// Stop the run at the next instruction boundary, `text` being the stop's one line.
    fn stop(&mut self, m: &mut Machine, text: &str);
    /// The service processor took a display: the front panel shows `words`.
    fn front_panel_show(&mut self, step: u64, words: &[u32]);
    /// The service processor cleared its display: the front panel shows nothing.
    fn front_panel_clear(&mut self, step: u64);
    /// The auxiliary byte a time-of-day read answers.
    fn aux_byte(&self) -> u8;
    /// Bring the battery clock up to date before a time-of-day message.
    fn battery_clock_before(&mut self, m: &mut Machine, typ: u32, w4: u32, w8: u32);
    /// The service processor took the power-off message `typ`: power is removed.
    fn power_off(&mut self, m: &mut Machine, typ: u32);
    /// The service processor took the IPL request `typ`: the processor's power is cycled and
    /// an IPL of the type the service processor holds starts.
    fn ipl(&mut self, m: &mut Machine, typ: u32);
}

/// The environment of one machine: the placed image, its sites, and the sets armed at them.
#[derive(Default)]
pub struct Environment {
    pub placement: Placement,
    pub patches: Patches,
    pub interface: SpInterface,
    pub interface_object: InterfaceObject,
    pub behaviours: Option<EnvironmentBehaviours>,
    pub gate: Option<StaticDirectoryGate>,
    /// The main-store heap's simulator-mode check, answered as the hardware mode (armed only
    /// for a copy the guest's own check would trap on).
    pub heap_check: Option<HardwareModeAnswer>,
    pub io: Option<IoDeclarations>,
    pub symbols: Option<PlacedSymbols>,
    /// role -> real, derived from the placed image.
    pub sites: Vec<(String, u64)>,
    /// role -> the derived site, with the operands its rule read.
    pub found: Vec<(String, site_rules::Site)>,
    /// What the derivation of the hook attachment points found, for the operator's log.
    pub hooks: String,
    /// The armed sites' own code: their effective addresses and placed words, and the foreign
    /// code seen at them.  Derived at placement; the foreign counts are the run's own.
    pub site_code: Sites,
    pub log_records: u64,
    pub error_raised: u64,
    pub error_log: Vec<(u64, u64, u64, u32, &'static str, u8)>,
    refusal_declared: bool,
}

/// What a placed copy is held to before it runs.
#[derive(Debug)]
enum Held {
    /// The description blocks its link step wrote of it.
    Blocks(Vec<Block>),
    /// Its load table only: the copy carries no self-description, and the table places the
    /// nucleus.
    LoadTable,
}

impl Environment {
    /// The environment before anything is placed: the image as its profile describes it, and
    /// what the chassis declares into it.
    pub fn new(profile: &Profile, decl: Declaration) -> Result<Environment, EnvironmentError> {
        Ok(Environment {
            placement: Placement::new(Image::for_declaration(profile, &decl)?, decl),
            interface: SpInterface { echo_max: 12, ..SpInterface::default() },
            ..Environment::default()
        })
    }

    pub fn name_real(&self, real: Option<u64>) -> Option<String> {
        self.symbols.as_ref().and_then(|s| s.name_real(real?))
    }

    /// The code at the effective address `ea`, named through the address's own forms (the
    /// function, or the address by its segment): never by the frame it is fetched from.
    pub fn name_code(&self, ea: u64) -> String {
        match &self.symbols {
            Some(s) => s.name_code(ea),
            None => solstice_media::symbols::segment_form(ea),
        }
    }

    /// Every effective address an armed site's instruction executes under.
    pub fn site_eas(&self) -> Vec<u64> {
        self.site_code.effective_addresses().collect()
    }

    pub fn name_ea(&self, ea: u64) -> String {
        self.symbols.as_ref().and_then(|s| s.name(ea)).unwrap_or_else(|| "unnamed".to_string())
    }

    /// (placed real, label) of every armed site of the behaviours.
    pub fn hot_sites(&self) -> Vec<(u64, String)> {
        self.behaviours.as_ref().map_or_else(Vec::new, |e| e.hot_sites())
    }

    /// Every site of the I/O declarations.
    pub fn io_sites(&self) -> Vec<u64> {
        self.io.as_ref().map_or_else(Vec::new, |io| io.sites().into_iter().collect())
    }

    /// The end-of-run lines of the I/O declarations: each armed site and its crossings.
    /// Declarations read from a saved state whose sites this placement did not arm are none.
    pub fn io_report_lines(&self) -> Vec<String> {
        let placed: std::collections::BTreeSet<u64> = self.site_code.placed_reals().collect();
        match &self.io {
            Some(io) if io.sites().iter().any(|s| placed.contains(s)) => io.report_lines(),
            _ => vec!["-- DECLARE: no I/O sites armed".to_string()],
        }
    }

    /// Place the load source's objects from `directory` (on an A, B or C IPL, replaced by the
    /// installed load source's `side` copy in the DASD image `img`), check they are one image,
    /// find the image's sites in the copy placed, and arm the sets: the interface object, the
    /// static-directory gate, the behaviours, the I/O declarations (`io_present` and the IOP's
    /// `vpd` entry, from the topology); then declare main store into the image.  `storage` is
    /// the guest's main store, placed into and read back; `say` is the trace.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &mut self, storage: &mut dyn Storage, directory: &dyn ObjectDirectory, img: &str, side: &str, ipl_type: &str,
        cache: &Path, io_present: Option<u64>, vpd: Option<IopVpdEntry>, say: &mut dyn FnMut(&str),
    ) -> Result<(), EnvironmentError> {
        match self.placement.place_objects(storage, directory) {
            Ok(_) => {}
            Err(PlacementError::NotPlaceable(why)) => {
                return Err(EnvironmentError(format!(
                    "the {} cannot be placed: {why}.  The machine is not started.",
                    directory.describe()
                )))
            }
            Err(e) => return Err(e.into()),
        }
        for (label, base, _size, why) in &self.placement.objects {
            if why != label && why != "vector page" {
                say(&format!("PLACE| {why} at real {base:#x}"));
            }
        }
        for line in directory.lines() {
            say(&format!("LOADSRC| {line}"));
        }
        let copies = directory.copies()?;
        let (lines, held) = self.check_description(directory, img, side, ipl_type)?;
        for line in lines {
            say(&format!("LOADSRC| {line}"));
        }
        let blocks: &[Block] = match &held {
            Held::Blocks(blocks) => blocks,
            Held::LoadTable => &[],
        };
        // where the placed code executes: the copy's own map
        let placed: Vec<(String, u64, u64)> = self.placement.objects.iter().map(|(l, b, s, _)| (l.clone(), *b, *s)).collect();
        let mut forms = loadsource::execution_forms(blocks, &placed);
        // a copy whose blocks map no storage (V4R3's format-2 description) executes each object
        // at its load address's segment form as well as its real forms: the address the load
        // source keeps it at (V4R4's service block maps exactly that run)
        if forms.is_empty() {
            for (label, base, size) in &placed {
                let Ok(o) = directory.get(label) else { continue };
                if o.load_addr >> 24 == 0 || o.load_addr > 0xFFFF_FFFF {
                    continue;
                }
                forms.push(loadsource::Form {
                    lo: *base,
                    hi: base + size,
                    base: o.load_addr.wrapping_sub(*base) & 0xFFFF_FFFF,
                    object: label.clone(),
                    ea: 0xFFFF_FFFF_0000_0000 | o.load_addr,
                });
            }
        }
        for (label, _, _) in &placed {
            let bases: std::collections::BTreeSet<u64> = forms.iter().filter(|f| &f.object == label).map(|f| f.base).collect();
            if !bases.is_empty() {
                let shown: Vec<String> = bases.iter().map(|b| format!("{b:#010x}")).collect();
                say(&format!("EXEC| {label} executes under {}", shown.join(", ")));
            }
        }
        // an image whose hypervisor-area slots read null (V4R3: no hypervisor) has its own code
        // name them -- the SP-areas mapper's `addi rT,rB,K ; std rT,S(r3)` pairs
        if self.placement.image.layout.area_offsets.is_empty()
            && matches!(self.placement.hypervisor_area(storage), Err(PlacementError::NotOneImage(_)))
        {
            if let Some((name, offsets)) = area_mapper_offsets(storage, directory, &self.placement.objects) {
                let shown: Vec<String> = offsets.iter().map(|(s, k)| format!("+{s:#x}=area+{k:#x}")).collect();
                say(&format!("LOADSRC| the hypervisor area's slots are null in the image; its own {name} names them: {}", shown.join(" ")));
                self.placement.image.layout.area_offsets = offsets;
            }
        }
        let hv = match self.placement.hypervisor_area(storage) {
            Ok(hv) => hv,
            Err(PlacementError::NotOneImage(why)) => return Err(EnvironmentError(self.not_one_image(img, side, ipl_type, &why))),
            Err(e) => return Err(e.into()),
        };
        if !side.is_empty() {
            say(&format!(
                "LOADSRC| IPL type {ipl_type}: the {} copy is one image (hypervisor area real {:#x} in {}, IPL parameter block real {:#x}, system VPD real {:#x})",
                side.to_uppercase(),
                hv.area,
                hv.holder,
                hv.parameters,
                hv.vpd
            ));
        }
        let mut tables = Vec::new();
        let built = match copies {
            Some(copies) => Some(copy_tables(directory, copies, Some(cache))?),
            None => None,
        };
        for (label, base, size, _why) in &self.placement.objects {
            let (tab, la) = match &built {
                Some(built) => match built.iter().find(|(l, _, _)| l == label) {
                    Some((_, tab, la)) => (tab.clone(), *la),
                    None => continue,
                },
                None => match directory.get(label) {
                    Ok(o) => (FunctionTable::load(directory, o)?, o.load_addr),
                    Err(_) => continue,
                },
            };
            tables.push(PlacedTable { real_base: *base, real_end: base + size, table: tab, load_addr: la, obj_id: label.clone() });
        }
        // every format version the names were read from, so that a new one is seen
        let mut formats = Formats::default();
        tables.iter().for_each(|t| formats.add(&t.table.formats));
        say(&format!("LOADSRC| function descriptors: {}", formats.line()));
        let symbols = PlacedSymbols::new(tables, &forms);
        let prof = profile::default();
        let mode = self.placement.decl.environment.byte();
        let mut env = EnvironmentBehaviours::new(mode);
        let mut unarmed = Vec::new();
        let found = {
            let read = |real: u64, n: usize| storage.read_real(real, n).ok();
            let placed = symbols.in_store(&read);
            let t0 = std::time::Instant::now();
            let mut resolver = Resolver::new(prof, &placed);
            let DerivedSites { found, unarmed: not_derived, heap_check_why } =
                derive_sites(prof, env.armed, &mut |name| resolver.found(name).cloned().map_err(|e| e.to_string()), say)?;
            unarmed.extend(not_derived);
            let mut functions = 0;
            for role in prof.of_kind(Kind::Function) {
                functions += usize::from(!resolver.function(&role.name)?.is_empty());
            }
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            self.hooks = format!("{} sites and {functions} functions derived from the placed image", found.len());
            say(&format!("-- HOOKS: determining functional simulator hook attachment points: {} in {ms:.1} ms", self.hooks));
            let mut by_real: Vec<&(String, site_rules::Site)> = found.iter().collect();
            by_real.sort_by_key(|(_, s)| s.real);
            for (role, s) in by_real {
                say(&format!("SITE| {role:<34} real {:#010x}  {:<20} {}", s.real, s.rule, s.operands()));
            }
            // the environment set, armed from the sites
            let site_of = |name: &str| -> Result<&site_rules::Site, EnvironmentError> {
                found.iter().find(|(r, _)| r == name).map(|(_, s)| s).ok_or_else(|| EnvironmentError(format!("no site for {name}")))
            };
            let derived = |name: &str| found.iter().any(|(r, _)| r == name);
            if env.armed || derived("sp.interface_init") {
                self.interface_object.derive(site_of("sp.interface_init")?, &mut resolver)?;
            }
            let gate_role = prof.role("storage.static_directory_gate")?;
            let fixed_area = prof.layout("layout")?.int("fixed_area")?;
            if env.armed || derived("storage.static_directory_gate") {
                self.gate = Some(StaticDirectoryGate::new(
                    site_of("storage.static_directory_gate")?,
                    gate_role.param("type_byte")? as u64,
                    fixed_area,
                )?);
            }
            let title = env_behaviours::behaviour_of(HEAP_CHECK).map_or("simulator-mode heap check", |b| b.title);
            let check = site_of(HEAP_CHECK).map_err(|_| heap_check_why.unwrap_or_default());
            // the value, through the copy's own execution forms
            let real_of_ea = |ea: u64| symbols.real_of_ea(ea);
            let value = |s: &site_rules::Site| env_behaviours::checked_value(s, &real_of_ea, &read);
            let (answer, why, line) = heap_check_for(check, title, env.armed, &value);
            if let Some(line) = line {
                say(&line);
            }
            if let Some(why) = why {
                unarmed.push((HEAP_CHECK.to_string(), why));
            }
            self.heap_check = answer;
            found
        };
        let sites: Vec<(String, u64)> = found.iter().map(|(r, s)| (r.clone(), s.real)).collect();
        env.arm(&sites, &unarmed)?;
        let env_armed = env.armed;
        self.behaviours = Some(env);
        // the I/O declarations
        self.io = io_declarations_for(&found, env_armed, io_present, vpd, say)?;
        // the main-store size, into the image
        let (at, before, after) = self.placement.declare_main_store_size(storage)?;
        say(&format!(
            "-- MAIN STORE: the image's size field (real {at:#x}) {}",
            if before == after { format!("already {before} MB") } else { format!("{before} -> {after} MB") }
        ));
        let cards = self.placement.declare_main_store_cards(storage)?;
        let shown: Vec<String> = cards.iter().map(|(i, rec, mb)| format!("card {i} {mb} MB (record real {rec:#x})")).collect();
        say(&format!("-- MAIN STORE: {} card(s) present -- {}", cards.len(), shown.join(", ")));
        // every armed site's own code: the effective addresses it executes under and the word
        // placed at it
        let armed: std::collections::BTreeSet<u64> = self.hot_sites().into_iter().map(|(r, _)| r).chain(self.io_sites()).collect();
        let mut own = Vec::new();
        for (role, real) in sites.iter().filter(|(_, real)| armed.contains(real)) {
            let word = storage
                .read_real(*real, 4)
                .ok()
                .and_then(|b| <[u8; 4]>::try_from(b.as_slice()).ok())
                .map(u32::from_be_bytes)
                .ok_or_else(|| EnvironmentError(format!("the site {role} at real {real:#x} does not read")))?;
            own.push(Site { role: role.clone(), real: *real, forms: symbols.real_forms(*real), word });
        }
        self.site_code = Sites::new(own);
        self.symbols = Some(symbols);
        self.sites = sites;
        self.found = found;
        Ok(())
    }

    /// Hold the placed objects to the description the copy carries of itself (the side it is,
    /// the segments its objects are kept in): a copy that disagrees is not started.  A D IPL's
    /// objects (`side` "") are an A copy.  A copy whose link step wrote no self-description at
    /// all (no nucleus or service block in any placed object) is held to its load table, which
    /// must place the profile's nucleus object: a vector object that is zeroed, cut short or not
    /// one names no nucleus and is not started.  Returns the report lines and what the copy is
    /// held to.
    fn check_description(
        &self, directory: &dyn ObjectDirectory, img: &str, side: &str, ipl_type: &str,
    ) -> Result<(Vec<String>, Held), EnvironmentError> {
        let mut objects = Vec::new();
        for (label, _base, _size, _why) in &self.placement.objects {
            objects.push((label.clone(), directory.segment(label), directory.read(directory.get(label)?)?));
        }
        let placed = if side.is_empty() { Side::A } else { Side::parse(side)? };
        let checked = match loadsource::description_blocks(&objects, profile::default()) {
            Ok(blocks) if blocks.is_empty() => {
                let nucleus = &self.placement.image.nucleus_object;
                if self.placement.objects.iter().any(|(label, ..)| label == nucleus) {
                    let side_line = if side.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; no block confirms its side: it is the {} copy because the LID directory keeps it there",
                            placed.letter()
                        )
                    };
                    let line = format!(
                        "the copy carries no self-description (no nucleus or service block): it is held to its load table, \
                         which places the nucleus {nucleus}, and its objects execute at their load addresses{side_line}"
                    );
                    Ok((vec![line], Held::LoadTable))
                } else {
                    Err(format!(
                        "it carries no self-description (no nucleus or service block), and its load table places no nucleus \
                         ({nucleus})"
                    ))
                }
            }
            Ok(blocks) => loadsource::check_blocks(&objects, &blocks, placed, profile::default())
                .map(|lines| (lines, Held::Blocks(blocks)))
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        checked.map_err(|e| {
            EnvironmentError(if side.is_empty() {
                format!(
                    "the {}'s objects do not agree with their own description: {e}.  The machine is not started.",
                    directory.medium_name()
                )
            } else {
                format!(
                    "an IPL type {ipl_type} places the load source's {} copy ({img}), and that copy does not agree with its \
                     own description: {e}.  The machine is not started.",
                    side.to_uppercase()
                )
            })
        })
    }

    /// Why the machine is not started when the placed objects are not one image, and what the
    /// operator can IPL instead.
    fn not_one_image(&self, img: &str, side: &str, ipl_type: &str, why: &str) -> String {
        if side.is_empty() {
            return not_one_image_text(img, side, ipl_type, why, None);
        }
        let (_other, whole) = other_copy(img, side, self.placement.layout(), None);
        not_one_image_text(img, side, ipl_type, why, Some(whole))
    }

    /// The environment set's sites in the code the link loader pages in (the service tools'),
    /// on an IPL type C in mode 0: each role's rule applied to every function of its name on
    /// the installed load source (the DASD image `img`), and its sites answered by declared
    /// patches at their effective addresses -- the register the rule read is given the value it
    /// read, the hardware mode's answer.  A role whose rule does not find exactly one site in
    /// each function stops the run, as a placed-image site does.  Any other IPL type does not
    /// start the service tools the sites are in: nothing is read from the load source and the
    /// behaviour is not armed.
    pub fn arm_linked_sites(
        &mut self, m: &mut Machine, img: &str, ipl_type: &str, say: &mut dyn FnMut(&str),
    ) -> Result<(), EnvironmentError> {
        let prof = profile::default();
        let path = Path::new(img);
        // the disk is scanned for its static directory once, by the first role derived
        let found: std::cell::RefCell<Option<Result<StaticDirectory, String>>> = std::cell::RefCell::new(None);
        self.arm_linked_sites_with(m, ipl_type, prof, say, &|role| {
            let directory = found
                .borrow_mut()
                .get_or_insert_with(|| loadsource::static_directory(path, prof).map(|(d, _)| d).map_err(|e| e.message))
                .clone()?;
            let symbol = role.symbol.as_deref().unwrap_or("");
            let functions = loadsource::linked_functions(path, &directory, symbol, prof).map_err(|e| e.message)?;
            let sites = profile::derive_linked(role, &functions).map_err(|e| e.0)?;
            Ok((functions.len(), sites))
        })
    }

    /// [`Environment::arm_linked_sites`] with the derivation `derive` (the functions found, and
    /// a site in each).
    fn arm_linked_sites_with(
        &mut self, m: &mut Machine, ipl_type: &str, prof: &Profile, say: &mut dyn FnMut(&str),
        derive: &LinkedDerivation<'_>,
    ) -> Result<(), EnvironmentError> {
        let Some(mut env) = self.behaviours.take() else { return Ok(()) };
        let armed = self.arm_linked_roles(&mut env, m, ipl_type, prof, say, derive);
        self.behaviours = Some(env);
        armed
    }

    fn arm_linked_roles(
        &mut self, env: &mut EnvironmentBehaviours, m: &mut Machine, ipl_type: &str, prof: &Profile, say: &mut dyn FnMut(&str),
        derive: &LinkedDerivation<'_>,
    ) -> Result<(), EnvironmentError> {
        if !env.armed {
            return Ok(());
        }
        for name in env.linked_roles() {
            if !ipl_type.eq_ignore_ascii_case("c") {
                env.unarm_linked(name, &format!("an IPL type {ipl_type} does not start the service tools the site is in"));
                continue;
            }
            let role = prof.role(name)?;
            let t0 = std::time::Instant::now();
            let stop = |why: String| {
                EnvironmentError(format!(
                    "STOP: the functional simulator's hook attachment points cannot be determined in the load source's \
                     linked code: {why}.  The machine is not started."
                ))
            };
            let (functions, sites) = derive(role).map_err(stop)?;
            let title = env_behaviours::behaviour_of(name).map_or(name, |b| b.title);
            let mut eas = Vec::new();
            for s in &sites {
                let (Some(register), Some(value)) = (s.register, s.value) else {
                    return Err(stop(format!("{name}: the site at {:#x} names no register and value to present", s.real)));
                };
                self.patches.declare(
                    m,
                    Patch {
                        ea: s.real,
                        action: PatchAction::Register(Register::Gpr(register as u8), value),
                        reason: format!("the environment set: {title} -- the hardware mode's answer"),
                        over: None,
                    },
                )?;
                say(&format!("SITE| {name:<34} EA {:#018x}  {:<20} {} (linked code, declared patch)", s.real, s.rule, s.operands()));
                eas.push(s.real);
            }
            env.arm_linked(name, &eas);
            say(&format!(
                "-- HOOKS: {name} derived in the load source's linked code: {functions} function(s) named, {} site(s), in {:.1} ms",
                sites.len(),
                t0.elapsed().as_secs_f64() * 1000.0
            ));
        }
        Ok(())
    }

    /// The machine's cold start of an image whose vector object carries no start-up code
    /// ([`placement::ColdStart::Machine`]): what the simulator vector object's start-up code
    /// does before it enters the image -- the processor counter at its doubleword counted (the
    /// value after is this processor's number n; the IPL declaration seeds it -1, so the first
    /// processor is 0), SPRG0 the processor's own area (the boot control block's processor-area
    /// pointer + n areas), the machine state register as that code sets it, r13 the base of the
    /// real-address window, the link register the entry.  Returns the line that says it.
    pub fn cold_start(&self, m: &mut Machine) -> Result<(String, u64), EnvironmentError> {
        /// The machine state register the start-up code enters the image with.
        const MSR: u64 = 0xE000_0000_0000_0008;
        /// The base of the real-address window r13 holds.
        const REAL_WINDOW: u64 = 0x8000_0000_0000_0000;
        /// The processor areas' stride.
        const AREA: u64 = 0x1000;
        let lay = self.placement.layout();
        let entry = self.placement.image.entry;
        let read = |m: &Machine, at: u64| -> Result<u64, EnvironmentError> {
            let b = m.read_real(at, 8).map_err(|e| EnvironmentError(format!("the cold start reads real {at:#x}: {e}")))?;
            Ok(u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
        };
        let n = read(m, lay.processor_counter)?.wrapping_add(1);
        m.write_real(lay.processor_counter, &n.to_be_bytes(), None).map_err(|e| EnvironmentError(format!("the cold start counts the processor: {e}")))?;
        let areas = read(m, lay.processor_area_pointer)?;
        let sprg0 = areas.wrapping_add(n.wrapping_mul(AREA));
        m.write(Register::Msr, MSR);
        m.write(Register::Gpr(13), REAL_WINDOW);
        m.write(Register::Spr(272), sprg0);
        // the start-up code ends `ori r1,r13,0x100 ; mtlr r1 ; blr`: it enters at the real-address
        // window's form of the entry (E=R), not at the bare real address -- V4R3's vector code
        // branches relatively from there into the nucleus, which then runs at that form
        let at = REAL_WINDOW | entry;
        m.write(Register::Lr, at);
        Ok((
            format!(
                "-- COLD START: the vector object {} carries no start-up code; the machine sets the processor up as that code does: \
                 processor {n} (the counter at real {:#x}), SPRG0 {sprg0:#x} (its area), MSR {MSR:#x}, r13 {REAL_WINDOW:#x}; entering at {at:#x} (real {entry:#x})",
                self.placement.image.vector_object, lay.processor_counter
            ),
            at,
        ))
    }

    /// Turn the system's timer fast-forwarder away at its entry (the site derived at
    /// placement), once: a patch that returns to the caller at every form of the site.
    pub fn refuse_fast_forward(&mut self, m: &mut Machine) -> Result<(), EnvironmentError> {
        if self.refusal_declared {
            return Ok(());
        }
        self.refusal_declared = true;
        let Some(symbols) = &self.symbols else { return Ok(()) };
        let Some((_, site)) = self.found.iter().find(|(role, _)| role == "clock.fast_forward_entry") else {
            return Err(EnvironmentError("no site was derived for clock.fast_forward_entry".to_string()));
        };
        let forms = symbols.real_forms(site.real);
        for ea in forms {
            self.patches.declare(
                m,
                Patch { ea, action: PatchAction::Return, reason: "the chassis refuses the system's timer fast-forward (clock.fast_forward)".into(), over: None },
            )?;
        }
        Ok(())
    }

    /// The image's request a reserved-opcode `word` is, if it is one.
    pub fn request(&self, word: u64) -> Option<Request> {
        let (halt, log_record) = self.placement.image.requests;
        if word == halt {
            Some(Request::Halt)
        } else if word == log_record {
            Some(Request::LogRecord)
        } else {
            None
        }
    }

    /// Deliver the direct-store error interrupt for a failed access at `address`: the
    /// controller presents the declared status word, SRR0 is the instruction AFTER the access
    /// (the interrupt is not restartable), DAR the EA, and the handler is entered with the
    /// architecture's interrupt MSR.
    #[allow(clippy::too_many_arguments)]
    pub fn raise_direct_store_error(&mut self, m: &mut Machine, step: u64, address: u64, ea: u64, size: u32, rw: &'static str, processor_area: u64) {
        let image = &self.placement.image;
        let expected = m.read_real(processor_area + image.error_expected_offset, 1).ok().and_then(|b| b.first().copied()).unwrap_or(0);
        m.set_direct_store_error_status(1);
        self.error_raised += 1;
        self.error_log.push((step, address & REAL_MASK, ea, size, rw, expected));
        let msr = m.read(Register::Msr);
        m.write(Register::Spr(26), address.wrapping_add(4));
        m.write(Register::Spr(27), msr);
        m.write(Register::Spr(19), ea);
        m.write(Register::Msr, solstice_machine_ppcas::msr_on_interrupt(msr));
        m.write(Register::Pc, image.vector_base + image.error_vector);
    }
}

/// The role of the main-store heap's simulator-mode size check.
const HEAP_CHECK: &str = "storage.heap_simulator_check";

/// Every site role of the profile, derived from the copy through `found`.  Under the hardware
/// environment (`armed` false) the set is not armed, so a role its rule does not find in this
/// copy is said and left unarmed; under the simulator environment it stops the run.
fn derive_sites(
    prof: &Profile, armed: bool, found: &mut dyn FnMut(&str) -> Result<site_rules::Site, String>, say: &mut dyn FnMut(&str),
) -> Result<DerivedSites, EnvironmentError> {
    let mut sites = Vec::new();
    let mut unarmed = Vec::new();
    let mut heap_check_why = None;
    for role in prof.of_kind(Kind::Site) {
        match found(&role.name) {
            Ok(s) => sites.push((role.name.clone(), s)),
            // the heap check answers only a copy that would fail it: a copy it is not derived
            // in is left as it is
            Err(e) if role.name == HEAP_CHECK => heap_check_why = Some(e),
            Err(e) if !armed => {
                say(&format!("SITE| {:<34} NOT DERIVED (the hardware environment: the set is not armed): {e}", role.name));
                unarmed.push((role.name.clone(), format!("not derived in this copy: {e}")));
            }
            Err(e) => {
                return Err(EnvironmentError(format!(
                    "STOP: the functional simulator's hook attachment points cannot be determined in the placed \
                     image: {e}.  The machine is not started."
                )))
            }
        }
    }
    Ok(DerivedSites { found: sites, unarmed, heap_check_why })
}

/// The I/O declarations for this copy.  They are the simulator environment's: their readers are
/// in the code the image runs under the simulator firmware, so under the hardware environment
/// (`armed` false) none is armed and none is required.  Under the simulator environment the
/// readers of what the topology declares must be derived.
fn io_declarations_for(
    found: &[(String, site_rules::Site)], armed: bool, io_present: Option<u64>, vpd: Option<IopVpdEntry>,
    say: &mut dyn FnMut(&str),
) -> Result<Option<IoDeclarations>, EnvironmentError> {
    if !armed {
        say("-- DECLARE: the I/O declarations are the simulator environment's: none armed (the hardware environment)");
        return Ok(None);
    }
    Ok(Some(IoDeclarations::new(found, io_present, vpd)?))
}

/// The simulator-mode heap check's answer for this copy: the answer (`None` when the copy
/// does not carry it as derived), why it is not armed (the copy passes the check, or the site,
/// its limit or its value does not follow from the copy), and the trace line.  `check` is the
/// derived site or why there is none; `value` reads the value the check holds to its limit.
/// In any mode but 0 (`mode0` false) nothing is read and the answer is only recorded.
fn heap_check_for(
    check: Result<&site_rules::Site, String>, title: &str, mode0: bool, value: &dyn Fn(&site_rules::Site) -> Result<u64, String>,
) -> (Option<HardwareModeAnswer>, Option<String>, Option<String>) {
    let check = match check {
        Ok(check) => check,
        Err(why) => return (None, Some(format!("not derived from the copy: {why}")), None),
    };
    let answer = match HardwareModeAnswer::new(check, title) {
        Ok(answer) => answer,
        Err(why) => return (None, Some(format!("not derived from the copy: {why}")), None),
    };
    if !mode0 {
        return (Some(answer), None, None);
    }
    let Some(limit) = check.limit else {
        return (None, Some("the check's limit does not follow from the copy".to_string()), None);
    };
    let size = match value(check) {
        Ok(size) => size,
        Err(why) => return (None, Some(format!("the value its check holds to the limit cannot be read: {why}")), None),
    };
    let line = format!(
        "-- HOOKS: {}: the copy's value {size:#x}, the check's limit {limit:#x}: {}",
        check.role,
        if size > limit { "the check would trap, it is answered as the hardware mode" } else { "the copy passes" }
    );
    let why = (size <= limit).then(|| format!("the copy passes the check ({size:#x}, at most {limit:#x})"));
    (Some(answer), why, Some(line))
}

/// Real mode drops the top nibble of an effective address.
const REAL_MASK: u64 = 0x0FFF_FFFF_FFFF_FFFF;

/// The image's requests through the reserved primary opcode that the environment answers (the
/// idle request is the processor's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// The halt request: the guest halted the machine.
    Halt,
    /// A log record: counted, the first few read into the trace.
    LogRecord,
}

// -- the state file (`solstice_formats::state`)
impl Environment {
    /// What the environment learned and did in the run: the IPL it declared, the patches' and
    /// the sites' counts, the interface's ledger and the object it found, the gate's visits,
    /// the I/O declarations delivered, the log records and raised errors.  What the placement
    /// derives from the image (the sites found with their operands, symbols, layout) the build
    /// places again before the state is read over it.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.placement.ipl);
        self.patches.save_state(w);
        w.put(&self.interface);
        w.put(&self.interface_object);
        w.bool(self.behaviours.is_some());
        if let Some(b) = &self.behaviours {
            b.save_state(w);
        }
        w.put(&self.gate);
        w.put(&self.heap_check);
        w.put(&self.io);
        w.put(&self.sites);
        w.u64(self.log_records);
        w.u64(self.error_raised);
        w.put(&self.error_log);
        w.bool(self.refusal_declared);
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.placement.ipl = r.get()?;
        self.patches.load_state(r)?;
        self.interface = r.get()?;
        self.interface_object = r.get()?;
        let has = r.bool()?;
        match (&mut self.behaviours, has) {
            (Some(b), true) => b.load_state(r)?,
            (None, false) => {}
            _ => return Err(r.error("the environment's behaviours are armed in one and not the other")),
        }
        self.gate = r.get()?;
        self.heap_check = r.get()?;
        self.io = r.get()?;
        self.sites = r.get()?;
        self.log_records = r.u64()?;
        self.error_raised = r.u64()?;
        self.error_log = r.get()?;
        self.refusal_declared = r.bool()?;
        Ok(())
    }
}

/// The load source's other copy than `side`, and whether it places and is one image (or why
/// not), read off the DASD image `img` the way an A or B IPL of it would.  `found` is the
/// image's static directory (or why there is none) when it has been read already: both copies
/// are found from it, and the disk is not scanned again.
pub fn other_copy(
    img: &str, side: &str, layout: &placement::Layout, found: Option<&Result<(StaticDirectory, String), MediumError>>,
) -> (&'static str, Result<(), String>) {
    let other = if side.eq_ignore_ascii_case("a") { "B" } else { "A" };
    let path = Path::new(img);
    let copy = match found {
        None => LoadSourceDirectory::new(path, other, None),
        Some(found) => found.clone().and_then(|found| {
            let vector = profile::default().image().text("vector_object")?.to_string();
            LoadSourceDirectory::from_static(path, other, None, &vector, found)
        }),
    };
    let whole = copy.map_err(|e| e.message).and_then(|copy| {
        let objects: Vec<(String, u64, u64)> = copy.real_objects();
        let read = |real: u64| -> Result<u64, PlacementError> {
            let b = copy.read_real(real, 8).map_err(|e| PlacementError::NotOneImage(e.message))?;
            <[u8; 8]>::try_from(b.as_slice()).map(u64::from_be_bytes).map_err(|_| PlacementError::NotOneImage("short".into()))
        };
        placement::hypervisor_area(&read, &objects, layout).map(|_| ()).map_err(|e| e.message().to_string())
    });
    (other, whole)
}

/// The STOP's words when the load source does not carry the copy `side` an A or B IPL places
/// (`why`, as its static and LID directories say), and whether the other copy on the DASD image
/// `img` places instead: read off the image the way an IPL of it would (`found` as
/// [`other_copy`] takes it).
pub fn not_on_the_load_source(
    img: &str, side: &str, ipl_type: &str, why: &str, layout: &placement::Layout,
    found: Option<&Result<(StaticDirectory, String), MediumError>>,
) -> String {
    not_on_the_load_source_text(img, side, ipl_type, why, other_copy(img, side, layout, found))
}

fn not_on_the_load_source_text(img: &str, side: &str, ipl_type: &str, why: &str, other: (&str, Result<(), String>)) -> String {
    let instead = match other {
        (other, Ok(())) => format!("The {other} copy on this DASD image places and is one image: IPL it with --ipl {other}."),
        (other, Err(e)) => format!("The {other} copy does not place either: {e}."),
    };
    format!(
        "an IPL type {ipl_type} places the load source's {} copy ({img}), and the load source does not carry that copy: \
         {why}.  The machine is not started.  {instead}",
        side.to_uppercase()
    )
}

/// The STOP's words when the placed objects are not one image (`why`): for a D IPL (`side`
/// "") the install disc's; else the load source's copy `side`, with what the other copy is
/// (`other_copy`: `None` when it could not be read, else whether it is one image, or why not).
fn not_one_image_text(img: &str, side: &str, ipl_type: &str, why: &str, other_copy: Option<Result<(), String>>) -> String {
    if side.is_empty() {
        return format!("the install disc's objects are not one image: {why}.  The machine is not started.");
    }
    let side = side.to_uppercase();
    let other = if side == "A" { "B" } else { "A" };
    let instead = match other_copy {
        Some(Ok(())) => format!("The {other} copy on this DASD image is one image: IPL it with --ipl {other}."),
        Some(Err(e)) => format!("The {other} copy is not one image either: {e}."),
        None => format!("The {other} copy could not be read."),
    };
    format!(
        "an IPL type {ipl_type} places the load source's {side} copy ({img}), and that copy is not one image: {why}.  The \
         machine is not started.  {instead}"
    )
}

/// The (slot, offset) pairs the area mapper's code stores: every `std rT,S(r3)` whose rT was
/// last set by `addi rT,rB,K`, rB one register loaded from the table of contents (`ld rB,D(r2)`),
/// the area's base.  `None` unless one placed object holds the function and at least two pairs
/// are found.  The function is the one roles.toml names (`[image.layout] area_mapper`, the
/// image's own name; on V4R3 the SP-areas mapper's constructor, which fills the slots itself only
/// under the simulator environment).
fn area_mapper_offsets(
    storage: &dyn Storage, directory: &dyn ObjectDirectory, objects: &[(String, u64, u64, String)],
) -> Option<(String, Vec<(u64, u64)>)> {
    let lay = profile::default().layout("layout").ok()?;
    let mapper = lay.text("area_mapper").ok()?.to_string();
    let mut hits = Vec::new();
    for (label, base, _size, _why) in objects {
        let Ok(o) = directory.get(label) else { continue };
        let Ok(table) = FunctionTable::load(directory, o) else { continue };
        for row in table.rows.iter().filter(|r| r.name == mapper) {
            hits.push((row.start.wrapping_sub(o.load_addr).wrapping_add(*base), row.end.wrapping_sub(o.load_addr).wrapping_add(*base)));
        }
    }
    let [(lo, hi)] = hits[..] else { return None };
    let code = storage.read_real(lo, (hi - lo) as usize).ok()?;
    let mut toc_loaded: Option<u32> = None;
    let mut set: std::collections::BTreeMap<u32, u64> = std::collections::BTreeMap::new();
    let mut out = Vec::new();
    for w in code.chunks_exact(4).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])) {
        let (op, rt, ra) = (w >> 26, (w >> 21) & 31, (w >> 16) & 31);
        if op == 58 && w & 3 == 0 && ra == 2 {
            toc_loaded = Some(rt);
            set.remove(&rt);
        } else if op == 14 && Some(ra) == toc_loaded && ra != 0 {
            set.insert(rt, (w & 0xFFFF) as i16 as i64 as u64);
        } else if op == 62 && w & 3 == 0 && ra == 3 {
            if let Some(k) = set.get(&rt) {
                out.push(((w & 0xFFFC) as i16 as i64 as u64, *k));
            }
        } else if (op == 14 || op == 15 || op == 24 || op == 25 || op == 31) && rt != 0 {
            // any other write of a tracked register forgets it
            set.remove(&rt);
        }
    }
    (out.len() >= 2).then_some((mapper, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_formats::ebcdic;
    use solstice_media::medium::Obj;
    use std::rc::Rc;

    /// A medium of one vector object, whose nucleus block says `side`.
    struct OneVector {
        objs: Vec<Obj>,
        data: Rc<Vec<u8>>,
        name: &'static str,
    }

    impl OneVector {
        fn new(side: u8, name: &'static str) -> OneVector {
            let sd = profile::default().layout("self_description").unwrap();
            let mut v = vec![0u8; 0x1000];
            let eye = ebcdic::cp037_encode(sd.text("nucleus_eyecatcher").unwrap()).unwrap();
            v[0x100..0x100 + eye.len()].copy_from_slice(&eye);
            v[0x100 + sd.int("side_byte").unwrap() as usize] = side;
            v[0x100 + sd.int("segment_list").unwrap() as usize] = 0x9A;
            OneVector { objs: vec![Obj::new("80900702", 0, 0x1000, 0x9A00_1000, false)], data: Rc::new(v), name }
        }
    }

    impl ObjectDirectory for OneVector {
        fn objects(&self) -> &[Obj] {
            &self.objs
        }

        fn read(&self, _o: &Obj) -> Result<Rc<Vec<u8>>, MediumError> {
            Ok(self.data.clone())
        }

        fn cache_dir(&self) -> Option<&Path> {
            None
        }

        fn describe(&self) -> String {
            "one vector".to_string()
        }

        fn medium_name(&self) -> &str {
            self.name
        }
    }

    /// An environment in `mode` on an IPL type `ipl_type`, and the console choice's sites
    /// `derived` as a derivation finds them.
    fn linked(mode: u8, ipl_type: &str, derived: Result<Vec<(u64, u32, u64)>, String>) -> (Environment, Result<(), EnvironmentError>, Vec<String>) {
        let mut env = Environment { behaviours: Some(EnvironmentBehaviours::new(mode)), ..Environment::default() };
        let mut m = Machine::new(1 << 20);
        let mut lines = Vec::new();
        let derive = |role: &profile::Role| -> Result<(usize, Vec<site_rules::Site>), String> {
            assert_eq!(role.name, "ide.console_choice");
            let found = derived.clone()?;
            let sites = found
                .iter()
                .map(|(ea, r, v)| site_rules::Site {
                    role: role.name.clone(),
                    real: *ea,
                    rule: "simulator_choice",
                    register: Some(*r),
                    value: Some(*v),
                    ..site_rules::Site::default()
                })
                .collect();
            Ok((found.len(), sites))
        };
        let got = env.arm_linked_sites_with(&mut m, ipl_type, profile::default(), &mut |l| lines.push(l.to_string()), &derive);
        (env, got, lines)
    }

    #[test]
    fn the_service_tools_console_choice_is_a_declared_patch_at_each_site_on_an_installed_load_source() {
        let sites = vec![(0xFFFF_FFFF_C5CA_E080, 3, 1), (0xFFFF_FFFF_C627_2950, 3, 1)];
        for ipl_type in ["C", "c"] {
            let (env, got, lines) = linked(0, ipl_type, Ok(sites.clone()));
            got.unwrap();
            let ledger = env.patches.ledger();
            assert_eq!(ledger.len(), 2);
            assert_eq!(ledger[0].0.ea, 0xFFFF_FFFF_C5CA_E080);
            assert_eq!(ledger[0].0.action, PatchAction::Register(Register::Gpr(3), 1));
            assert_eq!(ledger[1].0.reason, "the environment set: service tools' console choice -- the hardware mode's answer");
            assert!(env.patches.is_at(0xFFFF_FFFF_C627_2950));
            let b = env.behaviours.as_ref().unwrap();
            assert_eq!(b.linked.get("ide.console_choice"), Some(&vec![0xFFFF_FFFF_C5CA_E080, 0xFFFF_FFFF_C627_2950]));
            assert!(lines[0].starts_with("SITE| ide.console_choice"), "{lines:?}");
            assert!(lines[0].contains("EA 0xffffffffc5cae080  simulator_choice") && lines[0].ends_with("(linked code, declared patch)"));
            assert!(lines[2].starts_with("-- HOOKS: ide.console_choice derived in the load source's linked code: 2 function(s) named, 2 site(s), in "));
        }
    }

    #[test]
    fn any_ipl_type_but_c_leaves_the_console_choice_unarmed_without_reading_and_another_mode_arms_nothing() {
        for ipl_type in ["A", "B", "D"] {
            // the derivation is not even asked: `Err` here would stop a type C
            let (env, got, lines) = linked(0, ipl_type, Err("not derived".into()));
            got.unwrap();
            assert!(env.patches.ledger().is_empty() && lines.is_empty());
            let b = env.behaviours.as_ref().unwrap();
            let why = format!("an IPL type {ipl_type} does not start the service tools the site is in");
            assert_eq!(b.linked_unarmed.get("ide.console_choice"), Some(&why));
            assert!(b.report_lines(0).iter().any(|l| l.ends_with(&format!("not armed: {why}"))), "{:?}", b.report_lines(0));
        }

        let (env, got, _) = linked(1, "C", Err("not derived".into()));
        got.unwrap();
        assert!(env.patches.ledger().is_empty());
        assert!(env.behaviours.as_ref().unwrap().linked.is_empty());
    }

    #[test]
    fn a_console_choice_that_cannot_be_derived_stops_the_run() {
        let (env, got, _) = linked(0, "C", Err("ide.console_choice: the load source's linked code keeps no function named f".into()));
        assert_eq!(
            got.unwrap_err().0,
            "STOP: the functional simulator's hook attachment points cannot be determined in the load source's linked code: \
             ide.console_choice: the load source's linked code keeps no function named f.  The machine is not started."
        );
        assert!(env.patches.ledger().is_empty() && env.behaviours.is_some());
        // a load source that is not one: the derivation on the disk refuses it
        let blank = std::env::temp_dir().join(format!("solstice-linked-blank-{}", std::process::id()));
        std::fs::write(&blank, vec![0u8; 0x20000]).unwrap();
        let mut env = Environment { behaviours: Some(EnvironmentBehaviours::new(0)), ..Environment::default() };
        let e = env.arm_linked_sites(&mut Machine::new(1 << 20), &blank.display().to_string(), "C", &mut |_| {}).unwrap_err().0;
        assert!(e.starts_with("STOP: the functional simulator's hook attachment points cannot be determined in the load source's linked code: ") && e.contains("no page's sectors name the static directory's address"), "{e}");
        std::fs::remove_file(blank).unwrap();
    }

    fn check_site() -> site_rules::Site {
        site_rules::Site {
            role: HEAP_CHECK.into(),
            real: 0x2004,
            rule: "simulator_mode_check",
            register: Some(29),
            value: Some(1),
            limit: Some(0xF0_0000),
            toc: Some(0x3000),
            toc_slot: Some(0x40),
            field: Some(0x10),
            ..site_rules::Site::default()
        }
    }

    #[test]
    fn the_heap_check_is_answered_only_for_a_copy_that_would_fail_it_and_an_underived_one_is_left_as_it_is() {
        let title = "simulator-mode heap check";
        let value = |_: &site_rules::Site| Ok(0xF0_1000);
        let (answer, why, line) = heap_check_for(Ok(&check_site()), title, true, &value);
        assert!(answer.is_some() && why.is_none());
        assert_eq!(line.as_deref(), Some("-- HOOKS: storage.heap_simulator_check: the copy's value 0xf01000, the check's limit 0xf00000: the check would trap, it is answered as the hardware mode"));
        let passes = |_: &site_rules::Site| Ok(0xEF_F000);
        let (answer, why, line) = heap_check_for(Ok(&check_site()), title, true, &passes);
        assert!(answer.is_some());
        assert_eq!(why.as_deref(), Some("the copy passes the check (0xeff000, at most 0xf00000)"));
        assert!(line.unwrap().ends_with(": the copy passes"));
        // not derived: not armed, with why, and the run goes on
        let (answer, why, line) = heap_check_for(Err("no candidate in f".into()), title, true, &value);
        assert!(answer.is_none() && line.is_none());
        assert_eq!(why.as_deref(), Some("not derived from the copy: no candidate in f"));
        let (answer, why, _) = heap_check_for(Ok(&site_rules::Site { value: None, ..check_site() }), title, true, &value);
        assert!(answer.is_none());
        assert!(why.unwrap().starts_with("not derived from the copy: the simulator-mode heap check's site at 0x2004 names no register or no value"));
        let (answer, why, _) = heap_check_for(Ok(&site_rules::Site { limit: None, ..check_site() }), title, true, &value);
        assert!(answer.is_none());
        assert_eq!(why.as_deref(), Some("the check's limit does not follow from the copy"));
        let unread = |_: &site_rules::Site| Err("the table-of-contents slot 0x3040 does not translate".to_string());
        let (answer, why, _) = heap_check_for(Ok(&check_site()), title, true, &unread);
        assert!(answer.is_none());
        assert_eq!(why.as_deref(), Some("the value its check holds to the limit cannot be read: the table-of-contents slot 0x3040 does not translate"));
        // another mode: recorded, nothing read
        let (answer, why, line) = heap_check_for(Ok(&check_site()), title, false, &unread);
        assert!(answer.is_some() && why.is_none() && line.is_none());
    }

    #[test]
    fn the_derived_sites_outlive_a_restore_and_the_fast_forward_refusal_finds_its_entry() {
        use solstice_media::loadsource::Form;
        let mut env = Environment::default();
        let table = PlacedTable { real_base: 0x1000, real_end: 0x3000, table: FunctionTable::default(), load_addr: 0x9100_1000, obj_id: "80900701".into() };
        env.symbols = Some(PlacedSymbols::new(vec![table], &[Form { lo: 0x1000, hi: 0x3000, base: 0x8000_0000, object: "80900701".into(), ea: 0xFFFF_FFFF_8000_1000 }]));
        env.found = vec![("clock.fast_forward_entry".into(), site_rules::Site { role: "clock.fast_forward_entry".into(), real: 0x2000, rule: "entry_past_toc", ..Default::default() })];
        env.sites = vec![("clock.fast_forward_entry".into(), 0x2000)];
        let mut w = solstice_formats::state::Writer::default();
        env.save_state(&mut w);
        let bytes = w.into_bytes();
        // restored over the placed instance, as a resume is: what the placement derived stays
        env.load_state(&mut solstice_formats::state::Reader::new(&bytes, "ENVR")).unwrap();
        assert_eq!(env.found.len(), 1);
        let mut m = Machine::new(1 << 20);
        env.refuse_fast_forward(&mut m).unwrap();
        let ledger = env.patches.ledger();
        assert!(!ledger.is_empty());
        assert!(ledger.iter().all(|(p, _)| p.action == PatchAction::Return));
        assert!(ledger.iter().any(|(p, _)| p.ea == 0xFFFF_FFFF_8000_2000), "{:?}", ledger.iter().map(|(p, _)| p.ea).collect::<Vec<_>>());
    }

    /// Every site role of the shipped profile derived, but the I/O declarations' readers.
    fn without_io_readers(armed: bool) -> (Result<Derived, EnvironmentError>, Vec<String>) {
        use crate::io_declarations::{PRESENCE_ROLES, VPD_ROLE};
        let mut said = Vec::new();
        let mut found = |name: &str| {
            if PRESENCE_ROLES.contains(&name) || name == VPD_ROLE {
                return Err(format!("{name}: no function in the placed image"));
            }
            Ok(site_rules::Site { role: name.into(), real: 0x1000, register: Some(3), field: Some(8), ..site_rules::Site::default() })
        };
        let derived = derive_sites(profile::default(), armed, &mut found, &mut |line| said.push(line.to_string()));
        (derived.map(|d| d.found), said)
    }

    fn vpd_entry() -> IopVpdEntry {
        IopVpdEntry { ccin: u32::from_be_bytes(*b"6756"), line_length: 0x120, bus_priority: 2, capability: 0x1c1, units: 2 }
    }

    #[test]
    fn under_the_hardware_environment_the_io_readers_are_neither_required_nor_armed() {
        let (found, said) = without_io_readers(false);
        let found = found.unwrap();
        assert!(!found.is_empty());
        for role in ["io_vpd.entry_read", "io_presence.gate_sba", "io_presence.gate_spd"] {
            assert!(!found.iter().any(|(r, _)| r == role));
            assert!(
                said.iter().any(|l| l.starts_with(&format!("SITE| {role:<34} NOT DERIVED (the hardware environment: the set is not armed)"))),
                "{said:?}"
            );
        }
        let mut said = Vec::new();
        let io = io_declarations_for(&found, false, Some(1), Some(vpd_entry()), &mut |line| said.push(line.to_string())).unwrap();
        assert!(io.is_none());
        assert_eq!(said, ["-- DECLARE: the I/O declarations are the simulator environment's: none armed (the hardware environment)"]);
        let env = Environment { io, ..Environment::default() };
        assert!(env.io_sites().is_empty());
        assert_eq!(env.io_report_lines(), ["-- DECLARE: no I/O sites armed"]);
    }

    #[test]
    fn under_the_simulator_environment_the_io_readers_are_still_required() {
        let (found, _) = without_io_readers(true);
        let stop = found.unwrap_err().0;
        assert!(stop.starts_with("STOP: the functional simulator's hook attachment points cannot be determined in the placed image: io_"), "{stop}");
        assert!(stop.ends_with("The machine is not started."));
        // the readers of what the topology declares, missing from what was derived
        let (found, _) = without_io_readers(false);
        let found = found.unwrap();
        let refused = io_declarations_for(&found, true, Some(1), None, &mut |_| {}).unwrap_err();
        assert_eq!(refused.0, "the role io_presence.gate_sba was not derived from the placed image");
        let refused = io_declarations_for(&found, true, None, Some(vpd_entry()), &mut |_| {}).unwrap_err();
        assert_eq!(refused.0, "the role io_vpd.entry_read was not derived from the placed image");
        // nothing declared: nothing required
        let io = io_declarations_for(&found, true, None, None, &mut |_| {}).unwrap().unwrap();
        assert!(io.sites().is_empty());
    }

    #[test]
    fn a_state_saved_with_the_io_declarations_armed_under_the_hardware_environment_still_loads() {
        use crate::io_declarations::{PRESENCE_ROLES, VPD_ROLE};
        // as a hardware machine saved it before its declarations were the simulator's alone
        let site = |role: &str, real: u64| {
            (role.to_string(), site_rules::Site { role: role.into(), real, register: Some(3), field: Some(0x290), ..site_rules::Site::default() })
        };
        let found = [site(PRESENCE_ROLES[0], 0x100), site(PRESENCE_ROLES[1], 0x200), site(VPD_ROLE, 0x300)];
        let saved = Environment { io: Some(IoDeclarations::new(&found, Some(1), Some(vpd_entry())).unwrap()), ..Environment::default() };
        let mut w = solstice_formats::state::Writer::default();
        saved.save_state(&mut w);
        let bytes = w.into_bytes();
        // read over a hardware placement, which armed none
        let mut env = Environment::default();
        env.load_state(&mut solstice_formats::state::Reader::new(&bytes, "ENVR")).unwrap();
        let mut w = solstice_formats::state::Writer::default();
        env.save_state(&mut w);
        assert_eq!(w.into_bytes(), bytes, "saved again as it was read");
        // its sites were not armed by this placement: none is reported armed
        assert_eq!(env.io_report_lines(), ["-- DECLARE: no I/O sites armed"]);
    }

    fn checked(side_byte: u8, name: &'static str, side: &str, ipl_type: &str) -> Result<Vec<String>, EnvironmentError> {
        let mut env = Environment::default();
        env.placement.objects.push(("80900702".to_string(), 0, 0x1000, "vector page".to_string()));
        env.check_description(&OneVector::new(side_byte, name), "/m/dasd0.img", side, ipl_type).map(|(lines, _blocks)| lines)
    }

    /// Guest storage that keeps nothing.
    struct Nowhere;

    impl Storage for Nowhere {
        fn read_real(&self, _real: u64, n: usize) -> Result<Vec<u8>, String> {
            Ok(vec![0; n])
        }

        fn place(&mut self, _real: u64, _data: &[u8]) -> Result<(), String> {
            Ok(())
        }

        fn write(&mut self, _real: u64, _data: &[u8], _source: Option<u8>) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn a_medium_whose_load_table_cannot_be_followed_is_not_started() {
        let mut env = Environment::new(profile::default(), Declaration::default()).unwrap();
        let EnvironmentError(text) = env
            .place(&mut Nowhere, &OneVector::new(0, "install disc"), "", "", "D", Path::new(""), None, None, &mut |_| {})
            .unwrap_err();
        assert_eq!(
            text,
            "the one vector cannot be placed: the boot control block's load-table pointer (real 0x4020) is outside the vector \
             object (0x1000 bytes at real 0x0).  The machine is not started."
        );
    }

    #[test]
    fn an_ipl_logs_the_description_it_checked() {
        let lines = checked(1, "install disc", "b", "B").unwrap();
        assert!(lines[0].starts_with("the copy's own description: 1 block(s)"), "{}", lines[0]);
    }

    #[test]
    fn an_a_or_b_ipl_of_a_copy_that_disagrees_is_not_started() {
        let EnvironmentError(text) = checked(0, "install disc", "b", "B").unwrap_err();
        assert!(
            text.starts_with(
                "an IPL type B places the load source's B copy (/m/dasd0.img), and that copy does not agree with its own \
                 description: its nucleus description block"
            ),
            "{text}"
        );
        assert!(text.ends_with("The machine is not started."), "{text}");
    }

    /// An environment whose image is the shipped role table's (its nucleus object named).
    fn shipped_environment() -> Environment {
        let mut env = Environment::default();
        env.placement.image = Image::from_profile(profile::default()).unwrap();
        env
    }

    /// A copy whose objects carry no description block: a zeroed vector page, and with
    /// `nucleus` the nucleus object beside it in the directory.
    fn no_description(nucleus: bool) -> OneVector {
        let mut v = OneVector::new(0, "install disc");
        v.data = Rc::new(vec![0u8; 0x1000]);
        if nucleus {
            v.objs.push(Obj::new("80900701", 0x20000, 0x1000, 0x9A00_2000, false));
        }
        v
    }

    #[test]
    fn a_copy_with_no_self_description_is_held_to_its_load_table_on_every_ipl_type() {
        for (side, ipl_type) in [("", "D"), ("a", "A"), ("b", "B")] {
            let mut env = shipped_environment();
            env.placement.objects.push(("80900702".to_string(), 0, 0x1000, "vector page".to_string()));
            env.placement.objects.push(("80900701".to_string(), 0x20000, 0x1000, "80900701".to_string()));
            let (lines, held) = env.check_description(&no_description(true), "/m/dasd0.img", side, ipl_type).unwrap();
            assert!(matches!(held, Held::LoadTable), "{ipl_type}: {held:?}");
            assert!(lines[0].starts_with("the copy carries no self-description"), "{ipl_type}: {}", lines[0]);
            assert!(lines[0].contains("places the nucleus 80900701"), "{}", lines[0]);
            // an A or B copy says where its side comes from: no block confirms it
            assert_eq!(lines[0].contains("no block confirms its side"), !side.is_empty(), "{ipl_type}: {}", lines[0]);
        }
        let (lines, _) = {
            let mut env = shipped_environment();
            env.placement.objects.push(("80900702".to_string(), 0, 0x1000, "vector page".to_string()));
            env.placement.objects.push(("80900701".to_string(), 0x20000, 0x1000, "80900701".to_string()));
            env.check_description(&no_description(true), "/m/dasd0.img", "b", "B").unwrap()
        };
        assert!(lines[0].ends_with("it is the B copy because the LID directory keeps it there"), "{}", lines[0]);
    }

    #[test]
    fn a_copy_with_no_self_description_and_no_nucleus_is_not_started() {
        // a zeroed vector object: its load table is empty, so only the vector page is placed
        for (side, ipl_type, opens) in [
            ("", "D", "the install disc's objects do not agree with their own description: "),
            ("a", "A", "an IPL type A places the load source's A copy (/m/dasd0.img), and that copy does not agree with its own description: "),
        ] {
            let mut env = shipped_environment();
            env.placement.objects.push(("80900702".to_string(), 0, 0x1000, "vector page".to_string()));
            let EnvironmentError(text) = env.check_description(&no_description(false), "/m/dasd0.img", side, ipl_type).unwrap_err();
            assert_eq!(
                text,
                format!(
                    "{opens}it carries no self-description (no nucleus or service block), and its load table places no \
                     nucleus (80900701).  The machine is not started."
                )
            );
        }
    }

    #[test]
    fn a_d_ipl_whose_objects_disagree_is_not_started() {
        for name in ["install disc", "SAVSYS tape"] {
            assert!(checked(0, name, "", "D").is_ok(), "a D IPL's objects are an A copy");
            let EnvironmentError(text) = checked(1, name, "", "D").unwrap_err();
            assert!(
                text.starts_with(&format!("the {name}'s objects do not agree with their own description: its nucleus description block")),
                "{text}"
            );
        }
    }

    #[test]
    fn a_copy_that_is_not_one_image_names_the_other_copy_or_says_neither_is() {
        let text = not_one_image_text("/m/dasd0.img", "b", "B", "the chain holds nonsense", Some(Ok(())));
        assert!(
            text.starts_with("an IPL type B places the load source's B copy (/m/dasd0.img), and that copy is not one image: the chain holds nonsense."),
            "{text}"
        );
        assert!(text.contains("The machine is not started."));
        assert!(text.ends_with("The A copy on this DASD image is one image: IPL it with --ipl A."), "{text}");
        let text = not_one_image_text("/m/dasd0.img", "a", "A", "the chain holds nonsense", Some(Err("the vector page names a hypervisor area at real 0x2000000, and no placed object holds it".into())));
        assert!(text.contains("The B copy is not one image either: the vector page names"), "{text}");
        assert!(!text.contains("--ipl"), "{text}");
        assert!(not_one_image_text("/m/dasd0.img", "a", "A", "x", None).ends_with("The B copy could not be read."));
    }

    #[test]
    fn a_copy_the_load_source_does_not_carry_is_not_started_and_names_the_other() {
        let text = not_on_the_load_source_text("/m/dasd0.img", "a", "A", "segment 0xf2 +0x0 is in no extent", ("B", Ok(())));
        assert_eq!(
            text,
            "an IPL type A places the load source's A copy (/m/dasd0.img), and the load source does not carry that copy: \
             segment 0xf2 +0x0 is in no extent.  The machine is not started.  The B copy on this DASD image places and is \
             one image: IPL it with --ipl B."
        );
        for why in ["segment 0xf4 +0xf00000 is in no extent", "the vector page names"] {
            let text = not_on_the_load_source_text("/m/dasd0.img", "a", "A", "x", ("B", Err(why.to_string())));
            assert!(text.contains(&format!("The machine is not started.  The B copy does not place either: {why}")), "{text}");
            assert!(!text.contains("--ipl"), "{text}");
        }
    }

    #[test]
    fn neither_copy_of_an_image_that_is_no_load_source_places() {
        let img = std::env::temp_dir().join(format!("solstice-env-blank-{}", std::process::id()));
        std::fs::write(&img, vec![0u8; 0x1000]).unwrap();
        let layout = placement::Layout::from_profile(profile::default()).unwrap();
        let text = not_on_the_load_source(img.to_str().unwrap(), "a", "A", "why", &layout, None);
        // the static directory's absence, as the A copy's read found it: the disk (gone by then)
        // is not read again
        let found = loadsource::static_directory(&img, profile::default());
        std::fs::remove_file(&img).unwrap();
        assert!(text.contains("The B copy does not place either: ") && text.contains("no page's sectors name the static directory's address"), "{text}");
        assert_eq!(not_on_the_load_source(img.to_str().unwrap(), "a", "A", "why", &layout, Some(&found)), text);
    }

    #[test]
    fn a_d_ipl_whose_disc_objects_are_not_one_image_is_not_started() {
        assert_eq!(
            not_one_image_text("", "", "D", "the chain holds nonsense", None),
            "the install disc's objects are not one image: the chain holds nonsense.  The machine is not started."
        );
    }
}
