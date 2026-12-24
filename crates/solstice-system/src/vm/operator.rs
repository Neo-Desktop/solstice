//! The operator's side of the chassis, whether or not the processor has power: what the front
//! panel's viewers, the control port's clients and the display stations' clients are told at an
//! IPL's start and end, and what the listeners and the panel's wire left to be said.  One path
//! for each fact, whichever processor runs the IPL.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::chassis::{Chassis, RunLog};
use crate::config::Keylock;
use crate::console::Deferred;
use crate::control::{Answer, Command, Inbound};
use crate::media::{MediaRequest, PanelFunction, PanelRequest};
use crate::feed::DiskFact;
use crate::printer::{Printer, Tally};
use crate::twinax::Lu;
use crate::panel::{ConsolePanels, FrontPanel, PanelLog};
use crate::run::Step;
use crate::service_processor::{self, Battery, Fields};
use crate::system::Ends;

/// The front panel's SRC display as an IPL holds it: the nine words and their history, and the
/// last code shown, which the stop and the heartbeat read.  It goes with the IPL.
#[derive(Clone, Debug, Default)]
pub struct IplPanel {
    pub front: FrontPanel,
    /// The last SRC on the panel: (step, words).
    pub last_src: Option<(u64, Vec<u32>)>,
}

impl IplPanel {
    pub fn new() -> IplPanel {
        IplPanel { front: FrontPanel::new(), last_src: None }
    }

    /// The SRC `words` the service processor took at `step`, logged through `log`: the
    /// control port's line for `Chassis::src_shown`.
    pub fn show(&mut self, log: &mut dyn PanelLog, step: Step, words: &[u32]) -> String {
        let line = self.front.show(log, step, words);
        self.last_src = Some((step.0, words.to_vec()));
        line
    }

    /// The panel's SRC cleared at `step`: the control port's line.
    pub fn clear(&mut self, log: &mut dyn PanelLog, step: Step) -> String {
        self.front.clear(log, step)
    }
}

/// What the battery clock did since it was last asked: the time-of-day writes that set it, and
/// the offset it stands at now.
pub(crate) struct BatteryHeard {
    pub(crate) set: Vec<Fields>,
    tracks_wall: bool,
    offset: i128,
}

impl Chassis {
    /// An IPL has the processor's power, and nothing more can refuse it: the front panel's
    /// notice is cleared and its state says booting, every display's clients are told an IPL is
    /// in progress, and the IPL is counted.  The guest's clock is shown afresh.
    pub(crate) fn ipl_powered(&mut self) {
        self.feed.notice(None);
        self.feed.state("booting", 0, None);
        self.tell_stations(crate::link::IPL_IN_PROGRESS);
        self.ipl_number += 1;
        self.clock_shown = None;
    }

    /// The guest's clock as the panel shows it: `offset`, the battery clock less the host's
    /// clock in time-of-day units, told the panel when it first stands and whenever it moves by
    /// a second or more (the clock's resolution).
    pub(crate) fn show_clock(&mut self, offset: i128) {
        if self.clock_shown.is_some_and(|shown| (shown - offset).abs() < crate::clock::TOD_HZ as i128) {
            return;
        }
        self.clock_shown = Some(offset);
        self.feed.clock(offset as f64 / crate::clock::TOD_HZ as f64);
    }

    /// What the battery clock did since it was last asked: its lines said, and the writes the
    /// system made to it, for [`Chassis::clock_set`] to take one by one.
    pub(crate) fn battery_heard(&mut self, battery: &Arc<Mutex<Battery>>) -> BatteryHeard {
        let (lines, set, tracks_wall, offset) = {
            let mut b = service_processor::hold(battery);
            (std::mem::take(&mut b.said), std::mem::take(&mut b.set), b.tracks_wall(), b.sp.tod_offset)
        };
        for line in lines {
            self.session.say(&line);
        }
        BatteryHeard { set, tracks_wall, offset }
    }

    /// The system's own time-of-day write (IPL Options, CHGSYSVAL QTIME) of `fields`, as
    /// `heard` found it: when the clock tracks the host's, the offset it set is the run's and is
    /// kept in the service processor's store.  Returns the CLOCK event's text: the time set, the
    /// offset it stands at now, the offset it stood at, and where it is kept.
    pub(crate) fn clock_set(&mut self, heard: &BatteryHeard, fields: Fields) -> String {
        let text = service_processor::clock_text(fields);
        let offset = heard.offset;
        if !heard.tracks_wall {
            return format!(
                "The system set the service processor's battery clock to {text}: it stands {} against the machine's time of day, this IPL's own under the pinned start.",
                service_processor::offset_text(offset)
            );
        }
        let was = self.battery_offset;
        self.battery_offset = offset;
        let kept = match (self.keep_battery(&text), offset == 0) {
            (Some(path), false) => format!("kept in {}", path.display()),
            (Some(path), true) => format!("on the host's clock; kept in {}", path.display()),
            (None, _) => "not kept: the store is not persisted".to_string(),
        };
        format!(
            "The system set the service processor's battery clock to {text}: it stands {} against the host's clock, was {}; {kept}.",
            service_processor::offset_text(offset),
            service_processor::offset_text(was)
        )
    }

    /// The IPL's processor power is gone: the control panel's selections are kept in the
    /// service processor's store (the system may have written the IPL type the next IPL takes),
    /// and when the run goes on (`Ends::Ipl`), every display's clients are told the system is
    /// powered off.
    pub(crate) fn ipl_unpowered(&mut self, ends: Ends) {
        self.keep_panel();
        if ends == Ends::Ipl {
            self.tell_stations("the system is powered off");
        }
    }

    /// An SRC display or clear the IPL's panel took (`line`, from [`IplPanel::show`] or
    /// [`IplPanel::clear`]): the control port's clients sent its line, and a code shown
    /// (`code`) posted to every display's clients, whose "System not available" prompt shows
    /// the last one.
    pub(crate) fn src_shown(&self, line: &str, code: Option<u32>) {
        if let Some(port) = self.panel.port.as_ref() {
            port.feed(line);
        }
        if let Some(code) = code {
            self.post_src(code);
        }
    }

    /// Printer `lu`'s fact on the panel: whether a writer holds it, its jobs and pages in the
    /// run.  The wire sends it only when it changed.
    pub(crate) fn show_printer(&self, lu: Lu, p: &Printer) {
        let run = self.printed.get(&lu).copied().unwrap_or_default() + p.tally;
        self.feed.printer(&p.name, &p.device, p.bound, run.jobs, run.pages, &p.folder.display().to_string());
    }

