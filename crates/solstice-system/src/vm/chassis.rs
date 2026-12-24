//! [`Chassis`]: one run of the machine, and standby.
//!
//! While the processor has no power the run is in standby ([`Chassis::wait`]): the service
//! processor is up, the displays' listeners show their clients that the system is not
//! available, and the operator reaches the control panel and the drives as ever.
//!
//! The service processor is the run's: it is up from the moment power is applied, it keeps
//! the control panel's keylock and IPL type across IPLs, and it is asked for every change of
//! the processor's power.  The machine holds it too while the processor has power.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use solstice_devices::UnitKind;
use solstice_machine_ppcas::machine::{ServiceProcessorHandle, Shared};
use solstice_sp::{ServiceProcessor, SpDeclaration};

use crate::config::{ChassisConfig, IplType, Keylock};
use crate::console::Console;
use crate::config::IplSelection;
use crate::media::{Media, PanelRequest};
use crate::feed::{CartridgeFact, DiscFact, Panel, PanelFacts, PrinterFact, TapeFact, WindowMode};
use crate::media;
use crate::panel::{ConsolePanels, PanelLog, ScreenText};
use crate::metrics::Counters;
use crate::printer::Tally;
use crate::run::Step;
use crate::session::Session;
use crate::stops::Class;
use crate::system::{Asked, Refused, StopInfo};
use solstice_devices::stations::StationModel;
use crate::panel_feed::PanelFeed;
use crate::printer::Printer;
use crate::twinax::Lu;

/// One run of the machine: the session and its logs, the displays' listeners and their
/// clients, the front panel and its viewers, the drives.  None of it is the processor's: an
/// IPL takes it at power-on and gives it back when the processor's power goes.
pub struct Chassis {
    /// The machine's declaration.
    pub config: ChassisConfig,
    /// The command line, for the banner.
    pub origin: String,
    /// The machine directory, as the command line names it.
    pub directory: PathBuf,
    pub session: Session,
    /// The service processor: up for the whole run, shared with the machine of each IPL.
    pub sp: ServiceProcessorHandle,
    /// The service processor's non-volatile store, as the machine directory keeps it.
    pub nv: crate::chassis::NvStore,
    /// The cells the processor publishes into and the consoles and the front panel read.
    pub shared: Shared,
    /// One per twinax station, each on its own listener; LU 0 is the system console.
    pub consoles: BTreeMap<Lu, Console>,
    /// The terminal type of the machine's native console protocol, which the system console's
    /// listener serves from its start (the System/38's: [`Console::serve_native`]).
    pub native_console: Option<&'static str>,
    /// The front panel's feed: the machine's facts, for its viewers.
    pub feed: PanelFeed,
    /// The front panel: its port and meters are up once the run has started.
    pub panel: Panel,
    /// What the panel's sampler reads, republished at each crossing.
    pub counters: Arc<Mutex<Counters>>,
    /// What each printer (by LU) took and printed in the run's earlier IPLs (each IPL's
    /// printers are its own).
    pub printed: BTreeMap<Lu, Tally>,
    /// The removable media's state and the operator's requests.
    pub drive: media::Drive,
    /// How many IPLs this run has started.
    pub ipl_number: u32,
    /// The service processor's battery clock minus the host's wall clock, in time-of-day
    /// units: what the system's last time-of-day write established, kept while the processor
    /// has no power.  Zero until the system sets the clock.
    pub battery_offset: i128,
    /// The battery clock's offset from the host's the front panel was last told, in time-of-day
    /// units ([`Chassis::show_clock`]).
    pub(crate) clock_shown: Option<i128>,
    /// The machine has a tape unit, and the size of an optical block: what the declared
    /// topology says, for the drives' facts.
    pub tape_declared: bool,
    /// The machine has an optical drive (a System/38 and the CISC machines have none).
    pub optical_declared: bool,
    pub optical_block_size: u64,
    /// A problem package's state, waiting for the stop to finish its logs.
    pub captured: Option<crate::snapshot::Captured>,
    /// What the boot chose, with how each choice got its value, and the media it loaded into the
    /// drives at power-on: the first IPL's banner says it of whatever still stands when the
    /// processor is powered on.
    pub boot: IplSelection,
    pub boot_media: Media,
    /// How the console's panels read, for what the listeners say of themselves.
    pub(super) look: ScreenText,
    /// The run's debugger, when the boot asked for one (`[debug]` names an endpoint).
    pub debug: Option<Box<crate::debug::DebugController>>,
    /// The taint of the state this run resumed from: a debugger changed the run that saved it.
    pub resumed_taint: Option<String>,
    /// What the first power-on resumes (`plugin --resume`), until it does: the panel and the
    /// drives are the state's then, so standby changes neither.
    pub resume_pending: Option<String>,
    /// The overlay chains the state to resume stands its disks on, until the resume stands
    /// them there: the IPL built for the resume places the load source through them.
    pub resume_chains: Vec<crate::snapshot::ChainRef>,
    /// The System/38's operator/service panel, on an S/38 machine: its switches stay set from
    /// one IPL to the next.
    pub s38: Option<crate::s38_panel::S38Panel>,
    /// The System/38's diskette magazine drive as an IPL left it, for the run's next IPL (the
    /// first reads `storage/diskettes/`).
    pub s38_magazine: Option<Vec<solstice_machine_impi::s38::Diskette>>,
    /// A 9404 B10's 2507 on its own code, between its IPLs: the card has standby power while
    /// the system's is off, so it outlives an IPL (an IPL takes it; none is kept yet).
    pub card_2507: Option<Box<solstice_machine_impi::mfiop_2507::Card2507>>,
    /// That card's control panel while the system's power is off: the panel stays on standby
    /// power and holds what it held (its IPL type, its display); the next power-on's card takes it.
    pub panel_2507: Option<Vec<u8>>,
    /// That panel's battery-backed bytes as last written to the machine's storage.
    pub panel_2507_memory: Option<[u8; 2]>,
    /// Meridian in this run, carrying the lines set to "meridian" ([`crate::meridian`]).
    pub meridian: Option<solstice_meridian::Running>,
}

