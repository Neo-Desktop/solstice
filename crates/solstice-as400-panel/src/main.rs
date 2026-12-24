//! An AS/400 system unit's control panel in a window of its own.
//!
//!     solstice-as400-panel DIR              the control panel of the machine in DIR, in a window
//!     solstice-as400-panel DIR --png FILE   one frame of it, written as a PNG; no display
//!
//! The program is a client of the machine's control port (docs/control.md) and nothing more: it
//! reads the front panel's wire the port sends, draws the system unit's control panel from it
//! -- the 9401-150's for a machine declared a model 150, the 9404's for any other -- and asks
//! of the machine what the operator's presses come to -- the requests any client makes.  It runs beside `solstice boot` or `solstice plugin`, on the same host, attaches when
//! the machine runs and again when it runs next, and can be started and closed at any time: the
//! machine does not know it from another client.
//!
//! What a system unit has beside its panel is in the window's menu bar: the tape unit's cartridge
//! and the optical drive's disc, loaded and taken out as `solstice media` asks, and the window's
//! own status line and Quit.
//!
//! The pictures and the selector are [`control_panel`] and [`panel_150`]; this file is the
//! window, its menus, the control port's client and the status line under the panel.

mod control_panel;
mod icon;
mod panel_150;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

use control_panel::{Local, Position, Request, Showing, Target, View};
use solstice_system::config::{IplType, Keylock};
use solstice_system::control::{self, Ask, Client, Message, Reply};
use solstice_system::feed::Unattached;
use solstice_system::gtk::{self, Context, Dialog, Entry, Face, Image, Menu, Rgb, Spec, Ui, Unavailable};
use solstice_system::media::{PanelFunction, PanelRequest, Unit};
use solstice_system::sys;
use solstice_system::viewer::{Fact, Facts, Readout};

const PROGRAM: &str = "solstice-as400-panel";
/// The window's application id: its desktop entry's name.
const APP_ID: &str = "org.solstice.as400panel";
/// The window is the unit itself, edge to edge, and under it the status line's strip.
const NOTE_H: f64 = 36.0;
const NOTE_X: f64 = 6.0;
#[cfg(test)]
const WIDTH: usize = control_panel::UNIT_WIDTH;
#[cfg(test)]
const HEIGHT: usize = control_panel::UNIT_HEIGHT + NOTE_H as usize;

/// Which system unit's panel the window shows: the machine's declaration says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Model {
    /// The 9404's, with its keylock: the CISC machines'.
    #[default]
    B10,
    /// The 9401-150's, which has none.
    M150,
}

impl Model {
    /// The panel of the machine declared in `dir`'s chassis file: the 150's for model 150.  The
    /// control port does not say the model.  A chassis file that does not load gives the 9404's,
    /// and stderr says so.
    fn of(dir: &Path) -> Model {
        let file = dir.join(solstice_system::assets::CHASSIS_FILE);
        match solstice_system::config::load(&file.display().to_string()) {
            Ok(c) => Model::declared(&c.machine.model, c.machine.hardware_model.as_deref()),
            Err(e) => {
                eprintln!("{PROGRAM}: {}: {e} -- the model is not known, so the 9404's panel is shown", file.display());
                Model::B10
            }
        }
    }

    /// The panel of a machine declared `model`, presenting `hardware_model`'s system unit where
    /// one is declared (configuration.md): the panel is the system unit's, not the VPD's model's.
    fn declared(model: &str, hardware_model: Option<&str>) -> Model {
        Model::named(hardware_model.unwrap_or(model))
    }

    /// The panel of a machine whose VPD names `model`.
    fn named(model: &str) -> Model {
        if model.trim() == "150" {
            Model::M150
        } else {
            Model::B10
        }
    }

    /// The unit's size, edge to edge.
    fn unit(self) -> (usize, usize) {
        match self {
            Model::B10 => (control_panel::UNIT_WIDTH, control_panel::UNIT_HEIGHT),
            Model::M150 => (panel_150::UNIT_WIDTH, panel_150::UNIT_HEIGHT),
        }
    }

    /// The type on the unit's label.
    fn machine_type(self) -> &'static str {
        match self {
            Model::B10 => "9404",
            Model::M150 => "9401-150",
        }
    }

    /// The window's application id, by which the desktop finds its entry and so its name and
    /// icon: each model its own, so each is shown with its own system unit.
    fn app_id(self) -> &'static str {
        match self {
            Model::B10 => APP_ID,
            Model::M150 => "org.solstice.as400panel.m150",
        }
    }

    /// The icon's pixels ([`icon`]).
    fn icon(self) -> &'static [&'static str; icon::SIDE] {
        match self {
            Model::B10 => &icon::ROWS,
            Model::M150 => &icon::ROWS_150,
        }
    }

    /// What the window's title, and the desktop, call the panel.
    fn name(self) -> &'static str {
        match self {
            Model::B10 => "9404-B10 Control Panel",
            Model::M150 => "9401-150 Control Panel",
        }
    }

    fn target(self, x: f64, y: f64) -> Option<Target> {
        match self {
            Model::B10 => control_panel::target(x, y),
            Model::M150 => panel_150::target(x, y),
        }
    }
}
/// The status line: a white bar with dark ink, as the System/38 window's is; an old note greys.
const GROUND: Rgb = (1.0, 1.0, 1.0);
const NOTE: Rgb = (0.102, 0.102, 0.094);
const NOTE_DIM: Rgb = (0.42, 0.416, 0.392);
const FONT: &str = "DejaVu Sans";
/// Seconds a note stays bright.
const NOTE_BRIGHT: f64 = 4.0;
/// Seconds between two tries to attach.
const RETRY: f64 = 1.0;
/// What removes the power or starts an IPL shuts nothing down: it is asked twice, the second
/// click within this many seconds of the first.
const CONFIRM_SECONDS: f64 = 5.0;
const TICK_MS: u32 = 100;

// What the menus' lines are, as a click names them.
const LOAD_TAPE: usize = 1;
const SCRATCH: usize = 2;
const UNLOAD: usize = 3;
const LOAD_DISC: usize = 4;
const EJECT: usize = 5;
const STATUS_LINE: usize = 6;
const QUIT: usize = 7;
const CSS: &str = "window.solstice { background: #ffffff; } .controls { margin: 0; }";

/// The panel and everything it is drawn from.
#[derive(Default)]
struct Panel {
    /// The front panel's wire as the control port sends it, read into its facts.
    readout: Readout,
    /// What the operator has done at the panel.
    local: Local,
    wall: f64,
    note: String,
    note_wall: f64,
    /// When Enter was armed to start an IPL, and the power switch to remove the power (0: not).
    ipl_armed: f64,
    power_armed: f64,
    /// The postings counted when the displays were last the machine's.
    counted: u64,
    /// The status line under the panel is not shown.
    no_status_line: bool,
    /// Whose panel it is.
    model: Model,
}

