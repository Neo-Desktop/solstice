//! `solstice boot` and `solstice plugin`: a run of the machine a chassis declares, into a
//! session directory of the machine's, `DIR/sessions/<start time>/`.
//!
//! The order: the session is opened (every log goes into it; the STOP block is written last),
//! the disc in the drive is resolved, a D IPL with no disc is refused before anything is built,
//! power is applied ([`VirtualMachine::plug_in`]: the service processor, the listeners, the
//! front panel, the media in the drives), and an IPL is built ([`Ipl::iml`]) and run to the
//! instruction cap (none by default).  Every IPL of the run is built the same way.
//!
//! An IPL the service processor is asked for follows on the same run.  The two policies say the
//! rest ([`PowerUp`], [`AtPowerOff`]): a boot starts an IPL when power is applied and ends the
//! run when the system powers off with no restart; plugin stands by at both -- the operator's
//! power on starts each IPL, a power-off returns the machine to standby, and the run ends only
//! when it is told to.
//!
//! `solstice pluginpanel` (`terminal_panel`) in a terminal is the machine's front panel too
//! ([`crate::ansi::Host`]): the panel takes the terminal before the run begins and the session's
//! lines go only to their files.  Otherwise they go to stdout as `--terminal` says.

use solstice_devices::UnitKind;
use solstice_media::medium::{self, Medium, Named, Origin};

use crate::config::{AtPowerOff, ChassisConfig, IplSelection, IplType, NamedMedia, PowerUp};
use crate::feed::WindowMode;
use crate::media::{Cartridge, Disc, Media};
use crate::run::Step;
use crate::session::{self, Session, TerminalMode};
use crate::snapshot::Resume;
use crate::system::{Asked, End, Ends, Ipl, Refused, StopInfo, CAP_SLACK, NO_CAP};
use crate::vm::{Chassis, Ended, VirtualMachine, Wait};
use solstice_observe::{ContextNamer, Observer};

/// What `boot` was asked.
pub struct BootRequest {
    pub chassis: ChassisConfig,
    /// What this boot chooses at the control panel: the IPL type and the keylock.
    pub ipl: IplSelection,
    /// The media it names for the drives at power-on.
    pub named: NamedMedia,
    /// The machine directory: its declaration, its storage, and its sessions.
    pub machine: std::path::PathBuf,
    /// The instruction cap.
    pub stop: Option<Step>,
    /// What the terminal shows when it shows no front panel.
    pub terminal: TerminalMode,
    /// Draw the front panel in the terminal, when it is one, in place of the session's lines.
    pub terminal_panel: bool,
    /// The command line, for the banner.
    pub origin: String,
    /// The front panel window's mode: `Auto` opens it when a display is reachable, `Off` never.
    pub panel: WindowMode,
    /// The run's observers, in the order they are told; they arm once the image is placed.
    pub observers: Vec<Box<dyn Observer>>,
    /// The namers of tasks every observer's probe asks.
    pub namers: Vec<Box<dyn ContextNamer>>,
    /// Take a snapshot at this step and stop (`--snapshot-at`).
    pub snapshot_at: Option<Step>,
    /// Resume a snapshot instead of powering on.
    pub resume: Option<Resume>,
    /// When the processor powers off with no restart: `Standby` keeps the run up (the operator
    /// powers it on at the control panel; `plugin`), `Unplug` ends it there (`boot`).
    pub at_power_off: AtPowerOff,
    /// When chassis power is applied: `Ipl` starts an IPL (`boot`), `Standby` waits with no IPL
    /// until the operator powers the processor on (`plugin`).
    pub power_up: PowerUp,
    /// The run's debugger (`None`: no debugger, and nothing of it in the run).
    pub debug: Option<crate::debug::DebugOptions>,
}