    /// Printer `lu`, its job closed with the IPL: its session gone, and what it printed added
    /// to the run's earlier IPLs' (each IPL's printers are its own).
    pub(crate) fn printer_closed(&mut self, lu: Lu, p: &mut Printer) {
        p.bound = false;
        *self.printed.entry(lu).or_default() += std::mem::take(&mut p.tally);
    }

    /// What the printers took and printed: the run's earlier IPLs' and this one's, `printers`.
    pub(crate) fn printed_with(&self, printers: &BTreeMap<Lu, Printer>) -> Tally {
        self.printed.values().copied().sum::<Tally>() + printers.values().map(|p| p.tally).sum()
    }

    /// The disk units' facts, for the front panel's viewers: each locked while its lock file
    /// stands.
    pub(crate) fn show_disks(&self, disks: &[DiskFact]) {
        self.panel.released(disks);
    }

    /// The disk units the chassis declares, as the front panel names them.
    pub(crate) fn declared_disks(&self) -> Vec<DiskFact> {
        crate::assets::dasd_image_paths(&self.config, &self.session.machine).units.into_iter().map(|d| DiskFact { image: d.image, model: d.unit }).collect()
    }

    /// What the drives hold, for the operator's commands and the front panel's viewers, at
    /// `steps`: `blocks` the optical disc's, `tape_declared` whether there is a tape unit.
    pub(crate) fn show_drives(&self, blocks: u64, steps: Step, tape_declared: bool) {
        self.drive.write_current(&self.feed, blocks, steps, tape_declared, self.optical_declared);
    }

    /// The control panel's selections as the service processor holds them, for the front
    /// panel's viewers: the wire sends them only when they changed, so an IPL type the system
    /// wrote reaches the viewers at the next look.
    pub(crate) fn show_panel(&self) {
        let (keylock, ipl_type) = self.panel_selections();
        self.feed.panel(keylock.name(), ipl_type.letter());
    }

    /// The run configuration banner, every machine's: the head ([`Chassis::banner_head`]),
    /// `first` (the machine's opening lines), the chassis's declaration, `boot` (the IPL's
    /// selection), `rest` (the machine's own), the end marker.
    pub(crate) fn banner(&mut self, first: Vec<String>, boot: Vec<String>, rest: Vec<String>) {
        let mut lines = self.banner_head();
        lines.extend(first);
        lines.extend(crate::config::banner_lines(&self.config, "chassis: "));
        lines.extend(boot);
        lines.extend(rest);
        lines.push("==== END RUN CONFIG ====".to_string());
        for line in lines {
            self.session.config_line(&line);
        }
    }

    /// The run configuration banner's head, every machine's: the marker, the command line, the
    /// program, the machine format, the working directory.
    pub(crate) fn banner_head(&self) -> Vec<String> {
        vec![
            "==== RUN CONFIG ====".to_string(),
            format!("cmdline: {}", self.origin),
            format!("program: {}", crate::version::line()),
            format!("format:  {} (the machine format chassis.toml declares)", crate::config::MACHINE_FORMAT),
            format!("cwd:     {}", std::env::current_dir().map_or("?".to_string(), |p| p.display().to_string())),
        ]
    }

    /// The front panel wire's fact echoes, said in the order the facts changed.
    pub(crate) fn say_echoes(&mut self) {
        for line in self.feed.take_echo() {
            self.session.say(&line);
        }
    }

    /// What the listeners' and the front panel's threads left to be said, said: the wire's fact
    /// echoes, then each listener's own lines as the console's panels narrate them, while no
    /// processor reads the displays' input.
    pub(crate) fn say_deferred(&mut self) {
        self.say_echoes();
        let mut said: Vec<(String, Deferred)> = Vec::new();
        for c in self.consoles.values() {
            said.extend(c.take_deferred().into_iter().map(|d| (c.name.clone(), d)));
        }
        let hidden = self.config.log.show_hidden_input;
        for (name, d) in said {
            match d {
                Deferred::Say(line) => self.session.say(&line),
                Deferred::LinkLine(line) => {
                    let station = (name != "0.0").then_some(name.as_str());
                    ConsolePanels::new(self.look.clone(), self.session.t0, station, hidden).link_line(&mut RunLog::unstepped(&mut self.session), &line);
                }
                // the keyboard is locked while the system is not available: nothing reads these
                Deferred::Operator(_) | Deferred::OperatorKey(_) => {}
            }
        }
    }
}

// -- the control port ---------------------------------------------------------------------------

/// What the operator's side asks of the machine behind the control panel: the running
/// processor's, or the chassis's own in standby ([`Standby`]), where there is none.
pub(crate) trait PanelMachine {
    fn chassis(&mut self) -> &mut Chassis;
    /// The step the machine stands at; `None` in standby.
    fn step(&self) -> Option<Step>;
    /// An event of the machine's at the step it stands at.
    fn event(&mut self, kind: &str, text: &str);
    /// A control panel function selected with Enter, delivered to the system: the operator's
    /// line, or why it was not.
    fn function(&mut self, f: PanelFunction) -> Result<String, PanelRefusal>;
    /// One key of the control panel pressed once, on a machine whose panel has keys of its
    /// own: the operator's line, or why not.
    fn key(&mut self, key: crate::media::PanelKey) -> Result<String, PanelRefusal> {
        Err(PanelRefusal::Machine(format!("key {}: this machine's control panel takes whole requests (keylock, ipl-type, ipl, power, cpfunction); it has no keys of its own", key.name())))
    }
    /// The keylock turned or an IPL type selected while the machine runs, on a machine whose
    /// control panel is a card's own (it acts on the card's panel): its line; `None` where the
    /// run's panel is the machine's.
    fn own_panel_selection(&mut self, _req: PanelRequest) -> Result<Option<String>, PanelRefusal> {
        Ok(None)
    }
    /// Function 03, start an IPL, with the keylock in manual: the operator's line, or why not.
    fn start_ipl(&mut self) -> Result<String, PanelRefusal>;
    /// The power button, off, with the keylock in manual: the operator's line, or why not.
    fn power_off(&mut self) -> Result<String, PanelRefusal>;
    /// The System/38's Load switch, with the system's power on: the function the rotary
    /// switches select, performed; the operator's line, or why not.
    fn load(&mut self) -> Result<String, PanelRefusal> {
        Err(PanelRefusal::Machine("the Load switch: this machine's panel has none".to_string()))
    }
    /// The System/38's utility power interrupted and back, with the system's power on: the
    /// power goes where it stands, and the Auto-IMPL follows when the panel allows it; the
    /// operator's line, or why not.
    fn power_fail(&mut self) -> Result<String, PanelRefusal> {
        Err(PanelRefusal::Machine("power fail: a utility power interruption is modelled on the System/38 only".to_string()))
    }
    /// A disc or a cartridge changed: the operator's line, or why it was not.
    fn media(&mut self, req: &MediaRequest) -> Result<String, PanelRefusal>;
    /// A snapshot or a problem package asked for, answered when it is taken or refused.
    fn save(&mut self, req: crate::snapshot::Request, answer: Answer);
    /// A report asked for, answered.
    fn report(&mut self, what: crate::control::Report, answer: Answer);
    /// The LAN port's cable pulled out of its wire (`down`) or plugged back in: the operator's
    /// line, or why not.
    fn link(&mut self, _down: bool) -> Result<String, PanelRefusal> {
        Err(PanelRefusal::Machine("this machine has no LAN port".to_string()))
    }
    /// The run asked to end: the machine stops; the answer's line.
    fn stop(&mut self) -> String;
}