fn powered(machine: &Facts) -> bool {
    matches!(machine.state(), Some("booting" | "running"))
}

/// Where the machine says its panel stands: the keylock and the IPL type.
fn stands(machine: &Facts) -> Option<(Option<Keylock>, Option<IplType>)> {
    match machine.get("panel") {
        Some(Fact::Panel { keylock, ipl_type }) => Some((keylock.parse().ok(), ipl_type.parse().ok())),
        _ => None,
    }
}

/// What a press asks of the machine: the requests, in order, and the words for them while they
/// are asked.  `taken` is what the note says when the machine takes one, where the panel says it
/// in its own words (`None`: the machine's answer says it).
#[derive(Clone, Debug, PartialEq)]
struct Asking {
    asks: Vec<Ask>,
    what: String,
    taken: Option<String>,
}

/// A mode of the 150's, as its panel names it.
fn mode_word(k: Keylock) -> &'static str {
    match k {
        Keylock::Manual => "Manual",
        Keylock::Normal => "Normal",
    }
}

/// What `request` asks of the machine whose facts are `machine`, and the words for it; or why
/// nothing is asked.
fn ask_for(request: Request, machine: &Facts) -> Result<Asking, String> {
    let panel = |req: PanelRequest, what: String| Ok(Asking { asks: vec![Ask::Panel(req)], what, taken: None });
    let not_said = || "the machine has not said where its panel stands yet".to_string();
    match request {
        Request::PowerOn => panel(PanelRequest::PowerOn, "power on".to_string()),
        Request::PowerOff => panel(PanelRequest::PowerOff, "power off".to_string()),
        Request::EmergencyOff => panel(PanelRequest::EmergencyOff, "unit emergency off".to_string()),
        Request::StartIpl => panel(PanelRequest::StartIpl { ipl_type: None, keylock: None }, "function 03 (start IPL)".to_string()),
        Request::IplType(up) => {
            // the type after the panel's, or before it: A after D, D before A
            let (_, at) = stands(machine).ok_or_else(not_said)?;
            let next = at.map_or(IplType::A, |t| IplType::from_code((t.code() + if up { 1 } else { 3 }) % 4));
            panel(PanelRequest::IplType(next), format!("IPL type {next}"))
        }
        Request::Function(number) => {
            let f = PanelFunction::try_from(number).map_err(str::to_string)?;
            panel(PanelRequest::CpFunction(f), format!("control panel function {f}"))
        }
        Request::KeylockOn => {
            // a click on the lock turns it on to the machine's other position
            let (at, _) = stands(machine).ok_or_else(not_said)?;
            let next = if at == Some(Keylock::Manual) { Keylock::Normal } else { Keylock::Manual };
            panel(PanelRequest::Keylock(next), format!("keylock {next}"))
        }
        Request::Selection(up) => {
            // the 150's pairs: A N .. D N, A M .. D M, and round; its mode is the machine's keylock,
            // turned to the other where the type wraps
            let (mode, at) = stands(machine).ok_or_else(not_said)?;
            let mode = mode.unwrap_or_default();
            let wraps = at.is_some_and(|t| t.code() == if up { 3 } else { 0 });
            let next = at.map_or(IplType::A, |t| IplType::from_code((t.code() + if up { 1 } else { 3 }) % 4));
            let mut asks = vec![Ask::Panel(PanelRequest::IplType(next))];
            let mode = if wraps {
                let other = if mode == Keylock::Manual { Keylock::Normal } else { Keylock::Manual };
                asks.push(Ask::Panel(PanelRequest::Keylock(other)));
                other
            } else {
                mode
            };
            let pair = format!("IPL type {next}, {} mode", mode_word(mode));
            Ok(Asking { asks, what: pair.clone(), taken: Some(format!("selected: {pair}")) })
        }
        Request::Keylock(Position::Manual) => panel(PanelRequest::Keylock(Keylock::Manual), "keylock manual".to_string()),
        Request::Keylock(Position::Normal) => panel(PanelRequest::Keylock(Keylock::Normal), "keylock normal".to_string()),
        Request::Keylock(p) => Err(format!("the keylock is not turned to {}: this machine offers Manual and Normal", p.label())),
    }
}

/// The note a machine's answer leaves: the last thing it said of the request, or why it refused.
fn answered(r: &Reply) -> String {
    match (r.ok, r.said.last(), &r.error) {
        (true, Some(line), _) => line.clone(),
        (true, None, _) => "done".to_string(),
        (false, _, why) => format!("refused: {}", why.as_deref().unwrap_or("no reason given")),
    }
}

/// The note the machine's answer `r` leaves: the panel's own words for a request it took, where
/// the panel keeps some in `taken`, else [`answered`].
fn note_for(taken: &mut HashMap<u64, String>, r: &Reply) -> String {
    let own = taken.remove(&r.id).filter(|_| r.ok);
    own.unwrap_or_else(|| answered(r))
}

impl Panel {
    fn new(serial: Option<String>, model: Model) -> Panel {
        Panel { local: Local { serial, keyless: model == Model::M150, ..Local::default() }, model, ..Panel::default() }
    }

    /// The window's width: the unit's.
    fn width(&self) -> usize {
        self.model.unit().0
    }

    fn say(&mut self, text: &str) {
        self.note = text.to_string();
        self.note_wall = self.wall;
    }

    /// Why a panel with no keylock refuses what needs Manual mode (function 03, the power off):
    /// the mode the machine keeps as its keylock is another.  `None` on a panel with a keylock,
    /// in Manual, or where the machine has not said its mode.
    fn mode_refusal(&self) -> Option<String> {
        if !self.local.keyless {
            return None;
        }
        match stands(&self.readout.machine)?.0? {
            Keylock::Manual => None,
            k => Some(format!("the mode is {}, not Manual -- select Manual with function 02 first", mode_word(k))),
        }
    }

    /// The machine can be asked: it has said which it is, runs or stands by, and is not a
    /// System/38, whose panel is another.
    fn live(&self) -> bool {
        self.readout.can_change() && self.readout.machine.get("s38").is_none()
    }

    fn view(&self) -> View {
        let r = &self.readout;
        let (keylock, ipl_type) = match r.machine.get("panel") {
            Some(Fact::Panel { keylock, ipl_type }) => (Position::named(keylock), ipl_type.chars().next()),
            _ => (None, None),
        };
        let powered = !r.eof && powered(&r.machine);
        let code = r.text.split_whitespace().last().unwrap_or("");
        let (function, data) = control_panel::displays(powered, self.local.showing, code, &r.extra, ipl_type, keylock);
        View {
            // steady while the processor has power, dark in standby
            power: powered,
            lit: powered,
            active: powered,
            // the wire has no word of the System Attention light
            attention: false,
            lamp_test: powered && self.local.showing == Showing::LampTest,
            function,
            data,
            keylock,
            emergency_off: self.local.emergency_off,
            held: self.local.held,
            serial: self.local.serial.clone(),
        }
    }