impl std::fmt::Debug for BootRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BootRequest")
            .field("chassis", &self.chassis)
            .field("ipl", &self.ipl)
            .field("named", &self.named)
            .field("machine", &self.machine)
            .field("stop", &self.stop)
            .field("terminal", &self.terminal)
            .field("terminal_panel", &self.terminal_panel)
            .field("origin", &self.origin)
            .field("panel", &self.panel)
            .field("observers", &self.observers.iter().map(|o| o.name().to_string()).collect::<Vec<_>>())
            .field("namers", &self.namers.len())
            .field("snapshot_at", &self.snapshot_at)
            .field("resume", &self.resume.as_ref().map(|r| (r.from.clone(), r.state.len())))
            .field("at_power_off", &self.at_power_off)
            .field("power_up", &self.power_up)
            .field("debug", &self.debug)
            .finish()
    }
}

/// Boot the machine the request declares: the run, ended.
pub fn boot(req: BootRequest) -> Result<Ended, session::SessionError> {
    // the panel takes the terminal first, so a session that cannot open is said on it as it was
    let mut host = if req.terminal_panel { crate::ansi::Host::take() } else { None };
    let (mode, terminal): (TerminalMode, Box<dyn std::io::Write>) =
        if host.is_some() { (TerminalMode::Panel, Box::new(std::io::sink())) } else { (req.terminal, Box::new(std::io::stdout())) };
    let mut s = session::open_session(&req.machine, mode, true, req.chassis.log.wall_clock, terminal)?;
    if !req.chassis.log.trace {
        s.hold_trace();
    }
    crate::sys::install_stop_signals();
    if let Some(host) = &mut host {
        host.start(&req.machine.display().to_string(), &s.machine);
    }
    let ended = run(req, s);
    if let Some(host) = host {
        host.finish();
    }
    Ok(ended)
}

/// The run, in the open session `s`: the media the boot names resolved into the drives, power
/// applied, the machine operated until the run ends.
fn run(mut req: BootRequest, mut s: Session) -> Ended {
    let first = FirstIpl::of(&mut req);
    announce(&mut s, &req);
    let cache = s.cache_dir(&["media"]);
    if req.named.cdrom.iter().chain(&req.named.tape).any(|named| matches!(named, Named::Url(_))) {
        s.say("A medium named by URL is fetched into the machine's cache by the host's curl, once; a later boot finds it there.");
    }
    // what the boot names, resolved once into what the drives hold
    let disc = medium::resolve(req.named.cdrom.as_ref(), Origin::Cdrom, cache.as_deref());
    if let Some(note) = &disc.note {
        s.say(note);
    }
    let cartridge = match &req.named.tape {
        Some(named) => match medium::cartridge(named, cache.as_deref()) {
            Ok((file, note)) => {
                if let Some(note) = &note {
                    s.say(note);
                }
                Some(Cartridge { file, named: named.clone() })
            }
            Err(e) => return Ended::refused(s, Refused(format!("no cartridge: {}", e.message))),
        },
        None => None,
    };
    let media = Media { disc: Disc::of(&disc), cartridge };
    let cisc = req.chassis.machine.image.is_cisc();
    let s38 = req.chassis.machine.image.is_s38();
    if let Some(line) = load_source_line(req.ipl.ipl_type, &media) {
        s.run_event("RUN", &line);
    }
    // power is applied: the service processor, the listeners, the front panel and the drives
    // come up, and nothing is placed or run until an IPL starts
    let powered = if s38 {
        // the System/38 toy: its chassis and its one IPL (`crate::s38`)
        crate::s38::power_up(&req, s, media)
    } else if cisc {
        // the CISC machine: its chassis, and its IPLs on the IMPI processor (`crate::cisc`)
        crate::cisc::power_up(&req, s, media)
    } else {
        match disc_line(req.ipl.ipl_type, &media, &disc, req.power_up) {
            Ok(line) => s.run_event("RUN", &line),
            Err(why) => return Ended::refused(s, why),
        }
        VirtualMachine::declared(&req.ipl.machine, req.chassis.clone()).plug_in(s, &req.origin, &req.ipl, media, req.panel)
    };
    let mut chassis = match powered {
        Ok(chassis) => chassis,
        Err(ended) => return ended,
    };
    let postmortem = req.chassis.debug.on_fatal == "debugger";
    if s38 && (!req.chassis.debug.console_listen.is_empty() || req.debug.is_some() || postmortem) {
        return chassis.refused(Refused("[debug]: the System/38 toy machine has no debugger".to_string()));
    }
    if cisc {
        if let Err(why) = crate::debug::options::console(&req.chassis.debug) {
            return chassis.refused(Refused(why));
        }
    } else if !req.chassis.debug.console_listen.is_empty() {
        return chassis.refused(Refused("[debug] console_listen: the debugger is the CISC machine's; the PowerPC AS machine's is gdb_listen and api_listen".to_string()));
    }
    if let Some(options) = req.debug.clone() {
        if cisc {
            return chassis.refused(Refused("[debug] gdb_listen, api_listen: the debugger is the PowerPC AS machine's; a CISC machine's is console_listen".to_string()));
        }
        if let Err(why) = chassis.start_debug(options) {
            return chassis.refused(why);
        }
    } else if postmortem && !cisc && !s38 {
        // the PowerPC AS machine's postmortem: its debugger, on any free port when the table
        // names no endpoint
        match crate::debug::options::postmortem_options(&req.chassis.debug, &req.chassis.base(&req.ipl.machine)) {
            Ok(Some(options)) => {
                if let Err(why) = chassis.start_debug(options) {
                    return chassis.refused(why);
                }
            }
            Ok(None) => {}
            Err(why) => return chassis.refused(Refused(why)),
        }
    }
    if postmortem && !cisc && !s38 {
        let dir = chassis.session.dir.display().to_string();
        chassis.session.run_event("DEBUG", &format!(
            "[debug] on_fatal = \"debugger\": a fatal stop (the guest's attn, an interrupt with no vector, an emulator fault, a hang) holds the machine where it stopped until a client lets it go (`solstice debug {}`, or gdb on the port in {dir}/gdb.port)",
            req.ipl.machine.display()
        ));
    }
    if let Some(line) = crate::debug::options::off_line(&req.chassis) {
        chassis.session.config_line(line);
    }
    // plugin --resume: the first power-on resumes the state
    chassis.resume_pending = first.resume.as_ref().map(|r| r.from.clone());
    chassis.resume_chains = first.resume.as_ref().map_or_else(Vec::new, |r| r.chains.clone());
    if s38 {
        operate(chassis, &req, first, &mut crate::s38::processor())
    } else if cisc {
        operate(chassis, &req, first, &mut crate::cisc::impi())
    } else {
        operate(chassis, &req, first, &mut PowerPc)
    }
}