/// What the control port's commands asked of the run that the caller acts on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Served {
    /// Commands taken.
    pub(crate) taken: u64,
    /// The power button, on, in standby: an IPL of the panel's type starts.
    pub(crate) power_on: bool,
    /// A client asked the run to end.
    pub(crate) stop: bool,
}

/// Why a control panel request or a media change was not performed: the operator's side's
/// refusals, whatever the machine, then the machine's own.  Its text is the operator's line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PanelRefusal {
    /// A service function needs a running processor.
    FunctionUnpowered,
    /// Function 03 needs the processor's power.
    StartIplUnpowered,
    /// Function 03 needs the keylock in manual.
    StartIplNotManual(Keylock),
    /// The power button, off, needs the keylock in manual.
    PowerOffNotManual(Keylock),
    /// In standby before a resume the panel's selections are the state's (named here).
    SelectionsResumed(String),
    /// In standby before a resume the drives hold what the state (named here) says.
    MediaResumed(String),
    /// The CISC system has not enabled the function.
    NotEnabled(solstice_machine_impi::sp::NotEnabled),
    /// The CISC processor has no bus to post the function on.
    NoBus,
    /// The CISC machine has a tape unit and no optical drive.
    NoOpticalDrive,
    /// The machine refused, in its own words.
    Machine(String),
}

impl std::fmt::Display for PanelRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PanelRefusal::FunctionUnpowered => write!(f, "panel service functions require a running physical processor"),
            PanelRefusal::StartIplUnpowered => write!(f, "control panel function 03 (start IPL) is not enabled: the processor has no power"),
            PanelRefusal::StartIplNotManual(k) => write!(f, "control panel function 03 (start IPL) is not enabled: the keylock is in {k}, not manual"),
            PanelRefusal::PowerOffNotManual(k) => write!(f, "control panel power off is not enabled: the keylock is in {k}, not manual"),
            PanelRefusal::SelectionsResumed(from) => {
                write!(f, "the control panel's selections are the resumed state's: the power-on resumes {from}; select once it runs")
            }
            PanelRefusal::MediaResumed(from) => {
                write!(f, "the drives hold what the resumed state says: the power-on resumes {from}; change the media once it runs")
            }
            PanelRefusal::NotEnabled(why) => write!(f, "{why}"),
            PanelRefusal::NoBus => write!(f, "the bus is not there"),
            PanelRefusal::NoOpticalDrive => write!(f, "the CISC machine has no optical drive"),
            PanelRefusal::Machine(why) => write!(f, "{why}"),
        }
    }
}

impl From<solstice_machine_impi::sp::NotEnabled> for PanelRefusal {
    fn from(why: solstice_machine_impi::sp::NotEnabled) -> Self {
        PanelRefusal::NotEnabled(why)
    }
}

impl From<solstice_machine_impi::service_side::PressRefused> for PanelRefusal {
    fn from(why: solstice_machine_impi::service_side::PressRefused) -> Self {
        match why {
            solstice_machine_impi::service_side::PressRefused::NotEnabled(n) => PanelRefusal::NotEnabled(n),
            solstice_machine_impi::service_side::PressRefused::NotYet(n) => PanelRefusal::Machine(n.to_string()),
            solstice_machine_impi::service_side::PressRefused::Panel(why) => PanelRefusal::Machine(why),
            why @ solstice_machine_impi::service_side::PressRefused::NoKeys => PanelRefusal::Machine(format!("key: {why}")),
        }
    }
}

impl From<crate::system::Refused> for PanelRefusal {
    fn from(why: crate::system::Refused) -> Self {
        PanelRefusal::Machine(why.0)
    }
}

/// The operator event's text: `text` at the step the machine stands at, or in standby.
fn operator_text(text: &str, step: Option<Step>) -> String {
    match step {
        Some(step) => format!("Operator: {text}  (step {step})"),
        None => format!("Operator: {text}  (standby)"),
    }
}

/// An operator event of the machine's.
fn operator(machine: &mut dyn PanelMachine, text: &str) {
    let text = operator_text(text, machine.step());
    machine.event("OPERATOR", &text);
}

impl Chassis {
    /// The control port's clients' commands, taken and answered, one path for every machine
    /// and for standby: the control panel's requests performed on the service processor's
    /// panel (the selections kept and shown; function 03 and power off only with the keylock
    /// in manual), a disc or a cartridge changed, a save or a report asked of the machine, a
    /// stop.  Each is an OPERATOR event at the step the machine stands at.
    pub(crate) fn serve(machine: &mut dyn PanelMachine) -> Served {
        let mut served = Served::default();
        let Some(port) = machine.chassis().panel.port.clone() else { return served };
        for Inbound { command, answer } in port.take() {
            served.taken += 1;
            answer.taken();
            match command {
                Command::Panel(req) => {
                    let outcome = panel_request(machine, req);
                    served.power_on |= req == PanelRequest::PowerOn && machine.step().is_none() && outcome.is_ok();
                    answer.outcome(outcome.map_err(|why| why.to_string()));
                }
                Command::Media(req) => {
                    let outcome = machine.media(&req).map_err(|why| req.failed(&why.to_string()));
                    let line = match &outcome {
                        Ok(line) | Err(line) => line.clone(),
                    };
                    operator(machine, &line);
                    answer.outcome(outcome.map(|line| vec![line]));
                }
                Command::Save(req) => machine.save(req, answer),
                Command::Report(what) => machine.report(what, answer),
                Command::Link { down } => {
                    let outcome = machine.link(down);
                    let line = match &outcome {
                        Ok(line) => line.clone(),
                        Err(why) => format!("the LAN port's cable: {why}"),
                    };
                    operator(machine, &line);
                    answer.outcome(outcome.map(|line| vec![line]).map_err(|why| why.to_string()));
                }
                Command::Stop => {
                    served.stop = true;
                    let line = machine.stop();
                    answer.done(&[line], Default::default());
                }
            }
        }
        served
    }
}