    /// The 150's picture: the 9404's facts, its two displays made one row.
    fn view_150(&self) -> panel_150::View {
        let r = &self.readout;
        let (keylock, ipl_type) = match r.machine.get("panel") {
            Some(Fact::Panel { keylock, ipl_type }) => (Position::named(keylock), ipl_type.chars().next()),
            _ => (None, None),
        };
        let powered = !r.eof && powered(&r.machine);
        let code = r.text.split_whitespace().last().unwrap_or("");
        let (function, data) = control_panel::displays_for(powered, self.local.showing, code, &r.extra, ipl_type, keylock, true);
        let b10 = self.view();
        panel_150::View {
            power: b10.power,
            lit: b10.lit,
            active: b10.active,
            attention: b10.attention,
            lamp_test: b10.lamp_test,
            line: panel_150::line(&function, &data),
            held: b10.held,
            machine_type: self.model.machine_type().to_string(),
            serial: b10.serial,
        }
    }

    /// A line of the wire.  A new posting, as the power going does, takes the displays back
    /// from what the operator selected.
    fn take_line(&mut self, line: &str) {
        self.readout.apply(line, self.wall);
        if self.readout.count != self.counted {
            self.counted = self.readout.count;
            self.local.posted();
        }
        if !powered(&self.readout.machine) {
            self.local.dark();
        }
    }

    /// Whether the power may be removed now.  It is no shutdown, so the first click on `what`
    /// only arms it and a second within [`CONFIRM_SECONDS`] counts; a machine that would refuse
    /// is not asked.  `forced` is the emergency switch, which no keylock position refuses.
    fn power_off_confirmed(&mut self, what: &str, forced: bool) -> bool {
        // with the power on a panel with no keylock is refused for its mode, said in its words
        let refused = self.readout.machine.power_off_refused().map(|why| self.mode_refusal().filter(|_| powered(&self.readout.machine)).unwrap_or_else(|| why.to_string()));
        if let Some(why) = refused.filter(|_| !forced) {
            self.power_armed = 0.0;
            self.say(&format!("power off is not enabled: {why}"));
            false
        } else if self.wall - self.power_armed <= CONFIRM_SECONDS {
            self.power_armed = 0.0;
            true
        } else {
            self.power_armed = self.wall;
            self.say(&format!("power off: the system is NOT shut down first -- click {what} again within {CONFIRM_SECONDS:.0} s to remove the processor's power"));
            false
        }
    }

    /// Whether function 03 may start an IPL now: asked twice, as the power off is.
    fn ipl_confirmed(&mut self) -> bool {
        if self.wall - self.ipl_armed <= CONFIRM_SECONDS {
            self.ipl_armed = 0.0;
            true
        } else {
            self.ipl_armed = self.wall;
            self.say(&format!("function 03, start an IPL: the system is NOT shut down first -- click Enter again within {CONFIRM_SECONDS:.0} s to start it"));
            false
        }
    }

    /// A press on `t`: what the panel shows changes, and what the press comes to is returned to
    /// be asked of the machine, with the words for it.
    fn press(&mut self, t: Target) -> Option<Asking> {
        let powered = powered(&self.readout.machine);
        self.local.held = Some(t);
        let cuts = powered && !self.local.emergency_off && matches!(t, Target::PowerOff | Target::Emergency | Target::Power);
        let what = match t {
            Target::PowerOff => "Delayed Off",
            Target::Power => "the power button",
            _ => "the switch",
        };
        if cuts && !self.power_off_confirmed(what, t == Target::Emergency) {
            return None;
        }
        let starts_ipl = powered && t == Target::Enter && self.local.showing == Showing::Selected(3);
        if let Some(why) = self.mode_refusal().filter(|_| starts_ipl) {
            self.say(&format!("function 03 (start IPL) is not enabled: {why}"));
            return None;
        }
        if starts_ipl && !self.ipl_confirmed() {
            return None;
        }
        self.local.no_code = self.readout.text.split_whitespace().last().is_none();
        let request = self.local.press(t, powered)?;
        match ask_for(request, &self.readout.machine) {
            Ok(asked) => Some(asked),
            Err(why) => {
                self.say(&why);
                None
            }
        }
    }

    /// The whole picture: the panel on its ground, the note under it.
    /// The picture's height: the panel on its ground, and the status line when it is shown.
    fn height(&self) -> usize {
        let unit = self.model.unit().1;
        if self.no_status_line {
            unit
        } else {
            unit + NOTE_H as usize
        }
    }

    /// What `unit` holds, by the machine's word: the image's path.
    fn medium(&self, unit: Unit) -> Option<String> {
        match self.readout.machine.get(unit.name()) {
            Some(Fact::Optical { path, .. }) | Some(Fact::Tape { path, .. }) => path.clone(),
            _ => None,
        }
    }

    fn paint(&self, cx: &Context) {
        let (width, unit_h) = (self.width(), self.model.unit().1 as f64);
        cx.rgb(GROUND);
        cx.rectangle(0.0, 0.0, width as f64, self.height() as f64);
        cx.fill();
        // the unit alone: the shadow it throws falls outside the window
        cx.save();
        cx.rectangle(0.0, 0.0, width as f64, unit_h);
        cx.clip();
        match self.model {
            Model::B10 => control_panel::draw(cx, &self.view()),
            Model::M150 => panel_150::draw(cx, &self.view_150()),
        }
        cx.restore();
        if self.no_status_line {
            return;
        }
        let bright = !self.note.is_empty() && self.wall - self.note_wall < NOTE_BRIGHT;
        cx.font(FONT, false, 10.0);
        cx.rgb(if bright { NOTE } else { NOTE_DIM });
        let top = unit_h + 14.0;
        for (row, line) in wrapped(&self.note, 2, |s| cx.text_advance(s) <= width as f64 - 2.0 * NOTE_X).iter().enumerate() {
            cx.move_to(NOTE_X, top + 13.0 * row as f64);
            cx.show_text(line);
        }
    }

    fn image(&self) -> Result<Image, Unavailable> {
        let mut img = Image::new(self.width(), self.height())?;
        img.draw(|cx| self.paint(cx));
        Ok(img)
    }
}