/// How one IPL of the run ended, as the machine's processor reports it to [`operate`].  In
/// every case the IPL is over: its report is written and the processor's power is gone.
pub(crate) enum Ran {
    /// The machine could not perform the IPL: nothing was placed or run.
    Refused(Refused),
    /// The service processor was asked for another IPL, which follows at once.
    Reipl(Asked),
    /// The processor's power went off and the run stands by (only under
    /// [`AtPowerOff::Standby`]; otherwise a power-off is the run's last IPL, [`Ran::Stopped`]).
    PowerOff,
    /// The run ends with this IPL, as the `StopInfo` says.
    Stopped(StopInfo),
}

/// The machine's processor as the run powers it on: each IPL, which `who` asked for, built on
/// the chassis and run until it ends.  The run's first IPL built takes `first`.
pub(crate) trait Processor {
    fn ipl(&mut self, chassis: &mut Chassis, req: &BootRequest, who: Asked, first: &mut Option<FirstIpl>) -> Ran;
}

/// The PowerPC processor of the RISC machines: each IPL built by [`Ipl::iml`] and run to the
/// instruction cap.
struct PowerPc;

impl Processor for PowerPc {
    fn ipl(&mut self, chassis: &mut Chassis, req: &BootRequest, who: Asked, first: &mut Option<FirstIpl>) -> Ran {
        let budget = req.stop.map_or(NO_CAP, |stop| stop.saturating_add(CAP_SLACK));
        let mut ipl = match Ipl::iml(chassis, who, req.stop) {
            Ok(ipl) => ipl,
            Err(why) => return Ran::Refused(why),
        };
        let resume = first.take().and_then(|first| first.give(&mut ipl));
        ipl.system.chassis.resume_pending = None;
        ipl.system.chassis.resume_chains.clear();
        ipl.system.keep_state_at_stop = req.chassis.log.keep_state_at_stop;
        let ran = match &resume {
            Some(resume) => ipl.resume(resume, budget),
            None => ipl.execute(budget),
        };
        match ran {
            Ok(End::Reipl(who)) => {
                let _ = ipl.end(Ends::Ipl);
                chassis.write_captured();
                Ran::Reipl(who)
            }
            Ok(End::PowerOff) if req.at_power_off == AtPowerOff::Standby => {
                let _ = ipl.end(Ends::Ipl);
                chassis.write_captured();
                Ran::PowerOff
            }
            // the run ends with this IPL, whoever ended it
            Ok(_) => Ran::Stopped(ipl.end(Ends::Chassis)),
            Err(why) => {
                ipl.system.chassis.session.exit(why.0);
                Ran::Stopped(ipl.end(Ends::Chassis))
            }
        }
    }
}