/// A request of the control panel's: the selections it names made on the service processor's
/// panel, kept and shown, then what it asks of the machine.  What it said, or why it was refused
/// (said too).
fn panel_request(machine: &mut dyn PanelMachine, req: PanelRequest) -> Result<Vec<String>, PanelRefusal> {
    if machine.chassis().s38.is_some() {
        return s38_request(machine, req);
    }
    // in standby before a resume the panel's selections are the state's (`plugin --resume`)
    if let (None, Some(from), PanelRequest::Keylock(_) | PanelRequest::IplType(_) | PanelRequest::StartIpl { .. }) = (machine.step(), &machine.chassis().resume_pending, req) {
        let refused = PanelRefusal::SelectionsResumed(from.clone());
        operator(machine, &refused.to_string());
        return Err(refused);
    }
    // on a running machine whose panel is a card's own, the selection is made at that panel
    // first (or refused, and the run's panel keeps what it had)
    let mut own = None;
    if let (Some(_), PanelRequest::Keylock(_) | PanelRequest::IplType(_)) = (machine.step(), req) {
        match machine.own_panel_selection(req) {
            Ok(line) => own = line,
            Err(why) => {
                operator(machine, &why.to_string());
                return Err(why);
            }
        }
    }
    let mut said = super::panel_select(&mut machine.chassis().service_processor(), req);
    said.extend(own);
    for line in &said {
        operator(machine, line);
    }
    let chassis = machine.chassis();
    chassis.keep_panel();
    chassis.show_panel();
    let (keylock, ipl_type) = chassis.panel_selections();
    let manual = keylock == Keylock::Manual;
    let powered = machine.step().is_some();
    let outcome = match req {
        PanelRequest::Keylock(_) | PanelRequest::IplType(_) => return Ok(said),
        PanelRequest::CpFunction(_) if !powered => Err(PanelRefusal::FunctionUnpowered),
        PanelRequest::CpFunction(f) => machine.function(f),
        PanelRequest::StartIpl { .. } if !powered => Err(PanelRefusal::StartIplUnpowered),
        PanelRequest::StartIpl { .. } if !manual => Err(PanelRefusal::StartIplNotManual(keylock)),
        PanelRequest::StartIpl { .. } => machine.start_ipl(),
        PanelRequest::PowerOn if !powered => Ok(format!("control panel power on: IPL type {ipl_type}, keylock {keylock}")),
        PanelRequest::PowerOn => Ok("control panel power on: the processor's power is on already".to_string()),
        PanelRequest::PowerOff if !powered => Ok("control panel power off: the processor has no power".to_string()),
        PanelRequest::PowerOff if !manual => Err(PanelRefusal::PowerOffNotManual(keylock)),
        PanelRequest::PowerOff => machine.power_off(),
        // the Unit Emergency switch asks no keylock
        PanelRequest::EmergencyOff if !powered => Ok("unit emergency off: the processor has no power".to_string()),
        PanelRequest::EmergencyOff => machine.power_off(),
        PanelRequest::Key(k) if !powered => Err(PanelRefusal::Machine(format!("key {}: the system's power is off (power on is the power switch pressed up)", k.name()))),
        PanelRequest::Key(k) => machine.key(k),
        // the System/38's controls: an AS/400's panel has none
        PanelRequest::Switches { .. } | PanelRequest::Load | PanelRequest::AutoImpl(_) => Err(PanelRefusal::Machine(
            "the rotary switches, Load and the Auto-IMPL switch are a System/38's operator/service panel's; this machine's control panel has a keylock (keylock), an IPL type (ipl-type) and function 03 (ipl)".to_string(),
        )),
        PanelRequest::PowerFail => Err(PanelRefusal::Machine("power fail: a utility power interruption is modelled on the System/38 only".to_string())),
    };
    let line = match &outcome {
        Ok(line) => line.clone(),
        Err(why) => why.to_string(),
    };
    operator(machine, &line);
    outcome?;
    said.push(line);
    Ok(said)
}

/// The test Load at these switches has the panel show itself: the Lamp Test (3B) or Present
/// Fault/Search (38).
fn panel_test(s: &crate::config::RotarySwitches) -> Option<crate::s38_panel::PanelTest> {
    use crate::s38_panel::{fault_search, lamp_test, PanelTest};
    if lamp_test(s) {
        Some(PanelTest::Lamp)
    } else if fault_search(s) {
        Some(PanelTest::FaultSearch)
    } else {
        None
    }
}