/// `text` in at most `rows` lines of whole words, each one that `fits`; what is left over ends
/// the last line with an ellipsis.
fn wrapped(text: &str, rows: usize, fits: impl Fn(&str) -> bool) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let joined = lines.last().map(|line| format!("{line} {word}"));
        match joined {
            Some(joined) if fits(&joined) => *lines.last_mut().expect("a line") = joined,
            _ if lines.len() < rows => lines.push(word.to_string()),
            _ => {
                if let Some(line) = lines.last_mut() {
                    line.push_str(" ...");
                }
                break;
            }
        }
    }
    lines
}

/// The window: the panel, and the control port it is attached to while a machine runs.
struct Window {
    panel: Panel,
    dir: PathBuf,
    messages: Option<Receiver<Message>>,
    client: Option<Client>,
    next_try: f64,
    /// A press changed the picture: the next tick redraws.
    dirty: bool,
    title: String,
    bright: bool,
    lamp: Option<bool>,
    /// The picture's height as the window last had it.
    height: usize,
    /// Quit was chosen: the next tick closes the window.
    quit: bool,
    /// Where the picture's left edge is in the window, as it was last drawn.
    left: f64,
    /// The machine's lock file as it read when an attach last found no run holding it: until
    /// it reads otherwise no run has started, and the lock is not tried again.
    unheld: Option<String>,
    /// What the note says when the machine takes a request, by the request's id, where the panel
    /// says it in its own words.
    taken: HashMap<u64, String>,
}

/// The folder a dialog opens in: the one the drive's medium is in.
fn folder(path: Option<&str>) -> Option<PathBuf> {
    let parent = Path::new(path?).parent()?;
    parent.is_dir().then(|| parent.to_path_buf())
}

/// A menu's line for what a drive holds: the image's file name after `holds`, or `empty`.
fn holds(medium: Option<&str>, holds: &str, empty: &str) -> Entry {
    Entry::says(medium.map_or(empty.to_string(), |p| format!("{holds}: {}", Path::new(p).file_name().map_or(p.to_string(), |n| n.to_string_lossy().to_string()))))
}

impl Window {
    /// The menu bar: a menu for each drive the machine has said it has, then the window's own.
    fn menus(&self) -> Vec<Menu> {
        let live = self.panel.live();
        let item = |id: usize, text: &str, enabled: bool| Entry::Item { id, text: text.to_string(), enabled: live && enabled };
        let machine = &self.panel.readout.machine;
        let mut menus = Vec::new();
        if machine.get("tape").is_some() {
            let cartridge = self.panel.medium(Unit::Tape);
            menus.push(Menu {
                title: "Tape".to_string(),
                entries: vec![
                    holds(cartridge.as_deref(), "Loaded", "No cartridge loaded"),
                    Entry::Rule,
                    item(LOAD_TAPE, "Load tape…", true),
                    item(SCRATCH, "New scratch tape…", true),
                    item(UNLOAD, "Unload", cartridge.is_some()),
                ],
            });
        }
        if machine.get("optical").is_some() {
            let disc = self.panel.medium(Unit::Optical);
            menus.push(Menu {
                title: "Optical".to_string(),
                entries: vec![holds(disc.as_deref(), "Loaded", "No disc loaded"), Entry::Rule, item(LOAD_DISC, "Load disc…", true), item(EJECT, "Eject", disc.is_some())],
            });
        }
        let mut entries = Vec::new();
        if let Some(title) = self.panel.readout.title() {
            // `<machine> - 5250 console <address>`, or that it has none
            entries.extend([Entry::says(title), Entry::Rule]);
        }
        entries.extend([Entry::item(STATUS_LINE, if self.panel.no_status_line { "Show status line" } else { "Hide status line" }), Entry::Rule, Entry::item(QUIT, "Quit")]);
        menus.insert(0, Menu { title: "Machine".to_string(), entries });
        menus
    }

    /// `ask` sent to the machine, and the note that says so until its answer comes; the
    /// request's id, where it was sent.
    fn ask(&mut self, ask: &Ask, what: &str) -> Option<u64> {
        let sent = self.client.as_ref().map(|c| c.ask(ask));
        let note = match &sent {
            Some(Ok(_)) => format!("asked: {what}"),
            Some(Err(e)) => format!("the request could not be sent: {e}"),
            None => "no machine is attached: there is nothing to ask".to_string(),
        };
        self.panel.say(&note);
        sent.and_then(Result::ok)
    }

    /// What a press asks, sent to the machine.
    fn ask_all(&mut self, asking: &Asking) {
        for ask in &asking.asks {
            let id = self.ask(ask, &asking.what);
            if let (Some(id), Some(words)) = (id, &asking.taken) {
                self.taken.insert(id, words.clone());
            }
        }
    }

    /// The image at `path` loaded into `unit`, asked of the machine: it reads the file itself,
    /// on its own host, so the path is made whole here.
    fn load(&mut self, unit: Unit, path: &Path) {
        let whole = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().map_or_else(|_| path.to_path_buf(), |d| d.join(path)) };
        let shown = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().to_string());
        self.ask(&Ask::Load { unit, media: whole.display().to_string() }, &format!("load {shown}"));
    }

    fn attach(&mut self) {
        // Finding whether a killed run's port is still a run's takes the machine's lock for a
        // moment, and a run starting in that moment would find its machine in use.  A run
        // writes its own line in the lock file once it holds it: the lock is tried again only
        // when the file reads otherwise than it did when no run held it.
        let lock = std::fs::read_to_string(self.dir.join(solstice_system::session::LOCK)).ok();
        if self.unheld.is_some() && self.unheld == lock {
            return;
        }
        match control::connect(&self.dir) {
            Ok((client, _, messages)) => {
                self.unheld = None;
                // a new run's facts, the operator's switches as they stand
                let local = std::mem::take(&mut self.panel.local);
                self.panel = Panel { local: Local { showing: Showing::Posted, held: None, sent: false, ..local }, wall: self.panel.wall, no_status_line: self.panel.no_status_line, model: self.panel.model, ..Panel::default() };
                self.client = Some(client);
                self.messages = Some(messages);
            }
            Err(why) => {
                self.unheld = if matches!(why, Unattached::Unheld(_)) { lock } else { None };
                let waiting = format!("no machine runs here yet, trying every second: {why}");
                if self.panel.note != waiting {
                    self.panel.say(&waiting);
                }
            }
        }
    }
}

impl Face for Window {
    fn draw(&mut self, cx: &Context, width: i32, height: i32) {
        // the window is the picture's size; where the desktop makes it wider (a title bar or a
        // menu bar's least width) the picture is centred on its ground
        self.left = ((f64::from(width) - self.panel.width() as f64) / 2.0).max(0.0).floor();
        cx.rgb(GROUND);
        cx.rectangle(0.0, 0.0, f64::from(width), f64::from(height));
        cx.fill();
        cx.save();
        cx.translate(self.left, 0.0);
        self.panel.paint(cx);
        cx.restore();
    }