/// The run's session as a panel or a printer writes to it: its events at `step`, the step the
/// machine stands at (`None`: in standby, or a listener's line, which no processor counts).
pub(crate) struct RunLog<'a> {
    pub(crate) session: &'a mut Session,
    pub(crate) step: Option<Step>,
}

impl<'a> RunLog<'a> {
    /// The log at `step`.
    pub(crate) fn at(session: &'a mut Session, step: Step) -> RunLog<'a> {
        RunLog { session, step: Some(step) }
    }

    /// The log of a line no processor counts.
    pub(crate) fn unstepped(session: &'a mut Session) -> RunLog<'a> {
        RunLog { session, step: None }
    }
}

impl PanelLog for RunLog<'_> {
    fn event(&mut self, kind: &str, text: &str) {
        match self.step {
            Some(step) => drop(self.session.event(step, kind, text, None, "machine")),
            None => self.session.run_event(kind, text),
        }
    }

    fn say(&mut self, line: &str) {
        self.session.say(line)
    }

    fn note_panel(&mut self, text: &str) {
        self.session.last_panel = Some(crate::session::LastPanel { step: self.step.unwrap_or(Step(0)), text: text.to_string() });
    }
}

impl crate::printer::PrinterLog for RunLog<'_> {
    fn event(&mut self, kind: &str, text: &str) {
        PanelLog::event(self, kind, text)
    }

    fn say(&mut self, line: &str) {
        self.session.say(line)
    }
}

/// A run that has ended: its STOP block is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct Ended {
    /// The class of the run's stop, which the process's exit status is.
    pub class: Class,
}

impl Ended {
    /// A run that ends before power is applied to the chassis: `why` said, and the STOP block
    /// written with no machine behind it.
    pub fn refused(mut session: Session, why: Refused) -> Ended {
        session.exit(why.0);
        Ended { class: session.finish(None) }
    }
}

/// How standby ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    /// The operator pressed power on at the control panel: an IPL of the panel's type starts.
    PowerOn,
    /// A signal asked the run to end.
    Signal(crate::sys::StopSignal),
    /// A client of the control port asked the run to end.
    Stop,
}

impl Chassis {
    /// The run of the machine `config` declares, logging into `session`, before anything is
    /// started: no listener is open, the front panel has no port and the drives are empty.
    /// [`crate::vm::VirtualMachine::plug_in`] starts it; a test drives it as it is.  `look` is
    /// how the console's panels read.
    pub fn new(config: ChassisConfig, session: Session, origin: &str, look: ScreenText) -> Chassis {
        let feed = PanelFeed::new();
        let nv = crate::chassis::NvStore::new(crate::system::chassis_declaration(&config, &session.machine));
        let mut sp = ServiceProcessor::new(SpDeclaration { clock: None });
        sp.declare_panel_services(config.machine.panel_services && config.machine.environment == crate::config::MachineEnvironment::Hardware);
        Chassis {
            nv,
            config,
            origin: origin.to_string(),
            directory: session.machine.clone(),
            drive: media::Drive::new(&session.dir, Media::default()),
            session,
            sp: Arc::new(Mutex::new(sp)),
            shared: Shared::new(),
            consoles: BTreeMap::new(),
            native_console: None,
            panel: Panel::new(feed.clone(), 10.0),
            feed,
            counters: Arc::new(Mutex::new(Counters::default())),
            printed: BTreeMap::new(),
            ipl_number: 0,
            battery_offset: 0,
            clock_shown: None,
            tape_declared: false,
            optical_declared: false,
            optical_block_size: 2048,
            captured: None,
            boot: IplSelection::default(),
            boot_media: Media::default(),
            look,
            debug: None,
            resumed_taint: None,
            resume_pending: None,
            resume_chains: Vec::new(),
            s38: None,
            s38_magazine: None,
            card_2507: None,
            panel_2507: None,
            panel_2507_memory: None,
            meridian: None,
        }
    }

    /// What power on the chassis brings up, before any IPL: a listener for each display
    /// station the machine declares, the front panel with its port and its meters, and the
    /// drives holding the `media` the boot named, resolved.  `window_mode` is the front panel
    /// window's.  A port this host cannot bind is refused by name.
    pub(crate) fn start(&mut self, boot: &IplSelection, media: Media, window_mode: WindowMode) -> Result<(), Refused> {
        let topology = self.config.topology_declaration().and_then(|t| t.resolved())?;
        let bus = crate::bus::Bus::new(topology);
        let t = &bus.topology;
        self.tape_declared = bus.tape.declared;
        self.optical_declared = bus.optical.declared;
        self.optical_block_size = bus.optical.block_size.max(1);
        self.boot = boot.clone();
        self.listen(&station_models(t))?;
        self.say_deferred();
        let lan = t.by_role(crate::topology::Role::LanPort).is_some();
        self.start_panel(&media, window_mode, lan);
        self.load_battery()?;
        self.start_drives(media);
        Ok(())
    }