/// The run, once power is applied: an IPL whenever one is asked for, standby while the
/// processor has no power, until the run ends.  The chassis enters standby, and says so, when
/// power is applied with no IPL, when an IPL ends with the power off, and when an IPL asked for
/// while the processor had power is refused; a power-on refused leaves it where it was.
/// `processor` builds and runs each IPL.
pub(crate) fn operate(mut chassis: Chassis, req: &BootRequest, first: FirstIpl, processor: &mut dyn Processor) -> Ended {
    let stays_up = req.at_power_off == AtPowerOff::Standby;
    let mut first = Some(first);
    let mut asked = (req.power_up == PowerUp::Ipl).then_some(Asked::Boot);
    if asked.is_none() {
        chassis.standby();
    }
    loop {
        let who = match asked.take() {
            Some(who) => who,
            None => match chassis.wait() {
                Wait::PowerOn => Asked::PowerOn,
                Wait::Signal(signal) => return chassis.unplug(StopInfo::signalled(signal)),
                Wait::Stop => return chassis.unplug(StopInfo::asked()),
            },
        };
        match processor.ipl(&mut chassis, req, who, &mut first) {
            Ran::Reipl(next) => asked = Some(next),
            Ran::PowerOff => chassis.standby(),
            Ran::Stopped(stop) => return chassis.unplug(stop),
            // an IPL the machine cannot perform: it stands by, or the boot ends
            Ran::Refused(why) if stays_up => {
                chassis.refuse(&why);
                // the control panel's power on is pressed in standby, and leaves the machine
                // there; any other IPL was asked for while the processor had power
                if who != Asked::PowerOn {
                    chassis.standby();
                }
            }
            Ran::Refused(why) => return chassis.refused(why),
        }
    }
}

/// What only the run's first IPL takes: the boot's observers and the namers of tasks their
/// probes ask, the step to take a snapshot at, and a saved state to resume.
pub(crate) struct FirstIpl {
    observers: Vec<Box<dyn Observer>>,
    namers: Vec<Box<dyn ContextNamer>>,
    pub(crate) snapshot_at: Option<Step>,
    pub(crate) resume: Option<Resume>,
}

impl FirstIpl {
    fn of(req: &mut BootRequest) -> FirstIpl {
        FirstIpl {
            observers: std::mem::take(&mut req.observers),
            namers: std::mem::take(&mut req.namers),
            snapshot_at: req.snapshot_at,
            resume: req.resume.take(),
        }
    }

    /// Given to the run's first IPL: the observers and the namers registered, the snapshot
    /// step set.  Returns the state to resume, when there is one.
    fn give(self, ipl: &mut Ipl) -> Option<Resume> {
        for o in self.observers {
            ipl.observe(o);
        }
        for n in self.namers {
            ipl.name_contexts(n);
        }
        ipl.system.snapshot_at = self.snapshot_at;
        self.resume
    }
}

/// The run's first lines: its session, the cap and the chassis it was asked for, the program's
/// version, and where everything else is: what the terminal shows is the session's.
fn announce(s: &mut Session, req: &BootRequest) {
    let dir = s.dir.clone();
    let stop = req.stop.map_or("none".to_string(), |n| n.to_string());
    let chassis = req.chassis.path.as_deref().unwrap_or("-");
    s.run_event("RUN", &format!("Session {} -- stop={stop} chassis={chassis}", dir.display()));
    s.run_event("RUN", &crate::version::line());
    let shows = match s.mode {
        TerminalMode::Panel => "the front panel; the operator log is in operator.log",
        TerminalMode::Operator => "the operator log",
        TerminalMode::Trace => "the trace (--terminal trace)",
    };
    s.run_event("RUN", &format!("Everything else is in {}; the terminal shows {shows}.", dir.join("trace.log").display()));
}