    fn pressed(&mut self, x: f64, y: f64, _back: bool) {
        self.panel.wall = sys::now();
        if !self.panel.live() {
            return;
        }
        let Some(t) = self.panel.model.target(x - self.left, y) else { return };
        self.dirty = true;
        let Some(asking) = self.panel.press(t) else { return };
        self.ask_all(&asking);
    }

    fn released(&mut self) {
        self.dirty |= self.panel.local.held.take().is_some();
    }

    fn clickable(&self, x: f64, y: f64) -> bool {
        self.panel.live() && self.panel.model.target(x - self.left, y).is_some()
    }

    fn tick(&mut self, ui: &mut Ui) {
        self.panel.wall = sys::now();
        let mut changed = std::mem::take(&mut self.dirty);
        if self.messages.is_none() && self.panel.wall >= self.next_try {
            self.next_try = self.panel.wall + RETRY;
            let before = self.panel.note.clone();
            self.attach();
            changed |= self.messages.is_some() || self.panel.note != before;
        }
        let mut ended = false;
        if let Some(rx) = &self.messages {
            loop {
                match rx.try_recv() {
                    Ok(Message::Wire(line)) => self.panel.take_line(&line),
                    Ok(Message::Reply(r)) => self.panel.say(&note_for(&mut self.taken, &r)),
                    Ok(Message::Taken(_)) => continue,
                    Err(TryRecvError::Disconnected) => {
                        ended = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                }
                changed = true;
            }
        }
        if ended {
            // the run is over: the panel goes dark, and the next run is waited for
            self.panel.readout.ended();
            self.panel.local.dark();
            self.panel.say("the machine's run has ended: waiting for its next");
            self.messages = None;
            self.client = None;
            changed = true;
        }
        let name = self.dir.file_name().map_or_else(|| self.dir.display().to_string(), |n| n.to_string_lossy().to_string());
        let title = format!("{} \u{2014} {name}", self.panel.model.name());
        if title != self.title {
            ui.set_title(&title);
            self.title = title;
        }
        let bright = !self.panel.note.is_empty() && self.panel.wall - self.panel.note_wall < NOTE_BRIGHT;
        let lamp = Some(powered(&self.panel.readout.machine));
        if self.quit {
            ui.close();
        }
        ui.set_menus(self.menus());
        let height = self.panel.height();
        if height != self.height {
            // the window follows its picture, with the status line or without
            ui.set_min(self.panel.width() as i32, height as i32);
            self.height = height;
            changed = true;
        }
        if changed || bright != self.bright || lamp != self.lamp {
            ui.redraw();
        }
        self.bright = bright;
        self.lamp = lamp;
    }

    /// A menu's line was chosen: a dialog for what names a file, the request for what names none.
    fn clicked(&mut self, id: usize) -> Option<Dialog> {
        self.panel.wall = sys::now();
        self.dirty = true;
        let tape = folder(self.panel.medium(Unit::Tape).as_deref());
        match id {
            LOAD_TAPE => Some(Dialog::Open { title: "Load a cartridge into the tape unit".to_string(), filter: solstice_system::media::tape_filter(), folder: tape }),
            SCRATCH => Some(Dialog::Save { title: "New scratch tape".to_string(), name: "scratch.tap".to_string(), folder: tape }),
            LOAD_DISC => Some(Dialog::Open {
                title: "Load a disc into the optical drive".to_string(),
                filter: ("Disc images".to_string(), ["*.iso", "*.ISO", "*.udf", "*.UDF"].map(String::from).to_vec()),
                folder: folder(self.panel.medium(Unit::Optical).as_deref()),
            }),
            UNLOAD => {
                self.ask(&Ask::Eject(Unit::Tape), "unload the tape");
                None
            }
            EJECT => {
                self.ask(&Ask::Eject(Unit::Optical), "eject the disc");
                None
            }
            STATUS_LINE => {
                self.panel.no_status_line = !self.panel.no_status_line;
                None
            }
            QUIT => {
                // the window closes; the machine runs on
                self.quit = true;
                None
            }
            _ => None,
        }
    }

    /// A dialog ended: the file chosen is loaded, a scratch tape made empty first.
    fn chosen(&mut self, id: usize, path: Option<PathBuf>) {
        self.panel.wall = sys::now();
        self.dirty = true;
        let Some(path) = path else { return }; // cancelled
        match id {
            LOAD_TAPE => self.load(Unit::Tape, &path),
            LOAD_DISC => self.load(Unit::Optical, &path),
            SCRATCH if self.client.is_none() => self.panel.say("no machine is attached: no scratch tape is made"),
            SCRATCH => match scratch(path) {
                Ok(made) => self.load(Unit::Tape, &made),
                Err(why) => self.panel.say(&why),
            },
            _ => {}
        }
    }
}

/// A fresh, empty, writable cartridge at `path`, named `.tap` if it is not.  Never over a file
/// that is there: the dialog asked about the name as it was typed, not as it is with `.tap`,
/// and the file there may be the cartridge in the unit.
fn scratch(mut path: PathBuf) -> Result<PathBuf, String> {
    if !path.to_string_lossy().to_lowercase().ends_with(".tap") {
        path.as_mut_os_string().push(".tap");
    }
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(_) => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!("scratch tape {}: it is there already and is left as it is; give a new name, or load it with Load tape", path.display())),
        Err(e) => Err(format!("scratch tape {}: {e}", path.display())),
    }
}

/// The serial number the service processor's store of the machine in `dir` keeps, for the
/// panel's label; `None` when it keeps none or is not read.
fn serial(dir: &Path) -> Option<String> {
    solstice_system::chassis::read_serial(&solstice_system::assets::nv_store(dir)).ok().flatten().filter(|s| !s.is_empty())
}

fn refused(why: &Unavailable) -> i32 {
    eprintln!("{PROGRAM}: {why}");
    match why {
        Unavailable::Display => 1,
        _ => 3,
    }
}

/// The window's desktop entry, and its icon ([`icon`]) at four sizes, kept for `model` in the
/// user's data directory: written only when they are not there or differ.
fn keep_desktop_entry(model: Model) -> Result<(), String> {
    use solstice_system::s38_icon::{icon_file, keep_entry, keep_icon};
    let app_id = model.app_id();
    let Some(data) = keep_entry(app_id, model.name(), "The control panel of an AS/400 that Solstice runs")? else { return Ok(()) };
    for scale in [1, 2, 4, 8] {
        let (side, pixels) = icon::pixels(model.icon(), scale);
        let img = Image::from_pixels(side, side, &pixels).map_err(|e| e.to_string())?;
        // cairo writes a file: one beside the icon's, read back and removed
        let drawn = icon_file(&data, app_id, side).with_extension("png.new");
        if let Some(dir) = drawn.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        img.write_png(&drawn)?;
        let bytes = std::fs::read(&drawn).map_err(|e| format!("{}: {e}", drawn.display()));
        let _ = std::fs::remove_file(&drawn);
        keep_icon(&data, app_id, side, &bytes?)?;
    }
    Ok(())
}