/// A request of a System/38's operator/service panel: the switches set (the rotary switches and
/// the maintenance mode switch, the Auto-IMPL switch), the utility power interrupted, Load
/// pressed (with the system's power on, but for the Lamp Test and Present Fault/Search, which are
/// the panel's own; ignored with both rotary switches at 0 Normal), Power On (an IMPL of the
/// switches' kind, from standby), the power removed.  The AS/400's keylock, IPL type, function 03
/// and service functions are refused, naming the S/38's controls.  What it said, or why it was
/// refused (said too).
fn s38_request(machine: &mut dyn PanelMachine, req: PanelRequest) -> Result<Vec<String>, PanelRefusal> {
    const CONTROLS: &str = "its controls are the rotary switches and the maintenance mode switch (switches), Load (load) and Power On (power)";
    let powered = machine.step().is_some();
    let no = |what: &str| Err(PanelRefusal::Machine(format!("{what}: the System/38's operator/service panel has none; {CONTROLS}")));
    let outcome = match req {
        PanelRequest::Keylock(_) => no("keylock"),
        PanelRequest::IplType(_) => no("ipl-type (an IPL type selector)"),
        PanelRequest::StartIpl { .. } => no("ipl (function 03, start IPL)"),
        PanelRequest::CpFunction(_) => no("cpfunction (control panel functions)"),
        PanelRequest::Key(_) => no("key (the keys of a control panel)"),
        PanelRequest::Switches { left, right, maintenance } => {
            let chassis = machine.chassis();
            let line = chassis.s38.as_mut().map(|p| {
                let ended = p.set_switches(left, right, maintenance);
                (format!("rotary switches set: {}{}", p.switches_text(), ended.map_or_else(String::new, |t| format!("; {} ends", t.name()))), p.fact())
            });
            let (line, fact) = line.unwrap_or_default();
            chassis.feed.publish(&fact, false);
            Ok(line)
        }
        // the Lamp Test and Present Fault/Search need the control supply only: the panel's own,
        // with the power on or off
        PanelRequest::Load if machine.chassis().s38.as_ref().is_some_and(|p| panel_test(&p.switches).is_some()) => {
            let chassis = machine.chassis();
            let said = chassis.s38.as_mut().map(|p| {
                let test = panel_test(&p.switches);
                let again = p.test.is_some() && p.test == test;
                p.test = test;
                let said = match test {
                    Some(crate::s38_panel::PanelTest::FaultSearch) if again => {
                        "Load, left 3 (Enable), right 8 (Present Fault/Search): every fault is shown already (condition indicators 10-15 on)"
                    }
                    Some(crate::s38_panel::PanelTest::FaultSearch) => {
                        "Load, left 3 (Enable), right 8 (Present Fault/Search): no power fault is recorded: condition indicators 10-15 are on, every fault shown, until a rotary switch is turned"
                    }
                    _ => "Load, left 3 (Enable), right B (Lamp Test): every light is on until a rotary switch is turned",
                };
                (said.to_string(), p.fact())
            });
            let (said, fact) = said.unwrap_or_default();
            chassis.feed.publish(&fact, false);
            Ok(said)
        }
        PanelRequest::Load if !powered => Err(PanelRefusal::Machine("Load: the system's power is off (Power On starts the IMPL the rotary switches select)".to_string())),
        PanelRequest::Load if machine.chassis().s38.as_ref().is_some_and(|p| p.switches.left == 0 && p.switches.right == 0) => {
            Ok("Load: ignored, both rotary switches are at 0 Normal".to_string())
        }
        PanelRequest::Load => machine.load(),
        PanelRequest::PowerOn if !powered => {
            Ok(format!("Power On: the IMPL the rotary switches select ({})", machine.chassis().s38.as_ref().map_or_else(String::new, |p| p.switches_text())))
        }
        PanelRequest::PowerOn => Ok("Power On: the system's power is on already (Load performs the switches' function)".to_string()),
        PanelRequest::PowerOff if !powered => Ok("power off: the system has no power".to_string()),
        PanelRequest::PowerOff => machine.power_off(),
        PanelRequest::EmergencyOff => Err(PanelRefusal::Machine("the unit emergency switch: this machine's panel has none".to_string())),
        // the switch is the panel's own: the machine reads it when the power returns
        PanelRequest::AutoImpl(on) => {
            let chassis = machine.chassis();
            let fact = chassis.s38.as_mut().map(|p| {
                let disabled = !on && p.auto_impl_enabled;
                p.set_auto_impl(on);
                (disabled, p.fact())
            });
            let (disabled, fact) = fact.unwrap_or_default();
            chassis.feed.publish(&fact, false);
            Ok(match (on, disabled) {
                (true, _) => "Auto-IMPL switch on: the system IMPLs by itself when the power returns after an interruption, unless the machine has disabled the function since its last IMPL".to_string(),
                (false, true) => "Auto-IMPL switch off: the machine's Auto-IMPL function is disabled".to_string(),
                (false, false) => "Auto-IMPL switch off".to_string(),
            })
        }
        PanelRequest::PowerFail if !powered => Ok("power fail: the system has no power, so nothing is interrupted (Power On starts it)".to_string()),
        PanelRequest::PowerFail => machine.power_fail(),
    };
    let line = match &outcome {
        Ok(line) => line.clone(),
        Err(why) => why.to_string(),
    };
    operator(machine, &line);
    outcome.map(|line| vec![line])
}

/// The machine behind the control panel in standby: the chassis's own, with no processor.
pub(crate) struct Standby<'c>(pub(crate) &'c mut Chassis);