    /// Power on the CISC machine's chassis (`[machine] image = "cisc-v3r2-tape"`, a 9402 A02
    /// or F02): the front panel with its port and its meters, the battery clock as the store
    /// kept it, and the drives -- the MFIOP's tape unit holding the cartridge the boot named.
    /// The console's TN5250 listener is the run's (`cisc::run`): the twinax port is the MFIOP's.
    pub(crate) fn start_cisc(&mut self, boot: &IplSelection, media: Media, window_mode: WindowMode) -> Result<(), Refused> {
        self.tape_declared = self.config.tape.is_some();
        self.boot = boot.clone();
        self.say_deferred();
        // a 2617 LAN IOP declared: the panel's LAN meters, as the RISC machine's port has them
        let lan = self.config.lan.is_some();
        self.start_panel(&media, window_mode, lan);
        self.load_battery()?;
        self.start_drives(media);
        Ok(())
    }

    /// The front panel: the machine's facts, the control port, the meters.
    fn start_panel(&mut self, media: &Media, window_mode: WindowMode, lan: bool) {
        let facts = PanelFacts {
            machine: self.session.machine.clone(),
            session: self.session.dir.clone(),
            t0: self.session.t0,
            listen: self.config.listen.clone(),
            disks: self.declared_disks(),
            optical_drive: self.optical_declared,
            optical: media.disc.as_ref().map(|d| DiscFact { path: d.path(), volume: d.volume() }),
            tape: match &media.cartridge {
                _ if !self.tape_declared => TapeFact::NoDrive,
                None => TapeFact::Empty,
                Some(c) => TapeFact::Loaded(CartridgeFact { path: c.path(), volume: media::tape_volume_id(&c.path()) }),
            },
            lan,
            printers: self
                .config
                .printers(&self.session.machine)
                .into_iter()
                .map(|(st, output)| PrinterFact { address: st.name(), device: st.device(), output })
                // the printers on the cable of a twinax controller that runs its own code
                .chain(self.config.twinax_stations.iter().filter(|s| s.printer().is_some()).map(|s| PrinterFact {
                    address: s.name(),
                    device: s.device(),
                    output: self.config.base(&self.session.machine).join(crate::assets::PRINTERS).join(s.name()),
                }))
                .collect(),
        };
        let (counters, shared) = (self.counters.clone(), self.shared.clone());
        self.say_panel(|panel, say| panel.start(&facts, window_mode, counters, shared, say));
    }

    /// The drives, holding `media`.
    fn start_drives(&mut self, media: Media) {
        let blocks = media.blocks(self.optical_block_size);
        self.boot_media = media.clone();
        self.drive = media::Drive::new(&self.session.dir, media);
        self.show_drives(blocks, Step(0), self.tape_declared);
        self.say_deferred();
    }

    /// One console per twinax display station, each on its own listener; 0.0 is the system
    /// console, and `models` names each station's device as the machine attached it.  An IPL
    /// gives each its panels.  A port this host cannot bind is refused, naming the declaration
    /// that gave it; the stations after it are not listened for.
    pub(crate) fn listen(&mut self, models: &BTreeMap<Lu, &'static StationModel>) -> Result<(), Refused> {
        let config = &self.config;
        let addresses = config.listen.addresses.clone();
        for st in config.sorted_stations().into_iter().filter(|st| st.output.is_none()) {
            let lu = st.lu();
            let mut con = Console::new(&st.name(), st.endpoint(&addresses), None, self.shared.clone());
            let station = models.get(&lu).copied();
            con.set_wire(self.feed.clone(), station.map(|s| s.name()));
            if let (true, Some(t)) = (con.primary, self.native_console) {
                con.serve_native(t);
            }
            let outcome = con.start(station);
            let name = con.name.clone();
            self.consoles.insert(lu, con);
            if let Err(why) = outcome {
                let chassis = config.path.as_deref().unwrap_or("the chassis");
                return Err(Refused(format!("{why} ([station.\"{name}\"] port, [listen] addresses in {chassis})")));
            }
        }
        Ok(())
    }

    /// What the front panel says while `act` runs on it, said in order with the facts its wire
    /// echoes meanwhile.
    fn say_panel(&mut self, act: impl FnOnce(&mut Panel, &mut dyn FnMut(&str))) {
        let feed = self.feed.clone();
        let mut lines: Vec<String> = Vec::new();
        act(&mut self.panel, &mut |l| {
            lines.extend(feed.take_echo());
            lines.push(l.to_string());
        });
        self.feed.version(&crate::version::line());
        lines.extend(self.feed.take_echo());
        for line in lines {
            self.session.say(&line);
        }
    }

    /// The battery clock's offset from the host's wall clock as the service processor's store
    /// kept it from an earlier run -- what the system last set the clock to -- taken up at
    /// power-on, when the time of day tracks the host's clock (a pinned time of day is the
    /// user's override, and each run starts from the pin).
    /// The battery clock of an IPL whose time of day starts at `tod_base` (`units_per_tick`
    /// the time base's), shared by the system and the service processor: it keeps what the
    /// system writes (`[clock] service_processor_ticks`) and, when the time of day tracks the
    /// host's clock, stands at the offset the store kept.
    pub(crate) fn battery(&self, tod_base: u64, units_per_tick: u64) -> Arc<Mutex<crate::service_processor::Battery>> {
        let tracks_wall = self.config.clock.tod_start == crate::config::TodStart::Host;
        let mut behaviour = crate::service_processor::ServiceProcessor::new(self.config.clock.service_processor_ticks, "");
        if tracks_wall {
            behaviour.tod_offset = self.battery_offset;
        }
        crate::service_processor::Battery::new(behaviour, tracks_wall, tod_base, units_per_tick).shared()
    }