/// The panel in a window until it is closed.
fn window(dir: PathBuf) -> i32 {
    let model = Model::of(&dir);
    let (width, height) = (model.unit().0, model.unit().1 + NOTE_H as usize);
    let face = Window { panel: Panel::new(serial(&dir), model), dir, messages: None, client: None, next_try: 0.0, dirty: false, title: String::new(), bright: false, lamp: None, height, quit: false, left: 0.0, unheld: None, taken: HashMap::new() };
    // the desktop names a window, and gives it its icon, by its application id's desktop entry:
    // kept in the user's data directory where the desktop has such entries (X11's and Wayland's)
    if let Err(why) = keep_desktop_entry(model) {
        eprintln!("{PROGRAM}: the window's desktop entry and icon were not kept ({why}); the desktop names the window {}", model.app_id());
    }
    let (width, height) = (width as i32, height as i32);
    let spec = Spec { app_id: model.app_id(), title: model.name().to_string(), width, height, min_width: width, min_height: height, css: CSS, controls: Vec::new(), tick_ms: TICK_MS, icon: None };
    match gtk::run(spec, Box::new(face)) {
        Ok(status) => status,
        Err(why) => refused(&why),
    }
}

/// One frame, after a second of the running machine's wire, written to `out`.
fn png(dir: &Path, out: &Path) -> i32 {
    if let Err(why) = gtk::cairo_available() {
        return refused(&why);
    }
    let mut panel = Panel::new(serial(dir), Model::of(dir));
    panel.wall = sys::now();
    match control::connect(dir) {
        Ok((_client, _, messages)) => {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while let Ok(m) = messages.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
                if let Message::Wire(line) = m {
                    panel.take_line(&line);
                }
            }
        }
        Err(why) => panel.say(&format!("no machine runs here: {why}")),
    }
    panel.wall = sys::now();
    let img = match panel.image() {
        Ok(img) => img,
        Err(why) => return refused(&why),
    };
    if let Err(e) = img.write_png(out) {
        eprintln!("{PROGRAM}: {e}");
        return 1;
    }
    println!("wrote {} ({}x{}): {}", out.display(), img.width(), img.height(), panel.readout.text);
    0
}

const USAGE: &str = "usage: solstice-as400-panel DIR [--png FILE]\n       the control panel of the AS/400 in the machine directory DIR, in a window; a client of its control port";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let status = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [dir] if !dir.starts_with('-') => run(dir, None),
        [dir, "--png", file] | ["--png", file, dir] if !dir.starts_with('-') => run(dir, Some(Path::new(file))),
        _ => {
            eprintln!("{USAGE}");
            2
        }
    };
    std::process::exit(status);
}