/// What an IPL of `ipl_type` reads its licensed internal code from when it is a type D, and the
/// disc in the drive for the system to read when the tape unit is the load source; `None` for a
/// type that reads the load-source disk unit, and for an empty optical drive (the disc's line
/// says it).
fn load_source_line(ipl_type: IplType, media: &Media) -> Option<String> {
    let (unit, code, other) = match (ipl_type.load_source(media.cartridge.as_ref()), &media.cartridge, &media.disc) {
        (UnitKind::Tape, Some(tape), disc) => {
            let other = if disc.is_some() { " The disc in the drive is media for the system to read." } else { "" };
            ("TAPE unit", format!("the cartridge {}", tape.path()), other)
        }
        (UnitKind::Optical, _, Some(disc)) => ("OPTICAL drive", format!("the disc {}", disc.path()), ""),
        _ => return None,
    };
    Some(format!("IPL type D: the load source is the {unit} -- the licensed internal code comes from {code}.{other}"))
}

/// The disc in the drive, as the run's first lines say it (`disc` the boot's disc, resolved) --
/// or the refusal of a boot that IPLs at once from an empty optical drive.
fn disc_line(ipl_type: IplType, media: &Media, disc: &Medium, power_up: PowerUp) -> Result<String, Refused> {
    if disc.path.is_some() {
        return Ok(format!("Disc in the drive: {}", disc.describe()));
    }
    match (ipl_type.load_source(media.cartridge.as_ref()), power_up) {
        (UnitKind::Optical, PowerUp::Ipl) => Err(Refused(disc.missing())),
        (UnitKind::Optical, PowerUp::Standby) => Ok("No disc in the drive: a type D IPL needs one loaded before the power-on.".to_string()),
        (reads_from, _) => {
            let reads = match &media.cartridge {
                Some(tape) if reads_from == UnitKind::Tape => format!("SAVSYS tape {}", tape.path()),
                _ => "load source".to_string(),
            };
            Ok(format!(
                "No disc in the drive ({}): an IPL type {ipl_type} reads its licensed internal code from the {reads}",
                disc.describe()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn media(disc: Option<&str>, tape: Option<&str>) -> Media {
        Media {
            disc: disc.map(|d| Disc { file: PathBuf::from(d), named: Named::given(d) }),
            cartridge: tape.map(|t| Cartridge { file: PathBuf::from(t), named: Named::given(t) }),
        }
    }

    fn disc(path: Option<&str>) -> Medium {
        Medium {
            path: path.map(PathBuf::from),
            source: path.map(Named::given),
            origin: Origin::Cdrom,
            wanted: "/m/i.iso".to_string(),
            why: String::new(),
            volume: Some("I_BASE_01".to_string()),
            note: None,
        }
    }

    /// A processor that runs no instruction: each IPL ends as the script says, and who asked
    /// for it is noted.
    struct Scripted {
        ends: Vec<Ran>,
        asked: Vec<Asked>,
        firsts: usize,
    }

    impl Processor for Scripted {
        fn ipl(&mut self, _chassis: &mut Chassis, _req: &BootRequest, who: Asked, first: &mut Option<FirstIpl>) -> Ran {
            self.asked.push(who);
            let ran = self.ends.remove(0);
            if !matches!(ran, Ran::Refused(_)) {
                self.firsts += usize::from(first.take().is_some());
            }
            ran
        }
    }

    /// A chassis on a fresh machine directory with its control port open (no listener, no
    /// window), and the request `boot` or `plugin` makes of it.
    fn chassis(name: &str, power_up: PowerUp, at_power_off: AtPowerOff) -> (Chassis, BootRequest, PathBuf) {
        let dir = std::env::temp_dir().join(format!("solstice-operate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::assets::init(&dir.display().to_string(), &crate::assets::InitRequest::default()).unwrap();
        let session = session::open_session(&dir, TerminalMode::Trace, true, false, Box::new(std::io::sink())).unwrap();
        let vm = VirtualMachine::open(&dir).unwrap();
        let look = crate::panel::ScreenText::from_profile(solstice_media::profile::default()).unwrap();
        let mut chassis = Chassis::new(vm.declaration.clone(), session, "test", look);
        chassis.service_processor().declare_panel(Some(crate::config::Keylock::Normal.code()), Some(IplType::A.code()));
        let current = session::current(&dir).unwrap();
        chassis.panel.port = Some(crate::feed::PanelPort::open(Some((&crate::config::Listen::default(), &current.join(crate::feed::PORT_FILE))), &dir, &mut |_| {}));
        let req = BootRequest {
            chassis: vm.declaration,
            ipl: IplSelection::default(),
            named: NamedMedia::default(),
            machine: dir.clone(),
            stop: None,
            terminal: TerminalMode::Trace,
            terminal_panel: false,
            origin: "test".to_string(),
            panel: WindowMode::Off,
            observers: Vec::new(),
            namers: Vec::new(),
            snapshot_at: None,
            resume: None,
            at_power_off,
            power_up,
            debug: None,
        };
        (chassis, req, dir)
    }

    fn events(dir: &std::path::Path) -> String {
        std::fs::read_to_string(session::current(dir).unwrap().join("events.jsonl")).unwrap()
    }

    /// `plugin` over any processor: power applied with no IPL, standby; the operator's power on
    /// starts an IPL; an IPL the system asks for follows at once; at the processor's power-off
    /// the machine stands by again; a power-on refused leaves it there; the operator's stop
    /// ends the run from standby.  The first IPL built takes the boot's first-IPL share.
    #[test]
    fn plugin_stands_by_at_power_up_and_at_power_off() {
        use crate::control::{ask_once, Ask};
        use crate::media::PanelRequest;
        let (chassis, req, dir) = chassis("plugin", PowerUp::Standby, AtPowerOff::Standby);
        let first = FirstIpl { observers: Vec::new(), namers: Vec::new(), snapshot_at: None, resume: None };
        let message = crate::system::IplMessage::of(0x14e);
        let mut cpu = Scripted {
            ends: vec![Ran::Reipl(Asked::System(message)), Ran::PowerOff, Ran::Refused(Refused("the tape unit is empty.".to_string())), Ran::PowerOff],
            asked: Vec::new(),
            firsts: 0,
        };
        let machine = dir.clone();
        let operator = std::thread::spawn(move || {
            let ask = |a: Ask| ask_once(&machine, &a, std::time::Duration::from_secs(5)).unwrap();
            // function 03 needs the processor's power
            assert!(ask(Ask::Panel(PanelRequest::StartIpl { ipl_type: None, keylock: None })).error.is_some());
            for _ in 0..3 {
                assert!(ask(Ask::Panel(PanelRequest::PowerOn)).ok);
            }
            assert!(ask(Ask::Stop).ok);
        });
        let ended = operate(chassis, &req, first, &mut cpu);
        operator.join().unwrap();
        assert_eq!(ended.class, crate::stops::Class::Operator);
        assert_eq!(cpu.asked, [Asked::PowerOn, Asked::System(message), Asked::PowerOn, Asked::PowerOn]);
        assert_eq!(cpu.firsts, 1, "the first IPL alone takes the first-IPL share");
        let events = events(&dir);
        // standby at power-up and after each power-off; the refused power-on leaves it there
        assert_eq!(events.matches("Standby: the processor has no power").count(), 3, "{events}");
        assert!(events.contains("The power-on was refused: the tape unit is empty.  The machine stays in standby."), "{events}");
        crate::remove_test_dir(&dir);
    }

    /// `boot` over any processor: the IPL starts as power is applied, with no standby, and the
    /// run ends with the IPL that stops -- a power-off of the system's is such a stop.
    #[test]
    fn boot_ipls_at_power_up_and_ends_with_the_ipl() {
        let (chassis, req, dir) = chassis("boot", PowerUp::Ipl, AtPowerOff::Unplug);
        let first = FirstIpl { observers: Vec::new(), namers: Vec::new(), snapshot_at: None, resume: None };
        let message = crate::system::IplMessage::of(0x14e);
        let stop = StopInfo::of(crate::stops::Class::Guest, "GUEST POWERED OFF THE MACHINE");
        let mut cpu = Scripted { ends: vec![Ran::Reipl(Asked::System(message)), Ran::Stopped(stop)], asked: Vec::new(), firsts: 0 };
        let ended = operate(chassis, &req, first, &mut cpu);
        assert_eq!(ended.class, crate::stops::Class::Guest);
        assert_eq!(cpu.asked, [Asked::Boot, Asked::System(message)]);
        assert!(!events(&dir).contains("Standby:"), "a boot never stands by");
        crate::remove_test_dir(&dir);
    }

    /// The control panel's function 03 on a running machine is a new IPL at once, under `boot`
    /// as under `plugin`; the panel's power off ends a boot's run, as the operator's stop.
    #[test]
    fn function_03_starts_the_next_ipl_and_a_boots_power_off_ends_the_run() {
        let (chassis, req, dir) = chassis("fn03", PowerUp::Ipl, AtPowerOff::Unplug);
        let first = FirstIpl { observers: Vec::new(), namers: Vec::new(), snapshot_at: None, resume: None };
        let stop = StopInfo::of(crate::stops::Class::Operator, "the control panel's power off: the processor's power is removed");
        let mut cpu = Scripted { ends: vec![Ran::Reipl(Asked::Function03), Ran::Stopped(stop)], asked: Vec::new(), firsts: 0 };
        let ended = operate(chassis, &req, first, &mut cpu);
        assert_eq!(ended.class, crate::stops::Class::Operator);
        assert_eq!(cpu.asked, [Asked::Boot, Asked::Function03]);
        assert!(!events(&dir).contains("Standby:"), "a boot never stands by");
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn the_first_lines_say_what_an_ipl_type_d_reads_and_what_the_drive_holds() {
        let (empty, loaded) = (disc(None), disc(Some("/m/i.iso")));
        assert_eq!(load_source_line(IplType::B, &media(Some("/m/i.iso"), None)), None);
        assert_eq!(
            load_source_line(IplType::D, &media(Some("/m/i.iso"), None)).unwrap(),
            "IPL type D: the load source is the OPTICAL drive -- the licensed internal code comes from the disc /m/i.iso."
        );
        // a cartridge loaded: the tape unit is the load source, the disc media to read
        assert_eq!(
            load_source_line(IplType::D, &media(Some("/m/i.iso"), Some("/t/s.tap"))).unwrap(),
            "IPL type D: the load source is the TAPE unit -- the licensed internal code comes from the cartridge /t/s.tap. The \
             disc in the drive is media for the system to read."
        );
        // an empty optical drive is said by the disc's line
        assert_eq!(load_source_line(IplType::D, &media(None, None)), None);

        assert_eq!(disc_line(IplType::B, &media(Some("/m/i.iso"), None), &loaded, PowerUp::Ipl), Ok(format!("Disc in the drive: {}", loaded.describe())));
        // a boot that IPLs at once from an empty optical drive is refused; plugin waits for a disc
        assert_eq!(disc_line(IplType::D, &media(None, None), &empty, PowerUp::Ipl), Err(Refused(empty.missing())));
        assert_eq!(
            disc_line(IplType::D, &media(None, None), &empty, PowerUp::Standby).unwrap(),
            "No disc in the drive: a type D IPL needs one loaded before the power-on."
        );
        assert_eq!(
            disc_line(IplType::D, &media(None, Some("/t/s.tap")), &empty, PowerUp::Ipl).unwrap(),
            format!("No disc in the drive ({}): an IPL type D reads its licensed internal code from the SAVSYS tape /t/s.tap", empty.describe())
        );
        assert_eq!(
            disc_line(IplType::A, &media(None, None), &empty, PowerUp::Standby).unwrap(),
            format!("No disc in the drive ({}): an IPL type A reads its licensed internal code from the load source", empty.describe())
        );
    }
}