    fn load_battery(&mut self) -> Result<(), Refused> {
        if self.config.clock.tod_start != crate::config::TodStart::Host {
            return Ok(());
        }
        let kept = self.nv.load_battery().map_err(|e| Refused(e.message().to_string()))?;
        // the panel shows the guest's clock from power-on: the host's, or what was set
        self.show_clock(kept.unwrap_or(0));
        let Some(offset) = kept else { return Ok(()) };
        self.battery_offset = offset;
        if offset != 0 {
            let path = self.nv.nv_path().map(|p| p.display().to_string()).unwrap_or_default();
            self.session.run_event(
                "CLOCK",
                &format!(
                    "The service processor's battery clock stands {} against the host's clock, as the system last set it (kept in {path}); the IPL anchors the system's clock on it.",
                    crate::service_processor::offset_text(offset)
                ),
            );
        }
        Ok(())
    }

    /// The battery clock's offset kept in the service processor's store as the system set it:
    /// it outlasts the processor's power and the run.  Returns the store's path, or `None`
    /// when persistence is off; a store that cannot be written is said.
    pub(crate) fn keep_battery(&mut self, set_at: &str) -> Option<std::path::PathBuf> {
        match self.nv.save_battery(self.battery_offset, set_at) {
            Ok(path) => path,
            Err(e) => {
                self.session.say(&format!("-- SERVICE PROCESSOR: the battery clock's offset was not kept: {}", e.message()));
                None
            }
        }
    }

    /// The control panel's selections kept in the service processor's store as they stand: they
    /// outlast the processor's power and the run, and the next `plugin` starts from them.
    pub(crate) fn keep_panel(&mut self) {
        let (keylock, ipl_type) = self.panel_selections();
        if let Err(e) = self.nv.save_panel(crate::chassis::PanelSelection { keylock, ipl_type }) {
            self.session.say(&format!("-- SERVICE PROCESSOR: the panel's selections were not kept: {}", e.message()));
        }
    }

    /// Every display's clients told why the system is not available, until it binds the
    /// display again.
    pub(crate) fn tell_stations(&self, why: &str) {
        for link in self.consoles.values().filter_map(|c| c.link.as_ref()) {
            link.station_unbound(Some(why));
        }
    }

    /// The front panel's code, posted to every display's clients: their "System not
    /// available" prompt shows the last one.
    pub(crate) fn post_src(&self, code: u32) {
        for link in self.consoles.values().filter_map(|c| c.link.as_ref()) {
            link.post_src(code);
        }
    }

    /// The control panel's selections as the service processor holds them: the keylock's
    /// position and the IPL type the next IPL takes.
    pub fn panel_selections(&self) -> (Keylock, IplType) {
        let sp = self.service_processor();
        (sp.keylock().and_then(Keylock::from_code).unwrap_or_default(), sp.ipl_type().map(IplType::from_code).unwrap_or_default())
    }

    /// The choices the next IPL takes, which `asked` asked for: the IPL type and the keylock
    /// the service processor's panel holds, each noted with how it got its value, as are the
    /// media the drives hold and the unit the IPL reads -- on the run's first IPL, the boot's
    /// note of a choice that still stands; of anything else, who chose it since.
    pub(crate) fn selection(&self, asked: Asked) -> IplSelection {
        let (keylock, ipl_type) = self.panel_selections();
        let media = &self.drive.media;
        let first = (self.ipl_number == 0).then_some(&self.boot);
        let note = |key: &str, stands: bool, otherwise: &str| match first {
            Some(boot) if stands => boot.notes.get(key).cloned().unwrap_or_else(|| otherwise.to_string()),
            _ => otherwise.to_string(),
        };
        let held = if first.is_some() { "in the drive at power-on" } else { "in the drive when the last IPL ended" };
        let mut notes = BTreeMap::new();
        notes.insert("ipl_type".to_string(), note("ipl_type", first.is_some_and(|b| b.ipl_type == ipl_type), &asked.to_string()));
        notes.insert("keylock".to_string(), note("keylock", first.is_some_and(|b| b.keylock == keylock), "the keylock's position"));
        // the boot's media stand while the drives hold them
        if media.disc.is_some() {
            notes.insert("cdrom".to_string(), note("cdrom", media.disc == self.boot_media.disc, held));
        }
        if media.cartridge.is_some() {
            notes.insert("tape".to_string(), note("tape", media.cartridge == self.boot_media.cartridge, held));
        }
        // the unit the IPL reads follows the type and the tape unit
        let reads_as_booted = media.cartridge.is_some() == self.boot_media.cartridge.is_some();
        let from = first.filter(|b| b.ipl_type == ipl_type && reads_as_booted).and_then(|b| b.notes.get("ipl_from"));
        notes.insert("ipl_from".to_string(), from.cloned().unwrap_or_else(|| format!("follows IPL type {ipl_type}")));
        IplSelection { ipl_type, keylock, rotary: None, machine: self.directory.clone(), notes }
    }

    /// The printers for the next IPL, one per twinax printer station, each writing into its
    /// station's output folder: a printer's job is the IPL's own.
    pub(crate) fn printers(&self) -> BTreeMap<Lu, Printer> {
        let base = self.config.base(&self.session.machine);
        let mut printers = BTreeMap::new();
        for st in self.config.sorted_stations() {
            if let Some(output) = &st.output {
                printers.insert(st.lu(), Printer::new(&st.name(), &st.device(), &crate::config::resolve(output, &base)));
            }
        }
        printers
    }