fn run(dir: &str, png_to: Option<&Path>) -> i32 {
    let dir = PathBuf::from(dir);
    if !dir.is_dir() {
        eprintln!("{PROGRAM}: no machine directory {}", dir.display());
        return 2;
    }
    match png_to {
        Some(out) => png(&dir, out),
        None => window(dir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A panel whose machine has said these lines of the wire.
    fn panel(lines: &[&str]) -> Panel {
        let mut p = Panel::new(None, Model::B10);
        p.wall = 1000.0;
        for line in lines {
            p.take_line(line);
        }
        p
    }

    const RUNNING: [&str; 3] = ["MACHINE| machine m /tmp/m", "MACHINE| state running 12 1000.0", "MACHINE| panel keylock manual ipl b"];

    const TAPE: &str = "MACHINE| tape /srv/tapes/install.tap volume -";

    fn click(p: &mut Panel, t: Target) -> Option<Ask> {
        let asked = p.press(t).map(|a| a.asks[0].clone());
        p.local.held = None;
        asked
    }

    #[test]
    fn a_press_asks_the_machine_what_it_comes_to() {
        let mut p = panel(&RUNNING);
        assert!(p.live());
        // the keylock: a position by name, the lock itself on to the other
        assert_eq!(click(&mut p, Target::Position(Position::Normal)), Some(Ask::Panel(PanelRequest::Keylock(Keylock::Normal))));
        assert_eq!(click(&mut p, Target::Lock), Some(Ask::Panel(PanelRequest::Keylock(Keylock::Normal))));
        assert_eq!(click(&mut p, Target::Position(Position::Auto)), None);
        assert!(p.note.starts_with("the keylock is not turned to Auto"), "{}", p.note);
        // function 02: the rocker steps the IPL type, round both ways
        p.local.showing = Showing::SelectIpl;
        assert_eq!(click(&mut p, Target::Up), Some(Ask::Panel(PanelRequest::IplType(IplType::C))));
        assert_eq!(click(&mut p, Target::Down), Some(Ask::Panel(PanelRequest::IplType(IplType::A))));
        // function 03 is asked twice
        p.local.showing = Showing::Selected(3);
        assert_eq!(click(&mut p, Target::Enter), None);
        assert!(p.note.contains("click Enter again"), "{}", p.note);
        assert_eq!(click(&mut p, Target::Enter), Some(Ask::Panel(PanelRequest::StartIpl { ipl_type: None, keylock: None })));
        // any other function is the machine's
        p.local.showing = Showing::Selected(21);
        assert_eq!(click(&mut p, Target::Enter), Some(Ask::Panel(PanelRequest::CpFunction(PanelFunction::try_from(21).unwrap()))));
        // a new posting takes the displays back
        p.take_line("SRC| C6004031 1 LIC");
        p.take_line("MACHINE| state running 13 1000.0");
        assert!(matches!(p.local.showing, Showing::Posted | Showing::Selected(21)));
    }

    #[test]
    fn the_power_is_removed_on_a_second_click_and_the_emergency_switch_asks_no_keylock() {
        let mut p = panel(&RUNNING);
        assert_eq!(click(&mut p, Target::PowerOn), None, "the power is on already");
        assert_eq!(click(&mut p, Target::PowerOff), None);
        assert!(p.note.contains("click Delayed Off again"), "{}", p.note);
        assert_eq!(click(&mut p, Target::PowerOff), Some(Ask::Panel(PanelRequest::PowerOff)));
        // in normal Delayed Off is refused here, not asked; the emergency switch is asked
        p.take_line("MACHINE| panel keylock normal ipl b");
        assert_eq!(click(&mut p, Target::PowerOff), None);
        assert!(p.note.starts_with("power off is not enabled"), "{}", p.note);
        assert_eq!(click(&mut p, Target::Emergency), None);
        assert!(!p.local.emergency_off);
        assert_eq!(click(&mut p, Target::Emergency), Some(Ask::Panel(PanelRequest::EmergencyOff)));
        assert!(p.local.emergency_off);
        // thrown to Off the power switch does nothing; back to On it powers on from standby
        p.take_line("MACHINE| state standby 0 1000.0");
        assert_eq!(click(&mut p, Target::PowerOn), None);
        assert_eq!(click(&mut p, Target::Emergency), None);
        assert_eq!(click(&mut p, Target::PowerOn), Some(Ask::Panel(PanelRequest::PowerOn)));
    }

    #[test]
    fn a_system_38_and_an_ended_run_take_no_press() {
        let mut p = panel(&["MACHINE| machine m /tmp/m", "MACHINE| state running 12 1000.0", "MACHINE| s38 switches 5 2 maintenance off power on checks - indicator 0000 manual off run on io off"]);
        assert!(!p.live(), "a System/38's panel is another");
        p = panel(&RUNNING);
        p.readout.ended();
        assert!(!p.live());
        assert!(!p.view().lit && !p.view().power, "dark once the run has ended");
    }

    fn window(panel: Panel) -> Window {
        Window { panel, dir: PathBuf::from("/tmp/m"), messages: None, client: None, next_try: 0.0, dirty: false, title: String::new(), bright: false, lamp: None, height: HEIGHT, quit: false, left: 0.0, unheld: None, taken: HashMap::new() }
    }

    #[test]
    fn a_scratch_tape_is_never_made_over_a_file_that_is_there() {
        let dir = std::env::temp_dir().join(format!("solstice-as400-panel-scratch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let there = dir.join("install.tap");
        std::fs::write(&there, b"a cartridge").unwrap();
        // the name as typed is not there (the dialog asked nothing); with .tap it is
        let why = scratch(dir.join("install")).unwrap_err();
        assert!(why.contains("it is there already"), "{why}");
        assert!(scratch(there.clone()).is_err());
        assert_eq!(std::fs::read(&there).unwrap(), b"a cartridge");
        // a new name is an empty file, named .tap
        let made = scratch(dir.join("new")).unwrap();
        assert_eq!(made, dir.join("new.tap"));
        assert_eq!(std::fs::metadata(&made).unwrap().len(), 0);
        // and with no machine attached none is made at all
        let mut w = window(Panel::new(None, Model::B10));
        w.chosen(SCRATCH, Some(dir.join("unasked")));
        assert!(!dir.join("unasked.tap").exists());
        assert_eq!(w.panel.note, "no machine is attached: no scratch tape is made");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_lock_no_run_holds_is_not_tried_again_until_a_run_writes_it() {
        use solstice_system::session;
        let dir = std::env::temp_dir().join(format!("solstice-as400-panel-lock-{}", std::process::id()));
        let last = dir.join(session::SESSIONS).join("s");
        std::fs::create_dir_all(&last).unwrap();
        session::point_current(&dir, "s").unwrap();
        // a killed run's leavings: its port's file (a port nothing listens on) and its lock
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        std::fs::write(last.join(solstice_system::feed::PORT_FILE), format!("{port}\n")).unwrap();
        let lock_file = dir.join(session::LOCK);
        std::fs::write(&lock_file, "pid 1 since then\n").unwrap();
        let mut w = window(Panel::new(None, Model::B10));
        w.dir = dir.clone();
        w.attach();
        let unheld = w.panel.note.clone();
        assert!(unheld.contains("no run holds"), "{unheld}");
        assert_eq!(w.unheld.as_deref(), Some("pid 1 since then\n"));
        // while the file reads the same the lock is left alone: held here now, it would be
        // found held and the port tried
        let lock = std::fs::OpenOptions::new().read(true).write(true).open(&lock_file).unwrap();
        assert!(sys::lock_exclusive(&lock));
        w.attach();
        assert_eq!(w.panel.note, unheld);
        // a run's own line in it, and the machine is looked for again
        std::fs::write(&lock_file, "pid 2 since now\n").unwrap();
        w.attach();
        assert_ne!(w.panel.note, unheld);
        assert_eq!(w.unheld, None, "a run holds it: every second again");
        drop(lock);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_menus_are_the_drives_the_machine_has_and_the_windows_own() {
        // a machine with a tape unit and no optical drive, its cartridge loaded
        let mut lines = RUNNING.to_vec();
        lines.push(TAPE);
        let mut w = window(panel(&lines));
        let menus = w.menus();
        assert_eq!(menus.iter().map(|m| m.title.as_str()).collect::<Vec<_>>(), ["Machine", "Tape"]);
        assert_eq!(menus[1].entries[0], Entry::says("Loaded: install.tap"));
        assert!(menus[1].entries.contains(&Entry::item(UNLOAD, "Unload")));
        assert!(menus[0].entries.contains(&Entry::item(STATUS_LINE, "Hide status line")));
        // a load asks for the file, and a dialog cancelled asks nothing
        assert!(matches!(w.clicked(LOAD_TAPE), Some(Dialog::Open { .. })));
        assert!(matches!(w.clicked(SCRATCH), Some(Dialog::Save { ref name, .. }) if name == "scratch.tap"));
        w.chosen(LOAD_TAPE, None);
        assert_eq!(w.panel.note, "");
        // with no machine attached a request says so
        assert!(w.clicked(UNLOAD).is_none());
        assert_eq!(w.panel.note, "no machine is attached: there is nothing to ask");
        // the status line goes and comes back, the picture's height with it
        assert!(w.clicked(STATUS_LINE).is_none());
        assert_eq!(w.panel.height(), HEIGHT - NOTE_H as usize);
        assert!(w.menus()[0].entries.contains(&Entry::item(STATUS_LINE, "Show status line")));
        w.clicked(STATUS_LINE);
        assert_eq!(w.panel.height(), HEIGHT);
        assert!(w.clicked(QUIT).is_none() && w.quit);
        // before a machine is known, and once its run has ended, the drives' lines are greyed
        w.panel.readout.ended();
        assert!(w.menus()[1].entries.contains(&Entry::Item { id: LOAD_TAPE, text: "Load tape…".to_string(), enabled: false }));
        assert_eq!(window(Panel::new(None, Model::B10)).menus().len(), 1, "the window's own alone");
    }

    #[test]
    fn a_model_150_has_the_150s_panel_and_its_power_button_and_mode() {
        let dir = std::env::temp_dir().join(format!("solstice-as400-panel-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Model::of(&dir), Model::B10, "no declaration: the 9404's");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(Model::named("150"), Model::M150);
        assert_eq!(Model::named("B10"), Model::B10);
        assert_eq!(Model::declared("820", Some("150")), Model::M150, "an 820 presenting the 150's system unit: the 150's panel");
        assert_eq!(Model::declared("150", None), Model::M150);
        assert_eq!(Model::declared("150", Some("B10")), Model::B10);
        assert_eq!((Model::B10.name(), Model::M150.name()), ("9404-B10 Control Panel", "9401-150 Control Panel"), "each titled by its type and model");
        assert_ne!(Model::B10.app_id(), Model::M150.app_id(), "each its own desktop entry, and so its own icon");
        assert_eq!(Model::M150.icon(), &icon::ROWS_150);

        let mut p = Panel::new(None, Model::M150);
        p.wall = 1000.0;
        for line in RUNNING {
            p.take_line(line);
        }
        assert!(p.local.keyless);
        p.take_line("PANEL| step 12  fn11 C6004031");
        assert_eq!(p.view_150().line, "C6004031", "the code posted: the eight cells are all its");
        p.local.showing = Showing::Entered(1);
        assert_eq!(p.view_150().line, "01   B M", "function 01: the IPL type and the mode");
        p.local.showing = Showing::Posted;
        // the power button is asked twice to remove the power
        assert_eq!(click(&mut p, Target::Power), None);
        assert!(p.note.contains("click the power button again"), "{}", p.note);
        assert_eq!(click(&mut p, Target::Power), Some(Ask::Panel(PanelRequest::PowerOff)));
        // in Normal the power button does not remove the power, and the note says the mode, not a keylock
        p.take_line("MACHINE| panel keylock normal ipl b");
        assert_eq!(click(&mut p, Target::Power), None);
        assert_eq!(p.note, "power off is not enabled: the mode is Normal, not Manual -- select Manual with function 02 first");
        // nor does function 03 start an IPL, and it is said before the press is asked twice
        p.local.showing = Showing::Selected(3);
        assert_eq!(click(&mut p, Target::Enter), None);
        assert_eq!(p.note, "function 03 (start IPL) is not enabled: the mode is Normal, not Manual -- select Manual with function 02 first");
        p.local.showing = Showing::Posted;
        let Ok(img) = p.image() else { return };
        assert_eq!((img.width(), img.height()), (panel_150::UNIT_WIDTH, panel_150::UNIT_HEIGHT + NOTE_H as usize));
    }

    /// Function 02 on the 150: each step of the rocker is the next pair of IPL type and mode,
    /// the mode turning where the type wraps.
    #[test]
    fn the_150s_function_02_steps_through_the_eight_pairs_and_round() {
        let mut p = Panel::new(None, Model::M150);
        for line in RUNNING {
            p.take_line(line);
        }
        let stand = |p: &mut Panel, (ipl, mode): (IplType, Keylock)| p.take_line(&format!("MACHINE| panel keylock {mode} ipl {}", ipl.to_string().to_lowercase()));
        let step = |p: &mut Panel, t: Target| {
            p.local.showing = Showing::SelectIpl;
            let asking = p.press(t).expect("a step asks the machine");
            p.local.held = None;
            asking
        };
        use IplType::{A, B, C, D};
        use Keylock::{Manual as M, Normal as N};
        let pairs = [(A, N), (B, N), (C, N), (D, N), (A, M), (B, M), (C, M), (D, M)];
        for (i, &at) in pairs.iter().enumerate() {
            let next = pairs[(i + 1) % pairs.len()];
            stand(&mut p, at);
            let asking = step(&mut p, Target::Up);
            let mut asks = vec![Ask::Panel(PanelRequest::IplType(next.0))];
            if next.1 != at.1 {
                asks.push(Ask::Panel(PanelRequest::Keylock(next.1)));
            }
            assert_eq!(asking.asks, asks, "up from {at:?}");
            assert_eq!(asking.taken.as_deref(), Some(format!("selected: IPL type {}, {} mode", next.0, mode_word(next.1)).as_str()));
            // and back
            stand(&mut p, next);
            let back = step(&mut p, Target::Down);
            let mut asks = vec![Ask::Panel(PanelRequest::IplType(at.0))];
            if next.1 != at.1 {
                asks.push(Ask::Panel(PanelRequest::Keylock(at.1)));
            }
            assert_eq!(back.asks, asks, "down from {next:?}");
        }
        // the display shows the pair while it is stepped, and Enter takes it and leaves 02
        stand(&mut p, (B, M));
        p.local.showing = Showing::SelectIpl;
        assert_eq!(p.view_150().line, "02   B M");
        assert!(p.press(Target::Enter).is_none());
        assert_eq!(p.local.showing, Showing::Selected(2));
        // the machine's answer to the mode's turn says the panel's words, not the keylock's; a
        // refusal says the machine's
        let reply = |line: &str| match control::read_message(line) {
            Some(Message::Reply(r)) => r,
            other => panic!("{other:?}"),
        };
        let mut taken = HashMap::from([(7, "selected: IPL type A, Manual mode".to_string()), (8, "selected: IPL type D, Normal mode".to_string())]);
        let turned = r#"{"id": 7, "ok": true, "said": ["keylock turned to manual (was normal); the system sees it at its next read of the panel"]}"#;
        assert_eq!(note_for(&mut taken, &reply(turned)), "selected: IPL type A, Manual mode");
        assert_eq!(note_for(&mut taken, &reply(r#"{"id": 8, "ok": false, "error": "no"}"#)), "refused: no");
        assert!(taken.is_empty());
    }

    #[test]
    fn a_note_is_wrapped_in_whole_words_and_cut_at_the_last_row() {
        let fits = |s: &str| s.len() <= 10;
        assert_eq!(wrapped("one two three four", 3, fits), ["one two", "three four"]);
        assert_eq!(wrapped("one two three four five six seven", 2, fits), ["one two", "three four ..."]);
        assert!(wrapped("", 3, fits).is_empty());
    }

    #[test]
    fn the_picture_is_the_unit_edge_to_edge_with_the_status_line_under_it() {
        let mut p = panel(&RUNNING);
        p.say("asked: keylock normal");
        let Ok(img) = p.image() else { return };
        assert_eq!((img.width(), img.height()), (WIDTH, HEIGHT));
        let px = img.pixels();
        let at = |x: usize, y: usize| px[y * WIDTH + x] & 0xff_ffff;
        assert_eq!(at(6, 6), 0xd9d4c3, "the unit's case, from the window's corner");
        assert_eq!(at(WIDTH - 2, HEIGHT - 2), 0xffffff, "the status line's white bar");
        assert_ne!(at(WIDTH - 1, control_panel::UNIT_HEIGHT - 6), 0xffffff, "the unit to the window's edge");
    }
}