impl PanelMachine for Standby<'_> {
    fn chassis(&mut self) -> &mut Chassis {
        self.0
    }

    fn step(&self) -> Option<Step> {
        None
    }

    fn event(&mut self, kind: &str, text: &str) {
        self.0.session.run_event(kind, text);
    }

    fn function(&mut self, _: PanelFunction) -> Result<String, PanelRefusal> {
        Err(PanelRefusal::FunctionUnpowered)
    }

    fn start_ipl(&mut self) -> Result<String, PanelRefusal> {
        Err(PanelRefusal::StartIplUnpowered)
    }

    fn power_off(&mut self) -> Result<String, PanelRefusal> {
        Ok("control panel power off: the processor has no power".to_string())
    }

    /// The drive holds it for the next IPL, and says so.  A System/38's diskettes go into the
    /// drive in standby as into a stopped machine's (`crate::s38::standby_diskettes`).
    fn media(&mut self, req: &MediaRequest) -> Result<String, PanelRefusal> {
        let c = &mut *self.0;
        if let Some(from) = &c.resume_pending {
            return Err(PanelRefusal::MediaResumed(from.clone()));
        }
        if let MediaRequest::Diskettes { location, files } = req {
            if c.config.machine.image == solstice_environment::cisc::ImageKind::S38 {
                return crate::s38::standby_diskettes(c, *location, files).map_err(PanelRefusal::Machine);
            }
        }
        let outcome = c.drive.change(req, c.tape_declared, c.optical_block_size);
        c.show_drives(c.drive.media.blocks(c.optical_block_size), Step(0), c.tape_declared);
        Ok(outcome?)
    }

    fn save(&mut self, req: crate::snapshot::Request, answer: Answer) {
        let what = if req.kind == crate::snapshot::Kind::Panic { "package" } else { "save" };
        answer.refused(&format!("the processor has no power: there is no machine state to {what}"));
    }

    fn report(&mut self, what: crate::control::Report, answer: Answer) {
        answer.refused(&format!("report {}: the processor has no power", what.name()));
    }

    fn stop(&mut self) -> String {
        "the run ends: the machine is in standby, with no state to lose".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{IplType, Keylock};
    use crate::link;
    use crate::panel::ScreenText;
    use std::path::PathBuf;

    /// A run on a fresh machine directory, not plugged in, with the console's link listening on
    /// a port the host picks.
    fn linked(name: &str) -> (Chassis, PathBuf) {
        let dir = std::env::temp_dir().join(format!("solstice-operator-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::assets::init(&dir.display().to_string(), &crate::assets::InitRequest::default()).unwrap();
        let session = crate::session::open_session(&dir, crate::session::TerminalMode::Trace, true, false, Box::new(std::io::sink())).unwrap();
        let vm = crate::vm::VirtualMachine::open(&dir).unwrap();
        let look = ScreenText::from_profile(solstice_media::profile::default()).unwrap();
        let mut chassis = Chassis::new(vm.declaration, session, "test", look);
        chassis.service_processor().declare_panel(Some(Keylock::Manual.code()), Some(IplType::B.code()));
        let addresses = chassis.config.listen.addresses.clone();
        let mut con = crate::console::Console::new("0.0", Some(crate::twinax::Endpoint { addresses, port: 0 }), None, chassis.shared.clone());
        con.start(Some(solstice_devices::stations::DEFAULT)).unwrap();
        chassis.consoles.insert(crate::twinax::Lu::CONSOLE, con);
        (chassis, dir)
    }

    fn close(chassis: Chassis, dir: PathBuf) {
        for c in chassis.consoles.values() {
            c.close();
        }
        drop(chassis);
        crate::remove_test_dir(&dir);
    }

    /// At an IPL's start the console's client is shown that an IPL is in progress, the front
    /// panel says booting with no notice, and the IPL is counted; at its end the client is shown
    /// that the system is powered off.
    #[test]
    fn the_stations_are_told_an_ipl_is_in_progress_at_its_start_and_powered_off_at_its_end() {
        let (mut chassis, dir) = linked("notices");
        let link = chassis.consoles[&crate::twinax::Lu::CONSOLE].link.clone().unwrap();
        let client = link::tests::Client::new(link.port(), &[link.terminal_type().unwrap_or("IBM-3477-FC")], false);
        assert!(link::tests::wait_for(|| link.clients() == 1), "the client attaches");
        chassis.feed.notice(Some("no disc."));
        chassis.ipl_powered();
        let shown = link::build_placeholder(crate::link::IPL_IN_PROGRESS);
        assert!(link::tests::wait_for(|| client.records().contains(&shown)), "{:?}", client.records());
        assert_eq!(chassis.ipl_number, 1);
        let facts = chassis.feed.current();
        assert!(facts.iter().any(|l| l.starts_with("MACHINE| state booting 0 ")), "{facts:?}");
        assert!(!facts.iter().any(|l| l.starts_with("MACHINE| notice no disc.")), "{facts:?}");
        chassis.ipl_unpowered(Ends::Ipl);
        let off = link::build_placeholder("the system is powered off");
        assert!(link::tests::wait_for(|| client.records().contains(&off)), "{:?}", client.records());
        let kept = crate::chassis::read_panel(&crate::assets::nv_store(&dir)).unwrap();
        assert_eq!(kept, Some(crate::chassis::PanelSelection { keylock: Keylock::Manual, ipl_type: IplType::B }), "the panel is kept at the IPL's end");
        close(chassis, dir);
    }

    /// The system's time-of-day write an hour ahead of the host's clock: the battery clock's
    /// offset is the run's and kept in the store, its CLOCK text says so, and the panel shows the
    /// guest's clock once per second of change.
    #[test]
    fn a_time_of_day_write_sets_the_offset_the_chassis_keeps_and_shows() {
        use solstice_machine_ppcas::machine::BatteryClock;
        let (mut chassis, dir) = linked("clock");
        chassis.feed.echo(true);
        chassis.feed.take_echo();
        let hz = crate::clock::TOD_HZ as i128;
        let now = crate::clock::tod_units(crate::clock::host_now());
        let battery = Battery::new(service_processor::ServiceProcessor::new(true, ""), true, now as u64, 0).shared();
        let ahead = service_processor::fields(crate::clock::tod_moment(now + 3600 * hz));
        let (w4, w8) = ahead.tod_ack_words();
        let read = service_processor::hold(&battery).before(service_processor::CE_TOD_WRITE, w4, w8, 0);
        assert_eq!(read.map(|f| (f.hour, f.minute)), Some((ahead.hour, ahead.minute)), "the clock answers what was written");
        let heard = chassis.battery_heard(&battery);
        assert_eq!(heard.set.len(), 1);
        let text = chassis.clock_set(&heard, heard.set[0]);
        assert!(text.starts_with(&format!("The system set the service processor's battery clock to {}: it stands +3", service_processor::clock_text(ahead))), "{text}");
        assert!(text.contains("was +0.000 s; kept in "), "{text}");
        assert!((chassis.battery_offset - 3600 * hz).abs() < 2 * hz, "{}", chassis.battery_offset);
        assert_eq!(chassis.nv.load_battery().unwrap(), Some(chassis.battery_offset), "kept in the store");
        let offset = service_processor::hold(&battery).guest_minus_host(0).unwrap();
        chassis.show_clock(offset);
        chassis.show_clock(offset + hz / 2);
        let echoes = chassis.feed.take_echo();
        assert_eq!(echoes.len(), 1, "{echoes:?}");
        assert!(echoes[0].starts_with("MACHINE| clock offset +3"), "{echoes:?}");
        chassis.show_clock(offset + 2 * hz);
        assert_eq!(chassis.feed.take_echo().len(), 1, "a second or more moves it");
        close(chassis, dir);
    }

    /// An IPL's panel keeps the last SRC it showed, and the SRC reaches the displays' clients
    /// through the chassis: the console's prompt is redrawn with the code.
    #[test]
    fn an_src_shown_is_the_ipls_last_and_reaches_the_stations() {
        struct Quiet;
        impl PanelLog for Quiet {
            fn event(&mut self, _: &str, _: &str) {}
            fn say(&mut self, _: &str) {}
            fn note_panel(&mut self, _: &str) {}
        }
        let (mut chassis, dir) = linked("src");
        chassis.ipl_powered();
        let link = chassis.consoles[&crate::twinax::Lu::CONSOLE].link.clone().unwrap();
        let client = link::tests::Client::new(link.port(), &[link.terminal_type().unwrap_or("IBM-3477-FC")], false);
        assert!(link::tests::wait_for(|| link.clients() == 1), "the client attaches");
        let mut panel = IplPanel::new();
        let line = panel.show(&mut Quiet, Step(7), &[0xC6004031, 0x10]);
        chassis.src_shown(&line, Some(0xC6004031));
        assert_eq!(panel.last_src, Some((7, vec![0xC6004031, 0x10])));
        let before = client.records().len();
        assert!(link::tests::wait_for(|| client.records().len() > before), "the prompt redrawn with the code");
        let cleared = panel.clear(&mut Quiet, Step(8));
        chassis.src_shown(&cleared, None);
        assert_eq!(panel.last_src.as_ref().map(|s| s.0), Some(7), "a clear leaves the last code shown");
        close(chassis, dir);
    }

    /// A machine that runs no instruction, standing at step 42: each request of the machine's
    /// is noted and answered as the script says.
    struct Scripted<'c> {
        chassis: &'c mut Chassis,
        asked: Vec<String>,
    }

    impl PanelMachine for Scripted<'_> {
        fn chassis(&mut self) -> &mut Chassis {
            self.chassis
        }
        fn step(&self) -> Option<Step> {
            Some(Step(42))
        }
        fn event(&mut self, kind: &str, text: &str) {
            self.chassis.session.event(Step(42), kind, text, None, "machine");
        }
        fn function(&mut self, f: PanelFunction) -> Result<String, PanelRefusal> {
            self.asked.push(format!("function {f}"));
            Ok(format!("function {f} delivered"))
        }
        fn start_ipl(&mut self) -> Result<String, PanelRefusal> {
            self.asked.push("start IPL".into());
            Ok("the IPL starts".into())
        }
        fn power_off(&mut self) -> Result<String, PanelRefusal> {
            self.asked.push("power off".into());
            Err(PanelRefusal::Machine("the power stays on".into()))
        }
        fn media(&mut self, _: &MediaRequest) -> Result<String, PanelRefusal> {
            self.asked.push("media".into());
            Err(PanelRefusal::Machine("no such unit".into()))
        }
        fn save(&mut self, _: crate::snapshot::Request, answer: Answer) {
            self.asked.push("save".into());
            answer.refused("not saved");
        }
        fn report(&mut self, what: crate::control::Report, answer: Answer) {
            self.asked.push(format!("report {}", what.name()));
            answer.done(&["reported".to_string()], Default::default());
        }
        fn stop(&mut self) -> String {
            self.asked.push("stop".into());
            "stopping".into()
        }
        fn load(&mut self) -> Result<String, PanelRefusal> {
            self.asked.push("load".into());
            Ok("loaded".into())
        }
        fn power_fail(&mut self) -> Result<String, PanelRefusal> {
            self.asked.push("power fail".into());
            Ok("the power fails".into())
        }
    }

    /// A System/38's panel on the control port: the AS/400's keylock, IPL type, function 03 and
    /// service functions refused, naming its controls; the switches set and shown; Load asked
    /// of the machine, and ignored with both switches at 0 Normal; Power On ignored with the
    /// power on.
    #[test]
    fn a_system_38s_panel_takes_its_switches_and_load_and_refuses_the_keylock() {
        use crate::control::{ask_once, Ask};
        let (mut chassis, dir) = linked("s38");
        chassis.s38 = Some(crate::s38_panel::S38Panel::new("00".parse().unwrap()));
        let session = crate::session::current(&dir).unwrap();
        chassis.panel.port = Some(crate::feed::PanelPort::open(Some((&crate::config::Listen::default(), &session.join(crate::feed::PORT_FILE))), &dir, &mut |_| {}));
        let machine = dir.clone();
        let operator = std::thread::spawn(move || {
            let ask = |a: Ask| ask_once(&machine, &a, std::time::Duration::from_secs(5)).unwrap();
            let r = ask(Ask::Panel(PanelRequest::Keylock(Keylock::Normal)));
            assert_eq!(
                r.error.as_deref(),
                Some("keylock: the System/38's operator/service panel has none; its controls are the rotary switches and the maintenance mode switch (switches), Load (load) and Power On (power)")
            );
            for refused in [Ask::Panel(PanelRequest::IplType(IplType::A)), Ask::Panel(PanelRequest::StartIpl { ipl_type: None, keylock: None }), Ask::Panel(PanelRequest::CpFunction(crate::media::PanelFunction::try_from(21).unwrap()))] {
                assert!(ask(refused).error.is_some_and(|e| e.contains("has none")));
            }
            assert_eq!(ask(Ask::Panel(PanelRequest::Load)).said, ["Load: ignored, both rotary switches are at 0 Normal"]);
            let r = ask(Ask::Panel(PanelRequest::Switches { left: Some(6), right: None, maintenance: Some(true) }));
            assert_eq!(r.said, ["rotary switches set: left 6 (CPU Stop), right 0 (Normal), maintenance mode on"]);
            assert_eq!(ask(Ask::Panel(PanelRequest::Load)).said, ["loaded"]);
            assert_eq!(ask(Ask::Panel(PanelRequest::PowerOn)).said, ["Power On: the system's power is on already (Load performs the switches' function)"]);
            // the Lamp Test is the panel's own: the machine is not asked, and a rotary switch ends it
            ask(Ask::Panel(PanelRequest::Switches { left: Some(3), right: Some(0xB), maintenance: None }));
            assert_eq!(ask(Ask::Panel(PanelRequest::Load)).said, ["Load, left 3 (Enable), right B (Lamp Test): every light is on until a rotary switch is turned"]);
            let r = ask(Ask::Panel(PanelRequest::Switches { left: None, right: None, maintenance: Some(false) }));
            assert_eq!(r.said, ["rotary switches set: left 3 (Enable), right B (Lamp Test), maintenance mode off"]);
            let r = ask(Ask::Panel(PanelRequest::Switches { left: Some(6), right: Some(0), maintenance: None }));
            assert_eq!(r.said, ["rotary switches set: left 6 (CPU Stop), right 0 (Normal), maintenance mode off; the lamp test ends"]);
            // so is Present Fault/Search: no fault recorded, so the first Load has shown them all
            ask(Ask::Panel(PanelRequest::Switches { left: Some(3), right: Some(8), maintenance: None }));
            let said = ask(Ask::Panel(PanelRequest::Load)).said;
            assert!(said[0].starts_with("Load, left 3 (Enable), right 8 (Present Fault/Search): no power fault is recorded"), "{said:?}");
            let said = ask(Ask::Panel(PanelRequest::Load)).said;
            assert!(said[0].ends_with("every fault is shown already (condition indicators 10-15 on)"), "{said:?}");
            let r = ask(Ask::Panel(PanelRequest::Switches { left: Some(0), right: Some(0), maintenance: None }));
            assert_eq!(r.said, ["rotary switches set: left 0 (Normal), right 0 (Normal), maintenance mode off; the fault search ends"]);
            // the Auto-IMPL switch is the panel's own; the utility power's failure is the machine's
            let r = ask(Ask::Panel(PanelRequest::AutoImpl(true)));
            assert!(r.said[0].starts_with("Auto-IMPL switch on: the system IMPLs by itself"), "{r:?}");
            assert_eq!(ask(Ask::Panel(PanelRequest::AutoImpl(false))).said, ["Auto-IMPL switch off"]);
            assert_eq!(ask(Ask::Panel(PanelRequest::PowerFail)).said, ["the power fails"]);
            assert_eq!(ask(Ask::Panel(PanelRequest::PowerOff)).error.as_deref(), Some("the power stays on"));
        });
        let mut scripted = Scripted { chassis: &mut chassis, asked: Vec::new() };
        while !operator.is_finished() {
            Chassis::serve(&mut scripted);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        operator.join().unwrap();
        assert_eq!(scripted.asked, ["load", "power fail", "power off"], "the machine is asked only Load, the power's failure and power off");
        close(chassis, dir);
    }

    /// The control port's one dispatcher over a running machine: every command's arm, the
    /// selections made and kept, the keylock checked before function 03 and power off, the
    /// machine asked only what is its own, each line an OPERATOR event at the machine's step.
    #[test]
    fn serve_takes_every_command_for_a_running_machine() {
        use crate::control::{ask_once, Ask};
        let (mut chassis, dir) = linked("serve");
        let session = crate::session::current(&dir).unwrap();
        chassis.panel.port = Some(crate::feed::PanelPort::open(Some((&crate::config::Listen::default(), &session.join(crate::feed::PORT_FILE))), &dir, &mut |_| {}));
        let machine = dir.clone();
        let operator = std::thread::spawn(move || {
            let ask = |a: Ask| ask_once(&machine, &a, std::time::Duration::from_secs(5)).unwrap();
            let r = ask(Ask::Panel(PanelRequest::Keylock(Keylock::Normal)));
            assert_eq!(r.said, ["keylock turned to normal (was manual); the system sees it at its next read of the panel"]);
            let r = ask(Ask::Panel(PanelRequest::StartIpl { ipl_type: None, keylock: None }));
            assert_eq!(r.error.as_deref(), Some("control panel function 03 (start IPL) is not enabled: the keylock is in normal, not manual"));
            let r = ask(Ask::Panel(PanelRequest::PowerOff));
            assert_eq!(r.error.as_deref(), Some("control panel power off is not enabled: the keylock is in normal, not manual"));
            let r = ask(Ask::Panel(PanelRequest::StartIpl { ipl_type: Some(IplType::A), keylock: Some(Keylock::Manual) }));
            assert_eq!(r.said.last().map(String::as_str), Some("the IPL starts"), "{r:?}");
            assert_eq!(r.said.len(), 3, "the position and the type selected first: {r:?}");
            assert_eq!(ask(Ask::Panel(PanelRequest::PowerOff)).error.as_deref(), Some("the power stays on"));
            let r = ask(Ask::Panel(PanelRequest::PowerOn));
            assert_eq!(r.said, ["control panel power on: the processor's power is on already"]);
            let r = ask(Ask::Panel(PanelRequest::CpFunction(crate::media::PanelFunction::try_from(21).unwrap())));
            assert!(r.ok && r.said[0].starts_with("function "), "{r:?}");
            let r = ask(Ask::Panel(PanelRequest::Key(crate::media::PanelKey::Enter)));
            assert!(r.error.as_deref().is_some_and(|e| e.contains("no keys of its own")), "a panel without keys says so: {r:?}");
            let r = ask(Ask::Eject(crate::media::Unit::Optical));
            assert!(r.error.as_deref().is_some_and(|e| e.contains("no such unit")), "{r:?}");
            assert_eq!(ask(Ask::Snapshot { reason: String::new(), stop: false }).error.as_deref(), Some("not saved"));
            assert_eq!(ask(Ask::Report { what: crate::control::Report::Tasks }).said, ["reported"]);
            assert!(ask(Ask::Stop).ok);
        });
        let mut scripted = Scripted { chassis: &mut chassis, asked: Vec::new() };
        let mut served = Served::default();
        while !operator.is_finished() {
            let s = Chassis::serve(&mut scripted);
            served.taken += s.taken;
            served.stop |= s.stop;
            served.power_on |= s.power_on;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        operator.join().unwrap();
        assert_eq!((served.taken, served.stop, served.power_on), (12, true, false), "power on runs nothing while the processor has power");
        let asked = scripted.asked.clone();
        assert_eq!(asked[..2], ["start IPL", "power off"], "the keylock refused the first two: {asked:?}");
        assert_eq!(asked[2..], ["function 21", "media", "save", "report tasks", "stop"]);
        assert_eq!(chassis.panel_selections(), (Keylock::Manual, IplType::A));
        let events = std::fs::read_to_string(session.join("events.jsonl")).unwrap();
        for text in [
            "Operator: keylock turned to normal (was manual); the system sees it at its next read of the panel  (step 42)",
            "Operator: control panel function 03 (start IPL) is not enabled: the keylock is in normal, not manual  (step 42)",
            "Operator: the IPL starts  (step 42)",
            "Operator: control panel power on: the processor's power is on already  (step 42)",
        ] {
            assert!(events.contains(text), "{text}\n{events}");
        }
        chassis.panel.close();
        close(chassis, dir);
    }

    /// The front panel follows the service processor's panel: an IPL type the system writes
    /// mid-IPL is sent, and echoed into the trace, once, at the next look; a look with nothing
    /// changed sends nothing.
    #[test]
    fn the_panel_follows_an_ipl_type_the_system_writes() {
        let (chassis, dir) = linked("follows");
        chassis.feed.echo(true);
        chassis.feed.take_echo();
        chassis.show_panel();
        assert_eq!(chassis.feed.take_echo(), ["MACHINE| panel keylock manual ipl B"]);
        chassis.show_panel();
        assert!(chassis.feed.take_echo().is_empty(), "nothing changed");
        // the system writes the next IPL's type: 0x84C selects A
        let answer = chassis.service_processor().send(solstice_sp::CeMessage { typ: 0x84c, w4: 0, w8: 0 }, 0, 0);
        assert!(matches!(answer, solstice_sp::Answer::Performed { .. }), "{answer:?}");
        for _ in 0..3 {
            chassis.show_panel();
        }
        assert_eq!(chassis.feed.take_echo(), ["MACHINE| panel keylock manual ipl A"], "once, at the next look");
        assert!(chassis.feed.current().contains(&"MACHINE| panel keylock manual ipl A".to_string()));
        close(chassis, dir);
    }
}