    /// The consoles for the IPL beginning, one per display station on its own listener (0.0
    /// the system console): a station the run already listens for keeps its listener and its
    /// clients, and what the last IPL's operator typed and the panels it read are dropped.
    /// `look` is how the stations' panels read.
    pub(crate) fn turn_consoles(&mut self, look: &ScreenText) {
        let config = &self.config;
        let mut kept = std::mem::take(&mut self.consoles);
        let addresses = config.listen.addresses.clone();
        let mut consoles = BTreeMap::new();
        for st in config.sorted_stations().into_iter().filter(|st| st.output.is_none()) {
            let panels = (!st.console()).then(|| ConsolePanels::new(look.clone(), self.session.t0, Some(&st.name()), config.log.show_hidden_input));
            let lu = st.lu();
            if let Some(mut con) = kept.remove(&lu) {
                con.take();
                con.take_deferred();
                con.panels = panels;
                consoles.insert(lu, con);
                continue;
            }
            consoles.insert(lu, Console::new(&st.name(), st.endpoint(&addresses), panels, self.shared.clone()));
        }
        self.consoles = consoles;
    }

    /// The run's line for the IPL `next` starting, which `asked` asked for.
    pub(crate) fn announce_ipl(&mut self, next: &IplSelection, asked: Asked) {
        let text = format!("IPL {}: type {}, keylock {} -- {asked}.", self.ipl_number + 1, next.ipl_type, next.keylock);
        self.session.run_event("RUN", &text);
    }

    /// What the drives hold for the IPL `next` -- which, an IPL type D with no cartridge in the
    /// tape unit, refuses an empty optical drive.
    pub(crate) fn media_for(&self, next: &IplSelection) -> Result<Media, Refused> {
        let media = &self.drive.media;
        if next.ipl_type.load_source(media.cartridge.as_ref()) == UnitKind::Optical && media.disc.is_none() {
            return Err(Refused(
                "an IPL type D reads its licensed internal code from the optical drive or the tape unit, and both are empty -- \
                 load a disc or a cartridge (`solstice media DIR [--tape] load PATH`) or select another IPL type."
                    .to_string(),
            ));
        }
        Ok(media.clone())
    }

    /// The processor's power is gone: the state for the front panel's viewers, the counts its
    /// meters sample at rest, and the run's line that it stands by.
    pub fn standby(&mut self) {
        self.shared.clear_counts();
        self.session.last_panel = None; // the displays show that the system is not available
        self.panel.display_off();
        self.feed.state("standby", 0, None);
        self.tell_stations("the system is powered off");
        self.show_panel();
        self.session.run_event(
            "RUN",
            "Standby: the processor has no power; the service processor, the control panel, the drives and the displays' listeners stay up.",
        );
        if let Some(from) = &self.resume_pending {
            let text = format!("The power-on resumes {from}: the machine runs on from where it stood, its panel and drives as its state says.");
            self.session.run_event("RUN", &text);
        }
        self.say_deferred();
    }

    /// Standby, until the operator powers the processor on or the run is asked to end.  The
    /// control port's commands are taken and answered as a running machine takes them; every
    /// command taken is answered before the machine leaves standby.
    pub fn wait(&mut self) -> Wait {
        loop {
            self.say_deferred();
            if let Some(signal) = crate::sys::take_signal() {
                self.session.signal.get_or_insert(signal);
                return Wait::Signal(signal);
            }
            let served = Chassis::serve(&mut super::operator::Standby(self));
            if served.stop {
                return Wait::Stop;
            }
            if let Some(dbg) = self.debug.as_mut() {
                dbg.serve_standby();
            }
            if served.power_on {
                return Wait::PowerOn;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// A power-on the machine could not perform: `why`, in the machine's own words, at the
    /// front panel and in the operator's log.  It is not a system reference code.
    pub fn refuse(&mut self, why: &Refused) {
        self.feed.notice(Some(&why.0));
        self.session.run_event("RUN", &format!("The power-on was refused: {why}  The machine stays in standby."));
        self.say_deferred();
    }

    /// The run ends: the front panel's report, the listeners closed, the STOP block `stop`
    /// says, and a problem package that waited for the logs to be whole.
    pub fn unplug(mut self, mut stop: StopInfo) -> Ended {
        self.end_debug(&mut stop);
        self.keep_panel();
        // the meters stop, the state says stopped, the report
        self.say_panel(|panel, say| panel.run_ended(stop.steps, say));
        self.say_deferred();
        for c in self.consoles.values() {
            c.close(); // the TN5250 listeners and their clients
        }
        self.say_deferred();
        // Meridian stopped: its concentrator told the connection is going away
        if let Some(meridian) = self.meridian.take() {
            meridian.stop();
        }
        let class = self.session.finish(Some(&stop));
        // the problem package waits for the logs to end; the control port stays up for the
        // client that asked for it to be told where it is
        self.write_captured();
        self.panel.close();
        Ended { class }
    }

    /// The debugger's part of the run's end: its endpoints closed, and the taint in the STOP
    /// block when a debugger changed the run or the state it resumed from.
    pub(crate) fn end_debug(&mut self, stop: &mut StopInfo) {
        if let Some(dbg) = self.debug.as_mut() {
            dbg.shutdown();
            self.session.say("DEBUG| the run ends: the debugger's endpoints are closed");
        }
        self.end_disk_writes(stop);
        if let Some(line) = self.taint_line() {
            stop.lines.push(crate::session::StopLine { label: "debug", text: line });
        }
    }

    /// The disk writes under the debugger's overlays, the IPL's units gone: discarded, folded
    /// into the DASD images or written as a new machine directory (`disk_writes`).  What is
    /// left for the next boot to finish is said in the STOP block.
    fn end_disk_writes(&mut self, stop: &mut StopInfo) {
        let Some(policy) = self.debug.as_ref().filter(|d| d.checkpoints.overlaid()).map(|d| d.options.disk_writes.clone()) else { return };
        if matches!(policy, crate::debug::DiskWrites::New(_)) {
            // the store as the run leaves it, for the new machine directory's copy
            self.keep_panel();
        }
        let Some(dbg) = self.debug.as_mut() else { return };
        for line in dbg.checkpoints.end_run(&policy, &self.config, &self.session.machine) {
            match line {
                Ok(text) => self.session.say(&format!("DEBUG| {text}")),
                Err(text) => {
                    self.session.say(&format!("DEBUG| disk_writes = {:?} NOT completed: {text}", policy.name()));
                    stop.lines.push(crate::session::StopLine { label: "disks", text });
                }
            }
        }
    }

    /// The run's taint, `DEBUG-TAINTED: ...`: a debugger's writes in this run, and the taint of
    /// the state it resumed from.
    pub fn taint_line(&self) -> Option<String> {
        let own = self.debug.as_ref().and_then(|d| d.taint_line());
        match (own, &self.resumed_taint) {
            (Some(own), Some(from)) => Some(format!("{own}; resumed from a tainted state ({})", from.trim_start_matches("DEBUG-TAINTED: "))),
            (Some(own), None) => Some(own),
            (None, Some(from)) => Some(format!("DEBUG-TAINTED: resumed from a tainted state ({})", from.trim_start_matches("DEBUG-TAINTED: "))),
            (None, None) => None,
        }
    }

    /// A refusal that ends the run: said, noted for the STOP block, and the run unplugged.
    pub fn refused(mut self, why: Refused) -> Ended {
        let stop = StopInfo::of(Class::Emulator, &why.0);
        self.session.exit(why.0);
        self.unplug(stop)
    }

    /// The service processor, held while it is used.
    pub fn service_processor(&self) -> std::sync::MutexGuard<'_, ServiceProcessor> {
        self.sp.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The selections a request of the control panel's names, made on the service processor's
/// panel: `Keylock` turns the keylock, `IplType` selects the IPL type the next IPL takes
/// (function 02), and function 03 selects a type and a position named with it first.  Returns
/// the operator's lines.
pub fn panel_select(sp: &mut ServiceProcessor, req: PanelRequest) -> Vec<String> {
    let (position, ipl_type) = match req {
        PanelRequest::Keylock(k) => (Some(k), None),
        PanelRequest::IplType(t) => (None, Some(t)),
        PanelRequest::StartIpl { ipl_type, keylock } => (keylock, ipl_type),
        PanelRequest::PowerOn | PanelRequest::PowerOff | PanelRequest::EmergencyOff | PanelRequest::PowerFail | PanelRequest::AutoImpl(_) | PanelRequest::CpFunction(_) | PanelRequest::Switches { .. } | PanelRequest::Load | PanelRequest::Key(_) => (None, None),
    };
    let mut lines = Vec::new();
    if let Some(position) = position {
        let was = sp.keylock().and_then(Keylock::from_code).map_or("?", Keylock::name);
        sp.set_keylock(position.code());
        lines.push(format!("keylock turned to {position} (was {was}); the system sees it at its next read of the panel"));
    }
    if let Some(ipl_type) = ipl_type {
        let was = sp.ipl_type().map_or("?", |t| IplType::from_code(t).letter());
        sp.select_ipl_type(ipl_type.code());
        lines.push(format!("control panel function 02, IPL type {ipl_type} selected for the next IPL (was {was})"));
    }
    lines
}

/// The display station the bus attached for each twinax device `t` declares, by LU: the
/// console's a known model or the default; another station's only when its model is known.
pub(crate) fn station_models(t: &crate::topology::Topology) -> BTreeMap<Lu, &'static StationModel> {
    let mut models = BTreeMap::new();
    models.insert(Lu::CONSOLE, t.display_station().and_then(|(c, m)| solstice_devices::stations::lookup(&c, &m)).unwrap_or(solstice_devices::stations::DEFAULT));
    for (lu, ccin, model) in t.twinax_devices() {
        if let Some(st) = solstice_devices::stations::lookup(&ccin, &model) {
            models.insert(lu, st);
        }
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run on a fresh machine directory: the panel in manual, type B, the drives empty.
    fn run(name: &str) -> (Chassis, PathBuf) {
        let dir = std::env::temp_dir().join(format!("solstice-vm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shown = dir.display().to_string();
        crate::assets::init(&shown, &crate::assets::InitRequest::default()).unwrap();
        let session = crate::session::open_session(&dir, crate::session::TerminalMode::Trace, true, false, Box::new(std::io::sink())).unwrap();
        // (not plugged in: no listener is opened, the front panel has no port)
        let vm = crate::vm::VirtualMachine::open(&dir).unwrap();
        let look = ScreenText::from_profile(solstice_media::profile::default()).unwrap();
        let chassis = Chassis::new(vm.declaration, session, "test", look);
        chassis.service_processor().declare_panel(Some(Keylock::Manual.code()), Some(IplType::B.code()));
        assert_eq!((chassis.directory.as_path(), chassis.ipl_number), (dir.as_path(), 0));
        (chassis, dir)
    }

    /// A request of the control panel's makes its selections on the service processor; power
    /// and a bare function 03 select nothing.
    #[test]
    fn a_panel_request_selects_on_the_service_processor() {
        let (chassis, dir) = run("select");
        let mut sp = chassis.service_processor();
        let lines = panel_select(&mut sp, PanelRequest::Keylock(Keylock::Normal));
        assert_eq!(lines, ["keylock turned to normal (was manual); the system sees it at its next read of the panel"]);
        assert_eq!(sp.keylock(), Some(Keylock::Normal.code()));
        // function 03 with a type and a position: both selected first
        let lines = panel_select(&mut sp, PanelRequest::StartIpl { ipl_type: Some(IplType::D), keylock: Some(Keylock::Manual) });
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!((sp.keylock(), sp.ipl_type()), (Some(Keylock::Manual.code()), Some(IplType::D.code())));
        // power and function 03 alone name no selection
        for req in [PanelRequest::PowerOn, PanelRequest::PowerOff, PanelRequest::StartIpl { ipl_type: None, keylock: None }] {
            assert!(panel_select(&mut sp, req).is_empty(), "{req:?}");
        }
        assert_eq!((sp.keylock(), sp.ipl_type()), (Some(Keylock::Manual.code()), Some(IplType::D.code())));
        drop(sp);
        drop(chassis);
        crate::remove_test_dir(&dir);
    }

    /// A power-on refused late in the build -- an IPL type B of a blank load source, refused
    /// when the licensed internal code is placed -- leaves the chassis as it was: no IPL
    /// counted, no consoles made, the store's tally and the service processor untouched.
    #[test]
    fn a_refused_iml_leaves_the_chassis_as_it_was() {
        let (mut chassis, dir) = run("refused");
        chassis.nv.writes = 7;
        let pending = solstice_sp::PowerRequest { ipl: true, message: None };
        chassis.service_processor().request_power(pending);
        for _ in 0..2 {
            let Err(refused) = crate::system::Ipl::iml(&mut chassis, crate::system::Asked::PowerOn, None) else {
                panic!("an IPL of a blank load source was built");
            };
            assert!(!refused.0.contains("both are empty"), "refused before the build, not in it: {}", refused.0);
            assert_eq!((chassis.ipl_number, chassis.consoles.len(), chassis.nv.writes), (0, 0, 7), "{}", refused.0);
            assert_eq!(chassis.service_processor().power_request(), Some(pending), "the service processor was reset");
            assert_eq!(chassis.panel_selections(), (Keylock::Manual, IplType::B));
        }
        drop(chassis);
        crate::remove_test_dir(&dir);
    }

    /// The next IPL's choices: the panel's and the drives', each with how it got its value --
    /// the boot's own note on the run's first IPL while the boot's choice still stands.  A disc
    /// stands while the drive holds the one the boot loaded, whatever was named for it.
    #[test]
    fn the_next_ipls_choices_keep_the_boots_notes_while_they_stand_on_the_first_ipl() {
        let (mut chassis, dir) = run("selection");
        let notes = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        chassis.boot = IplSelection {
            ipl_type: IplType::B,
            keylock: Keylock::Manual,
            notes: notes(&[
                ("ipl_type", "--ipl B"),
                ("keylock", "--keyswitch M"),
                ("cdrom", "--cdrom"),
                ("ipl_from", "follows --ipl B: the load-source disk unit"),
            ]),
            ..IplSelection::default()
        };
        // a compressed disc: the drive holds its decompressed copy
        let disc = media::Disc { file: PathBuf::from("/c/media/0ca0.iso"), named: solstice_media::medium::Named::given("/m/i.iso.gz") };
        chassis.boot_media = Media { disc: Some(disc.clone()), cartridge: None };
        chassis.drive.media = chassis.boot_media.clone();
        let next = chassis.selection(Asked::Boot);
        assert_eq!((next.ipl_type, next.keylock), (IplType::B, Keylock::Manual));
        assert_eq!(next.notes, chassis.boot.notes);
        // the type selected at the panel since: who asked is its note, and the device follows it
        chassis.service_processor().select_ipl_type(IplType::D.code());
        let next = chassis.selection(Asked::PowerOn);
        assert_eq!(
            next.notes,
            notes(&[
                ("ipl_type", "the control panel's power on"),
                ("keylock", "--keyswitch M"),
                ("cdrom", "--cdrom"),
                ("ipl_from", "follows IPL type D"),
            ])
        );
        // another disc loaded since: not the boot's
        chassis.drive.media.disc = Some(media::Disc { file: PathBuf::from("/m/j.iso"), named: solstice_media::medium::Named::given("/m/j.iso") });
        assert_eq!(chassis.selection(Asked::PowerOn).notes["cdrom"], "in the drive at power-on");
        // after the first IPL, nothing is the boot's
        chassis.drive.media.disc = Some(disc);
        chassis.ipl_number = 1;
        chassis.drive.media.cartridge = Some(media::Cartridge { file: PathBuf::from("/t/s.tap"), named: solstice_media::medium::Named::given("/t/s.tap") });
        let next = chassis.selection(Asked::Function03);
        assert_eq!(
            next.notes,
            notes(&[
                ("ipl_type", "the control panel's function 03 (start IPL)"),
                ("keylock", "the keylock's position"),
                ("cdrom", "in the drive when the last IPL ended"),
                ("tape", "in the drive when the last IPL ended"),
                ("ipl_from", "follows IPL type D"),
            ])
        );
        drop(chassis);
        crate::remove_test_dir(&dir);
    }

    /// Standby takes the control panel's and the drives' requests with no machine, and ends
    /// when the operator powers the processor on.
    #[test]
    fn standby_takes_requests_until_power_on() {
        let (mut chassis, dir) = run("standby");
        chassis.standby();
        assert!(chassis.feed.current().iter().any(|l| l.starts_with("MACHINE| state standby 0 ")), "{:?}", chassis.feed.current());
        // the operator, from another terminal, on the control port: each request answered
        let session = crate::session::current(&dir).unwrap();
        let port = crate::feed::PanelPort::open(Some((&crate::config::Listen::default(), &session.join(crate::feed::PORT_FILE))), &dir, &mut |_| {});
        chassis.panel.port = Some(port);
        let machine = dir.clone();
        let operator = std::thread::spawn(move || {
            use crate::control::{ask_once, Ask};
            let ask = |a: Ask| ask_once(&machine, &a, std::time::Duration::from_secs(5)).unwrap();
            let r = ask(Ask::Panel(PanelRequest::Keylock(Keylock::Normal)));
            assert_eq!(r.said, ["keylock turned to normal (was manual); the system sees it at its next read of the panel"]);
            let r = ask(Ask::Panel(PanelRequest::CpFunction(media::PanelFunction::try_from(21).unwrap())));
            assert_eq!(r.error.as_deref(), Some("panel service functions require a running physical processor"));
            let r = ask(Ask::Panel(PanelRequest::StartIpl { ipl_type: None, keylock: None }));
            assert_eq!(r.error.as_deref(), Some("control panel function 03 (start IPL) is not enabled: the processor has no power"));
            let r = ask(Ask::Eject(media::Unit::Optical));
            assert_eq!(r.said, ["optical media EJECTED (was empty): the drive reports no media"]);
            assert!(ask(Ask::Panel(PanelRequest::PowerOff)).ok);
            let r = ask(Ask::Snapshot { reason: String::new(), stop: false });
            assert_eq!(r.error.as_deref(), Some("the processor has no power: there is no machine state to save"));
            let r = ask(Ask::Panel(PanelRequest::PowerOn));
            assert_eq!(r.said.last().map(String::as_str), Some("control panel power on: IPL type B, keylock normal"));
        });
        assert_eq!(chassis.wait(), Wait::PowerOn);
        operator.join().unwrap();
        assert_eq!(chassis.panel_selections(), (Keylock::Normal, IplType::B));
        let kept = crate::chassis::read_panel(&crate::assets::nv_store(&dir)).unwrap();
        assert_eq!(kept, Some(crate::chassis::PanelSelection { keylock: Keylock::Normal, ipl_type: IplType::B }), "the key turned in standby is kept");
        assert!(chassis.feed.current().contains(&"MACHINE| panel keylock normal ipl B".to_string()), "{:?}", chassis.feed.current());
        let events = std::fs::read_to_string(crate::session::current(&dir).unwrap().join("events.jsonl")).unwrap();
        for text in [
            "Standby: the processor has no power",
            "Operator: keylock turned to normal (was manual); the system sees it at its next read of the panel  (standby)",
            "Operator: control panel function 03 (start IPL) is not enabled: the processor has no power  (standby)",
            "Operator: optical media EJECTED (was empty): the drive reports no media  (standby)",
            "Operator: control panel power off: the processor has no power  (standby)",
            "Operator: control panel power on: IPL type B, keylock normal  (standby)",
        ] {
            assert!(events.contains(text), "{text}\n{events}");
        }
        // a power-on the machine cannot perform: its own words at the front panel
        chassis.refuse(&Refused("no disc.".to_string()));
        assert!(chassis.feed.current().contains(&"MACHINE| notice no disc.".to_string()), "{:?}", chassis.feed.current());
        // a client's stop ends the wait; the run ends from standby as the operator's stop
        let machine = dir.clone();
        let operator = std::thread::spawn(move || crate::control::ask_once(&machine, &crate::control::Ask::Stop, std::time::Duration::from_secs(5)).unwrap());
        assert_eq!(chassis.wait(), Wait::Stop);
        assert!(operator.join().unwrap().ok);
        assert_eq!(chassis.unplug(StopInfo::of(Class::Operator, "OPERATOR: SIGINT received -- stopped cleanly")).class, Class::Operator);
        let log = std::fs::read_to_string(crate::session::current(&dir).unwrap().join("operator.log")).unwrap();
        assert!(log.contains("== STOP   OPERATOR  OPERATOR: SIGINT received -- stopped cleanly"), "{log}");
        crate::remove_test_dir(&dir);
    }

    /// `plugin --resume` in standby: the first power-on resumes a state whose panel and drives
    /// are its own, so the panel's selections and the media are refused, saying why; the power-on
    /// is taken.
    #[test]
    fn standby_before_a_resume_refuses_the_panels_selections_and_the_media() {
        let (mut chassis, dir) = run("standby-resume");
        chassis.resume_pending = Some("the checkpoint a taken at step 9".to_string());
        chassis.standby();
        let session = crate::session::current(&dir).unwrap();
        let port = crate::feed::PanelPort::open(Some((&crate::config::Listen::default(), &session.join(crate::feed::PORT_FILE))), &dir, &mut |_| {});
        chassis.panel.port = Some(port);
        let machine = dir.clone();
        let operator = std::thread::spawn(move || {
            use crate::control::{ask_once, Ask};
            let ask = |a: Ask| ask_once(&machine, &a, std::time::Duration::from_secs(5)).unwrap();
            let selections = "the control panel's selections are the resumed state's: the power-on resumes the checkpoint a taken at step 9; select once it runs";
            for req in [PanelRequest::Keylock(Keylock::Normal), PanelRequest::IplType(IplType::D), PanelRequest::StartIpl { ipl_type: None, keylock: None }] {
                assert_eq!(ask(Ask::Panel(req)).error.as_deref(), Some(selections), "{req:?}");
            }
            let r = ask(Ask::Eject(media::Unit::Optical));
            assert!(r.error.as_deref().is_some_and(|e| e.contains("the drives hold what the resumed state says: the power-on resumes the checkpoint a")), "{r:?}");
            assert!(ask(Ask::Panel(PanelRequest::PowerOn)).ok);
        });
        assert_eq!(chassis.wait(), Wait::PowerOn);
        operator.join().unwrap();
        assert_eq!(chassis.panel_selections(), (Keylock::Manual, IplType::B), "nothing selected");
        let events = std::fs::read_to_string(session.join("events.jsonl")).unwrap();
        assert!(events.contains("The power-on resumes the checkpoint a taken at step 9"), "{events}");
        drop(chassis);
        crate::remove_test_dir(&dir);
    }
}
