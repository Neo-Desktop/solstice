//! The control socket: what a client of a running machine -- the front panel, the commands, a
//! manager of machines -- says to it and hears from it.  One JSON object per line, both ways;
//! protocol [`PROTOCOL`] (docs/control.md).
//!
//! ```text
//!     machine -> client, first   {"hello": "solstice-control", "protocol": 1, "version": V,
//!                                 "machine": NAME, "dir": DIR, "session": STAMP}
//!     client -> machine          {"id": N, "request": KIND, ...}
//!     machine -> client          {"id": N, "taken": true}            the machine has taken it
//!                                {"id": N, "ok": true, "said": [LINE, ...], ...}
//!                                {"id": N, "ok": false, "error": TEXT}
//!                                {"event": "wire", "line": LINE}     the panel's wire, each line
//! ```
//!
//! The requests ([`Ask`]): `status` (the machine's state, as data), `keylock`, `ipl-type`, `ipl`
//! and `power` (the control panel's), `load` and `eject` (the drives' media), `snapshot`,
//! `panic` and `stop`; on a System/38, `switches`, `load` with no medium (the Load switch) and
//! `power` (its operator/service panel's).  A request the machine performs is queued for it; it says `taken` when
//! it takes one (a load when it starts to fetch what is named), and answers it when it is
//! performed: a change of the panel or of the media
//! once the machine has made it, a snapshot once its package is written, a problem package once
//! the run has ended and written it.  `status` is answered at once.  The socket asks for no
//! authentication: whoever reaches it can operate the machine.

use solstice_host::fs::Duplicate;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use solstice_formats::json::{self, Object, Value};

use crate::config::{IplType, Keylock};
use crate::feed::{PanelPort, Unattached};
use crate::media::{MediaRequest, PanelFunction, PanelRequest, Unit};

/// The protocol this program speaks; a client refuses a machine that speaks another.
pub const PROTOCOL: i64 = 1;
/// The hello's name for the protocol.
pub const HELLO: &str = "solstice-control";
/// How a run stopped by a client's `stop` says it.
pub const STOPPED: &str = "OPERATOR: stop asked on the control port -- stopped cleanly";

/// A request a client makes of a running machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The machine's state, as data: answered at once from the panel's latest facts.
    Status,
    /// A request of the control panel's.
    Panel(PanelRequest),
    /// The medium `media` into `unit`: an image on the machine's host (an absolute path) or a
    /// URL, fetched and decompressed by the machine as `--cdrom` and `--tape` are.
    Load { unit: Unit, media: String },
    /// The drive's medium out.
    Eject(Unit),
    /// A System/38's diskette magazine drive: `media` (a magazine's directory of .imd files or one
    /// for its slot 1, or one slot's .imd file, an absolute path on the machine's host) into
    /// `location` (M1, M2, M1.1-M2.10, S1-S3), or with none `location` emptied.
    Diskette { location: crate::media::Location, media: Option<String> },
    /// A snapshot between two instructions; `stop`: the machine stops once it is taken.
    Snapshot { reason: String, stop: bool },
    /// The machine stops and writes its problem package.
    Panic { reason: String },
    /// The machine stops cleanly, as SIGINT stops it.
    Stop,
    /// A report of the running machine's, written to the session's trace and answered with its
    /// lines; the machine runs on.
    Report { what: Report },
    /// The LAN port's cable pulled out of its wire (`down`) or plugged back in: the link goes
    /// down or comes back as it does when the host's interface says so.
    Link { down: bool },
}

/// The reports a running machine or a snapshot gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    /// The CISC processor's wait census: every task, what it waits on, where.
    Tasks,
}

impl Report {
    /// Every report, as the command line and the control port name them.
    pub const ALL: [Report; 1] = [Report::Tasks];

    /// The report's name.
    pub fn name(self) -> &'static str {
        match self {
            Report::Tasks => "tasks",
        }
    }
}

impl std::str::FromStr for Report {
    type Err = String;
    fn from_str(s: &str) -> Result<Report, String> {
        Report::ALL
            .into_iter()
            .find(|r| r.name() == s.trim())
            .ok_or_else(|| format!("report {}: the reports are: {}", json::quoted(s), Report::ALL.iter().map(|r| r.name()).collect::<Vec<_>>().join(", ")))
    }
}

/// The `drive` of a System/38's diskette magazine drive.
const DISKETTE: &str = "diskette";

fn drive(unit: Unit) -> &'static str {
    unit.name()
}

fn unit_of(v: &Value) -> Result<Unit, String> {
    match v.get("drive").and_then(Value::as_str) {
        None | Some("optical") => Ok(Unit::Optical),
        Some("tape") => Ok(Unit::Tape),
        Some(other) => Err(format!("drive {}: optical, tape or diskette", json::quoted(other))),
    }
}

impl Ask {
    /// The request's word, as `request` spells it.
    pub fn kind(&self) -> &'static str {
        match self {
            Ask::Status => "status",
            Ask::Panel(PanelRequest::CpFunction(_)) => "cpfunction",
            Ask::Panel(PanelRequest::Keylock(_)) => "keylock",
            Ask::Panel(PanelRequest::IplType(_)) => "ipl-type",
            Ask::Panel(PanelRequest::StartIpl { .. }) => "ipl",
            Ask::Panel(PanelRequest::PowerOn | PanelRequest::PowerOff | PanelRequest::EmergencyOff | PanelRequest::PowerFail) => "power",
            Ask::Panel(PanelRequest::AutoImpl(_)) => "auto-impl",
            Ask::Panel(PanelRequest::Switches { .. }) => "switches",
            Ask::Panel(PanelRequest::Load) => "load",
            Ask::Panel(PanelRequest::Key(_)) => "key",
            Ask::Load { .. } | Ask::Diskette { media: Some(_), .. } => "load",
            Ask::Eject(_) | Ask::Diskette { media: None, .. } => "eject",
            Ask::Snapshot { .. } => "snapshot",
            Ask::Panic { .. } => "panic",
            Ask::Stop => "stop",
            Ask::Report { .. } => "report",
            Ask::Link { .. } => "link",
        }
    }

    /// The request as a client sends it, numbered `id`.
    pub fn to_json(&self, id: u64) -> Object {
        let o = Object::new().with("id", id).with("request", self.kind());
        match self {
            Ask::Status | Ask::Stop => o,
            Ask::Panel(PanelRequest::CpFunction(f)) => o.with("function", f.number().to_string()),
            Ask::Panel(PanelRequest::Keylock(k)) => o.with("position", k.name()),
            Ask::Panel(PanelRequest::IplType(t)) => o.with("type", t.letter()),
            Ask::Panel(PanelRequest::StartIpl { ipl_type, keylock }) => {
                o.with("type", ipl_type.map(|t| t.letter())).with("position", keylock.map(|k| k.name()))
            }
            Ask::Panel(PanelRequest::PowerOn) => o.with("state", "on"),
            Ask::Panel(PanelRequest::PowerOff) => o.with("state", "off"),
            Ask::Panel(PanelRequest::EmergencyOff) => o.with("state", "emergency-off"),
            Ask::Panel(PanelRequest::PowerFail) => o.with("state", "fail"),
            Ask::Panel(PanelRequest::AutoImpl(on)) => o.with("state", if *on { "on" } else { "off" }),
            Ask::Panel(PanelRequest::Switches { left, right, maintenance }) => o
                .with("left", left.map(|v| format!("{v:X}")))
                .with("right", right.map(|v| format!("{v:X}")))
                .with("maintenance", *maintenance),
            Ask::Panel(PanelRequest::Load) => o,
            Ask::Panel(PanelRequest::Key(k)) => o.with("key", k.name()),
            Ask::Load { unit, media } => o.with("drive", drive(*unit)).with("media", media.as_str()),
            Ask::Eject(unit) => o.with("drive", drive(*unit)),
            Ask::Diskette { location, media } => o.with("drive", DISKETTE).with("location", location.to_string()).with("media", media.as_deref()),
            Ask::Snapshot { reason, stop } => o.with("reason", reason.as_str()).with("stop", *stop),
            Ask::Panic { reason } => o.with("reason", reason.as_str()),
            Ask::Report { what } => o.with("what", what.name()),
            Ask::Link { down } => o.with("state", if *down { "down" } else { "up" }),
        }
    }

    /// The request a client's line names, or why it names none.
    pub fn from_json(v: &Value) -> Result<Ask, String> {
        let text = |k: &str| v.get(k).and_then(Value::as_str);
        let keylock = |s: &str| s.parse::<Keylock>().map_err(|()| format!("position {}: manual or normal", json::quoted(s)));
        let ipl_type = |s: &str| s.parse::<IplType>().map_err(|_| format!("type {}: A, B, C or D", json::quoted(s)));
        let want = |k: &str| text(k).ok_or_else(|| format!("{}: names no {k}", text("request").unwrap_or("")));
        match text("request") {
            Some("status") => Ok(Ask::Status),
            Some("cpfunction") => want("function")?
                .parse::<PanelFunction>()
                .map(|f| Ask::Panel(PanelRequest::CpFunction(f)))
                .map_err(|why| format!("cpfunction: {why}")),
            Some("keylock") => Ok(Ask::Panel(PanelRequest::Keylock(keylock(want("position")?)?))),
            Some("ipl-type") => Ok(Ask::Panel(PanelRequest::IplType(ipl_type(want("type")?)?))),
            Some("key") => {
                let key = want("key")?;
                key.parse::<crate::media::PanelKey>().map(|k| Ask::Panel(PanelRequest::Key(k))).map_err(|()| format!("key {}: {}", json::quoted(key), crate::media::PanelKey::NAMES))
            }
            Some("ipl") => Ok(Ask::Panel(PanelRequest::StartIpl {
                ipl_type: text("type").map(ipl_type).transpose()?,
                keylock: text("position").map(keylock).transpose()?,
            })),
            Some("power") => match text("state") {
                Some("on") => Ok(Ask::Panel(PanelRequest::PowerOn)),
                Some("off") => Ok(Ask::Panel(PanelRequest::PowerOff)),
                Some("emergency-off") => Ok(Ask::Panel(PanelRequest::EmergencyOff)),
                Some("fail") => Ok(Ask::Panel(PanelRequest::PowerFail)),
                _ => Err("power: state on, off, emergency-off or fail".to_string()),
            },
            Some("auto-impl") => match text("state") {
                Some("on") => Ok(Ask::Panel(PanelRequest::AutoImpl(true))),
                Some("off") => Ok(Ask::Panel(PanelRequest::AutoImpl(false))),
                _ => Err("auto-impl: state on or off".to_string()),
            },
            // the System/38's Load switch: a load that names no medium and no drive
            Some("load") if v.get("media").is_none() && v.get("drive").is_none() => Ok(Ask::Panel(PanelRequest::Load)),
            // a System/38's diskette magazine drive: a magazine, a magazine's slot or an I/O slot, as CPF names them
            Some(request @ ("load" | "eject")) if text("drive") == Some(DISKETTE) => {
                let location = want("location")?.parse::<crate::media::Location>().map_err(|why| format!("{request}: location {why}"))?;
                let media = if request == "load" { Some(want("media")?.to_string()) } else { None };
                Ok(Ask::Diskette { location, media })
            }
            Some("load") => Ok(Ask::Load { unit: unit_of(v)?, media: want("media")?.to_string() }),
            Some("switches") => {
                let position = |k: &str| -> Result<Option<u8>, String> {
                    text(k).map(|s| u8::from_str_radix(s.trim(), 16).ok().filter(|p| *p < 16 && s.trim().len() == 1).ok_or_else(|| format!("switches: {k} {}: one hex digit, 0-F", json::quoted(s)))).transpose()
                };
                let (left, right) = (position("left")?, position("right")?);
                // a switch not named is absent or null, as an Ask's own line writes it
                let maintenance = match v.get("maintenance") {
                    None | Some(Value::Null) => None,
                    Some(m) => Some(m.as_bool().ok_or("switches: maintenance true or false")?),
                };
                if left.is_none() && right.is_none() && maintenance.is_none() {
                    return Err("switches: names none of left, right, maintenance".to_string());
                }
                Ok(Ask::Panel(PanelRequest::Switches { left, right, maintenance }))
            }
            Some("eject") => Ok(Ask::Eject(unit_of(v)?)),
            Some("snapshot") => Ok(Ask::Snapshot {
                reason: text("reason").unwrap_or("").to_string(),
                stop: v.get("stop").and_then(Value::as_bool).unwrap_or(false),
            }),
            Some("panic") => Ok(Ask::Panic { reason: text("reason").unwrap_or("").to_string() }),
            Some("stop") => Ok(Ask::Stop),
            Some("report") => Ok(Ask::Report { what: text("what").unwrap_or("tasks").parse()? }),
            Some("link") => match text("state") {
                Some("down") => Ok(Ask::Link { down: true }),
                Some("up") => Ok(Ask::Link { down: false }),
                _ => Err("link: state down or up".to_string()),
            },
            Some(other) => Err(format!(
                "request {}: one of status, keylock, ipl-type, ipl, power, load, eject, snapshot, panic, stop, report, link, switches",
                json::quoted(other)
            )),
            None => Err("no request".to_string()),
        }
    }
}

// ---- the machine's side ---------------------------------------------------------------------

/// What the machine is asked to perform, the media of a load resolved on the machine's host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Panel(PanelRequest),
    Media(MediaRequest),
    Save(crate::snapshot::Request),
    Stop,
    /// `Ask::Report`: the report named, into the trace and the answer; the run goes on.
    Report(Report),
    /// `Ask::Link`: the LAN port's cable pulled out (`down`) or plugged back in.
    Link { down: bool },
}

/// A command from a client, with the answer it is owed.
#[derive(Debug)]
pub struct Inbound {
    pub command: Command,
    pub answer: Answer,
}

/// Where a request's answer goes: the connection it came on, and its `id` as the client wrote it.
#[derive(Clone)]
pub struct Answer {
    port: PanelPort,
    conn: u64,
    id: Value,
}

impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Answer(connection {}, id {})", self.conn, self.id.dump())
    }
}

impl PartialEq for Answer {
    fn eq(&self, other: &Answer) -> bool {
        self.conn == other.conn && self.id == other.id
    }
}

impl Eq for Answer {}

impl Answer {
    pub(crate) fn new(port: PanelPort, conn: u64, id: Value) -> Answer {
        Answer { port, conn, id }
    }

    /// The machine has taken the request from its queue; the answer follows when it is performed.
    pub fn taken(&self) {
        let o = Object::new().with("id", self.id.clone()).with("taken", true);
        self.port.answer(self.conn, &Value::from(o).dump());
    }

    /// Performed: what the machine said of it, and `more` beside.
    pub fn done(&self, said: &[String], more: Object) {
        let mut o = Object::new().with("id", self.id.clone()).with("ok", true).with("said", said.to_vec());
        for (k, v) in more.iter() {
            o.set(k, v.clone());
        }
        self.port.answer(self.conn, &Value::from(o).dump());
    }

    /// Refused, or failed: why.
    pub fn refused(&self, why: &str) {
        self.port.answer(self.conn, &refusal(&self.id, why));
    }

    /// `Ok(said)` performed, `Err(why)` refused.
    pub fn outcome(&self, outcome: Result<Vec<String>, String>) {
        match outcome {
            Ok(said) => self.done(&said, Object::new()),
            Err(why) => self.refused(&why),
        }
    }
}

/// A refusal's line: of the request `id`, or (null) of the connection.
pub(crate) fn refusal(id: &Value, why: &str) -> String {
    Value::from(Object::new().with("id", id.clone()).with("ok", false).with("error", why)).dump()
}

/// The hello a machine says first on each connection.
pub fn hello(machine: &Path, session: &Path) -> String {
    let name = machine.file_name().map_or_else(|| machine.display().to_string(), |n| n.to_string_lossy().to_string());
    let stamp = session.file_name().map_or_else(String::new, |n| n.to_string_lossy().to_string());
    Value::from(
        Object::new()
            .with("hello", HELLO)
            .with("protocol", PROTOCOL)
            .with("version", crate::version::line())
            .with("machine", name)
            .with("dir", machine.display().to_string())
            .with("session", stamp),
    )
    .dump()
}

/// The debugger's part of `status`, when the run has one: `debug` {`state` (`running` or
/// `paused`), `reason`, `step` and `pc` of the pause, `client`, `access`}; while it holds the
/// machine paused, the machine's `state` is `paused`.
pub fn debugger(o: &mut Object, h: &crate::debug::DebugHandle) {
    use crate::debug::DebugState;
    let state = h.state();
    let mut d = Object::new().with("state", state.name()).with("client", h.controller()).with("access", h.access().name());
    if let DebugState::Paused(reason) = &state {
        d.set("reason", reason.name());
        if let Some(rec) = h.last_stop() {
            d.set("step", rec.step);
            d.set("pc", crate::debug::hex(rec.pc));
        }
        o.set("state", "paused");
    }
    o.set("debug", d);
}

/// One line of the panel's wire, as the socket carries it.
pub fn event(line: &str) -> String {
    Value::from(Object::new().with("event", "wire").with("line", line)).dump()
}

/// The machine's state, as `status` answers it, from the panel's latest chassis facts and the
/// display on its panel (`None`: dark).
pub fn status(facts: &[String], panel: Option<&str>) -> Object {
    use crate::viewer::{self, Fact};
    let text = |s: &Option<String>| s.as_deref().map_or(Value::Null, Value::from);
    let mut o = Object::new();
    let mut disks = Vec::new();
    let mut printers = Vec::new();
    let mut diskettes = Vec::new();
    for line in facts {
        let Some((_, fact)) = viewer::parse_fact(line) else { continue };
        match fact {
            Fact::Machine { name, dir } => {
                o.set("machine", name);
                o.set("dir", dir);
            }
            Fact::State { state, step, wall } => {
                o.set("state", state);
                o.set("step", step);
                o.set("wall", wall);
            }
            Fact::Console { port, clients, station, addresses, .. } => {
                o.set(
                    "console",
                    Object::new()
                        .with("port", port.map(u64::from))
                        .with("clients", clients)
                        .with("station", text(&station))
                        .with("addresses", addresses),
                );
            }
            Fact::Dasd { path, locked, unit, .. } => {
                disks.push(Value::from(Object::new().with("image", text(&path)).with("unit", text(&unit)).with("locked", locked)));
            }
            Fact::Optical { path, volume } => {
                o.set("optical", Object::new().with("image", text(&path)).with("volume", text(&volume)));
            }
            Fact::Tape { path, volume } => {
                o.set("tape", Object::new().with("image", text(&path)).with("volume", text(&volume)));
            }
            Fact::Diskette { place, held } => {
                for d in held {
                    diskettes.push(Value::from(
                        Object::new().with("location", place.as_str()).with("position", u64::from(d.position)).with("volume", text(&d.volume)).with("file", text(&d.file)),
                    ));
                }
            }
            Fact::Printer { address, device, bound, jobs, pages, output } => printers.push(Value::from(
                Object::new()
                    .with("address", address)
                    .with("device", device)
                    .with("bound", bound)
                    .with("jobs", jobs)
                    .with("pages", pages)
                    .with("output", output),
            )),
            Fact::Lan { tap, mac, up, failed, ended } => {
                o.set("lan", Object::new().with("tap", text(&tap)).with("mac", text(&mac)).with("up", up).with("failed", failed).with("ended", ended));
            }
            Fact::Sp { serial, model } => {
                o.set("service_processor", Object::new().with("serial", text(&serial)).with("model", text(&model)));
            }
            Fact::Clock { offset } => {
                o.set("clock_offset_seconds", offset);
            }
            Fact::Panel { keylock, ipl_type } => {
                o.set("keylock", keylock);
                o.set("ipl_type", ipl_type);
            }
            Fact::Lcd { text: shown } => {
                o.set("panel_display", shown);
            }
            Fact::Notice { text: notice } => {
                o.set("notice", text(&notice));
            }
            Fact::Version { line } => {
                o.set("version", line);
            }
            Fact::S38(p) => {
                let checks: Vec<Value> = p.checks.split(',').filter(|c| !c.is_empty()).map(Value::from).collect();
                o.set(
                    "s38_panel",
                    Object::new()
                        .with("left", format!("{:X}", p.left))
                        .with("left_name", crate::s38_panel::position_name(&crate::s38_panel::LEFT, p.left))
                        .with("right", format!("{:X}", p.right))
                        .with("right_name", crate::s38_panel::position_name(&crate::s38_panel::RIGHT, p.right))
                        .with("maintenance", p.maintenance)
                        .with("auto_impl", p.auto_impl)
                        .with(
                            "lights",
                            Object::new()
                                .with("control_supply", p.power)
                                .with("checks", checks)
                                .with("indicator", format!("{:04X}", p.indicator))
                                .with("run", p.run)
                                .with("io", p.io)
                                .with("manual", p.manual),
                        ),
                );
            }
        }
    }
    o.set("disks", disks);
    o.set("printers", printers);
    if !diskettes.is_empty() {
        o.set("diskettes", diskettes);
    }
    let display = panel.and_then(viewer::parse_display);
    o.set(
        "src",
        display.as_ref().and_then(|d| d.words.get(&11)).map_or(Value::Null, |w| Value::from(format!("{w:08X}"))),
    );
    o.set(
        "functions",
        display.map_or(Value::Null, |d| {
            let mut f = Object::new();
            for (n, w) in &d.words {
                f.set(&n.to_string(), format!("{w:08X}"));
            }
            Value::from(f)
        }),
    );
    o
}

// ---- a client ---------------------------------------------------------------------------------

/// What a machine says first.
#[derive(Clone, Debug, PartialEq)]
pub struct Hello {
    pub protocol: i64,
    pub version: String,
    pub machine: String,
    pub dir: String,
    pub session: String,
}

/// A request's answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub id: u64,
    pub ok: bool,
    /// What the machine said of it (its operator log's lines).
    pub said: Vec<String>,
    /// Why it was refused, or failed.
    pub error: Option<String>,
    /// The whole answer, for what a request answers beside (`status`, a package's path).
    pub body: Value,
}

/// One line from the machine.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    /// A line of the panel's wire.
    Wire(String),
    /// The machine took the request numbered so.
    Taken(u64),
    Reply(Reply),
}

/// A client's way of asking: shared by whatever reads the machine's lines and whatever asks.
#[derive(Clone)]
pub struct Client {
    out: Arc<Mutex<TcpStream>>,
    next: Arc<AtomicU64>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Client")
    }
}

impl Client {
    /// Send `ask`; returns its id, which its reply carries.
    pub fn ask(&self, ask: &Ask) -> std::io::Result<u64> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let line = format!("{}\n", Value::from(ask.to_json(id)).dump());
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        out.write_all(line.as_bytes())?;
        Ok(id)
    }
}

fn read_reply(v: &Value) -> Option<Reply> {
    let id = v.get("id").and_then(Value::as_i64)?;
    Some(Reply {
        id: u64::try_from(id).ok()?,
        ok: v.get("ok").and_then(Value::as_bool).unwrap_or(false),
        said: v.get("said").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
        error: v.get("error").and_then(Value::as_str).map(str::to_string),
        body: v.clone(),
    })
}

/// One line as a client reads it: a line of the wire, an answer, or nothing it knows.
pub fn read_message(line: &str) -> Option<Message> {
    let v = json::parse(line).ok()?;
    match v.get("event").and_then(Value::as_str) {
        Some("wire") => v.get("line").and_then(Value::as_str).map(|l| Message::Wire(l.to_string())),
        Some(_) => None,
        None if v.get("taken").and_then(Value::as_bool) == Some(true) => {
            v.get("id").and_then(Value::as_i64).and_then(|id| u64::try_from(id).ok()).map(Message::Taken)
        }
        None => read_reply(&v).map(Message::Reply),
    }
}

/// Connect to the control socket of the machine running in `machine`: its hello, a client to
/// ask with, and what it says from then on, read on a thread of its own (the channel closes
/// when the machine's run ends or the connection goes).
pub fn connect(machine: &Path) -> Result<(Client, Hello, Receiver<Message>), Unattached> {
    let conn = crate::feed::connect(machine)?;
    let at = conn.peer_addr().unwrap_or_else(|_| std::net::SocketAddr::from(([127, 0, 0, 1], 0)));
    let spoke = |why: String| Unattached::Spoke(at, why);
    let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
    let out = conn.duplicate().map_err(|e| Unattached::Failed(at, e))?;
    let mut reader = BufReader::new(conn);
    let mut first = String::new();
    reader.read_line(&mut first).map_err(|e| spoke(format!("no hello: {}", crate::link::strerror(&e))))?;
    let v = json::parse(first.trim_end()).map_err(|e| spoke(format!("its first line is not JSON: {e}")))?;
    let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if let Some(why) = v.get("error").and_then(Value::as_str) {
        return Err(spoke(format!("it refused the connection: {why}")));
    }
    if v.get("hello").and_then(Value::as_str) != Some(HELLO) {
        return Err(spoke("its first line is no solstice-control hello".to_string()));
    }
    let hello = Hello {
        protocol: v.get("protocol").and_then(Value::as_i64).unwrap_or(0),
        version: text("version"),
        machine: text("machine"),
        dir: text("dir"),
        session: text("session"),
    };
    if hello.protocol != PROTOCOL {
        return Err(spoke(format!("it speaks control protocol {}; this program speaks {PROTOCOL} ({})", hello.protocol, hello.version)));
    }
    let _ = reader.get_ref().set_read_timeout(None);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    if let Some(m) = read_message(line.trim_end_matches(['\n', '\r'])) {
                        if tx.send(m).is_err() {
                            return;
                        }
                    }
                }
            }
        }
    });
    Ok((Client { out: Arc::new(Mutex::new(out)), next: Arc::new(AtomicU64::new(1)) }, hello, rx))
}

/// Why a request had no answer.
#[derive(Debug)]
pub enum Unanswered {
    /// No machine to ask.
    Unattached(Unattached),
    /// The request could not be sent.
    Unsent(String),
    /// The machine's run ended, or the connection went, before it answered.
    Ended,
    /// The machine did not take the request within the wait.
    Untaken(Duration),
    /// The machine took the request, and did not answer within the wait.
    Timeout(Duration),
}

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unanswered::Unattached(why) => write!(f, "{why}"),
            Unanswered::Unsent(why) => write!(f, "the request could not be sent: {why}"),
            Unanswered::Ended => f.write_str("the machine's run ended before it answered"),
            Unanswered::Untaken(wait) => write!(f, "the machine did not take the request in {:.0} s", wait.as_secs_f64()),
            Unanswered::Timeout(wait) => write!(f, "the machine took the request and did not answer in {:.0} s", wait.as_secs_f64()),
        }
    }
}

/// How long a command waits for the machine to take its request.
pub const TAKE_SECONDS: u64 = 5;

/// `ask` of the machine running in `machine`, and its answer: the machine takes it within
/// [`TAKE_SECONDS`] and answers it within `wait` of taking it.
pub fn ask_once(machine: &Path, ask: &Ask, wait: Duration) -> Result<Reply, Unanswered> {
    let (client, _, rx) = connect(machine).map_err(Unanswered::Unattached)?;
    let id = client.ask(ask).map_err(|e| Unanswered::Unsent(crate::link::strerror(&e)))?;
    let take = Duration::from_secs(TAKE_SECONDS);
    let mut until = Instant::now() + take;
    let mut taken = false;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Message::Reply(r)) if r.id == id => return Ok(r),
            Ok(Message::Taken(t)) if t == id && !taken => {
                taken = true;
                until = Instant::now() + wait;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => return Err(if taken { Unanswered::Timeout(wait) } else { Unanswered::Untaken(take) }),
            Err(RecvTimeoutError::Disconnected) => return Err(Unanswered::Ended),
        }
    }
}

/// A command's report of an answer: each line the machine said, or why it refused.  Returns
/// the exit status (0 performed, 1 refused or unanswered, 2 no machine to ask).
pub fn report(what: &str, answer: Result<Reply, Unanswered>) -> i32 {
    match answer {
        Ok(r) if r.ok => {
            for line in &r.said {
                println!("{line}");
            }
            0
        }
        Ok(r) => {
            eprintln!("{what}: refused: {}", r.error.as_deref().unwrap_or("no reason given"));
            1
        }
        Err(Unanswered::Unattached(why)) if why.none_running() => {
            eprintln!("{what}: no machine is running ({why})");
            2
        }
        Err(e) => {
            eprintln!("{what}: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpfunction_rejects_out_of_range_and_non_decimal_input() {
        for invalid in ["", "-1", "+1", "256", "99999999999999999", "1.5", "0xff", " 21", "21 ", "a"] {
            let value = Value::from(Object::new().with("request", "cpfunction").with("function", invalid));
            assert!(Ask::from_json(&value).is_err(), "{invalid}");
        }
        for valid in ["0", "1", "04", "21", "99", "255"] {
            assert!(valid.parse::<PanelFunction>().is_ok(), "{valid}");
        }
    }

    #[test]
    fn cpfunction_refuses_the_panels_own_functions_02_and_03() {
        for (number, request) in [("2", "ipl-type"), ("02", "ipl-type"), ("3", "ipl"), ("003", "ipl")] {
            let value = Value::from(Object::new().with("request", "cpfunction").with("function", number));
            let why = Ask::from_json(&value).unwrap_err();
            assert!(why.ends_with(&format!("ask for it with {request}")), "{number}: {why}");
        }
        assert!(PanelFunction::try_from(2).is_err() && PanelFunction::try_from(3).is_err());
    }

    #[test]
    fn a_key_request_names_one_of_the_panels_keys() {
        for key in crate::media::PanelKey::ALL {
            let ask = Ask::Panel(PanelRequest::Key(key));
            assert_eq!(ask.kind(), "key");
            assert_eq!(Ask::from_json(&Value::from(ask.to_json(1))), Ok(ask), "{}", key.name());
        }
        for refused in [Some("power-on"), Some("select"), Some(""), None] {
            let mut o = Object::new().with("request", "key");
            if let Some(k) = refused {
                o = o.with("key", k);
            }
            assert!(Ask::from_json(&Value::from(o)).is_err(), "{refused:?}");
        }
        assert_eq!("Select-Up".parse(), Ok(crate::media::PanelKey::SelectUp));
    }

    #[test]
    fn every_request_reads_back_as_written() {
        let asks = [
            Ask::Status,
            Ask::Panel(PanelRequest::CpFunction(PanelFunction::try_from(65).unwrap())),
            Ask::Panel(PanelRequest::CpFunction(PanelFunction::try_from(21).unwrap())),
            Ask::Panel(PanelRequest::CpFunction(PanelFunction::try_from(0).unwrap())),
            Ask::Panel(PanelRequest::CpFunction(PanelFunction::try_from(255).unwrap())),
            Ask::Panel(PanelRequest::Keylock(Keylock::Normal)),
            Ask::Panel(PanelRequest::IplType(IplType::B)),
            Ask::Panel(PanelRequest::StartIpl { ipl_type: None, keylock: None }),
            Ask::Panel(PanelRequest::StartIpl { ipl_type: Some(IplType::D), keylock: Some(Keylock::Manual) }),
            Ask::Panel(PanelRequest::PowerOn),
            Ask::Panel(PanelRequest::PowerOff),
            Ask::Panel(PanelRequest::EmergencyOff),
            Ask::Panel(PanelRequest::PowerFail),
            Ask::Panel(PanelRequest::AutoImpl(true)),
            Ask::Panel(PanelRequest::AutoImpl(false)),
            Ask::Panel(PanelRequest::CpFunction(PanelFunction::try_from(23).unwrap())),
            Ask::Load { unit: Unit::Optical, media: "/media/I_BASE_01.iso".into() },
            Ask::Load { unit: Unit::Tape, media: "https://example.invalid/t.tap".into() },
            Ask::Eject(Unit::Tape),
            Ask::Diskette { location: crate::media::Location::M2, media: Some("/media/slv2".into()) },
            Ask::Diskette { location: crate::media::Location::Slot(1), media: None },
            Ask::Snapshot { reason: "before the PTFs".into(), stop: true },
            Ask::Panic { reason: "hung at C6004031".into() },
            Ask::Stop,
            Ask::Link { down: true },
            Ask::Link { down: false },
        ];
        for ask in asks {
            let line = Value::from(ask.to_json(7)).dump();
            let v = json::parse(&line).unwrap();
            assert_eq!(v.get("id").and_then(Value::as_i64), Some(7), "{line}");
            assert_eq!(Ask::from_json(&v), Ok(ask), "{line}");
        }
    }

    #[test]
    fn a_request_the_machine_does_not_perform_is_named() {
        let refused = |text: &str| Ask::from_json(&json::parse(text).unwrap()).unwrap_err();
        assert_eq!(refused(r#"{"id": 1}"#), "no request");
        assert!(refused(r#"{"id": 1, "request": "reboot"}"#).starts_with("request \"reboot\": one of status"));
        assert_eq!(Ask::from_json(&json::parse(r#"{"id": 1, "request": "load"}"#).unwrap()), Ok(Ask::Panel(PanelRequest::Load)), "a load naming no medium: the Load switch");
        let sw = Ask::from_json(&json::parse(r#"{"id": 1, "request": "switches", "left": "5", "maintenance": false}"#).unwrap());
        assert_eq!(sw, Ok(Ask::Panel(PanelRequest::Switches { left: Some(5), right: None, maintenance: Some(false) })));
        assert_eq!(Ask::from_json(&Value::from(sw.clone().unwrap().to_json(1))), sw, "the request as a client sends it reads back");
        let left = Ask::Panel(PanelRequest::Switches { left: Some(2), right: None, maintenance: None });
        assert_eq!(Ask::from_json(&Value::from(left.to_json(1))), Ok(left), "one switch named, the others left as they stand");
        assert_eq!(refused(r#"{"id": 1, "request": "switches"}"#), "switches: names none of left, right, maintenance");
        // one switch named: the others go as null, and come back unnamed
        for one in [
            PanelRequest::Switches { left: Some(6), right: None, maintenance: None },
            PanelRequest::Switches { left: None, right: Some(15), maintenance: None },
            PanelRequest::Switches { left: None, right: None, maintenance: Some(true) },
        ] {
            let ask = Ask::Panel(one);
            assert_eq!(Ask::from_json(&Value::from(ask.to_json(1))), Ok(ask));
        }
        assert_eq!(refused(r#"{"id": 1, "request": "switches", "right": "10"}"#), "switches: right \"10\": one hex digit, 0-F");
        assert_eq!(refused(r#"{"id": 1, "request": "keylock"}"#), "keylock: names no position");
        assert_eq!(refused(r#"{"id": 1, "request": "keylock", "position": "auto"}"#), "position \"auto\": manual or normal");
        assert_eq!(refused(r#"{"id": 1, "request": "power", "state": "maybe"}"#), "power: state on, off, emergency-off or fail");
        assert_eq!(refused(r#"{"id": 1, "request": "eject", "drive": "floppy"}"#), "drive \"floppy\": optical, tape or diskette");
        assert_eq!(refused(r#"{"id": 1, "request": "eject", "drive": "diskette"}"#), "eject: names no location");
        assert!(refused(r#"{"id": 1, "request": "load", "drive": "diskette", "location": "M3", "media": "/m"}"#).starts_with("load: location M3: the diskette magazine drive's places are M1, M2"));
        assert_eq!(refused(r#"{"id": 1, "request": "load", "drive": "diskette", "location": "S1"}"#), "load: names no media");
        assert_eq!(refused(r#"{"id": 1, "request": "load", "drive": "tape"}"#), "load: names no media");
    }

    #[test]
    fn a_line_reads_as_a_wire_line_or_an_answer() {
        assert_eq!(read_message(&event("PANEL| step 5 fn11 C6004031")), Some(Message::Wire("PANEL| step 5 fn11 C6004031".into())));
        let answer = r#"{"id": 3, "ok": false, "error": "the keylock is in normal"}"#;
        let Some(Message::Reply(r)) = read_message(answer) else { panic!() };
        assert_eq!((r.id, r.ok, r.error.as_deref(), r.said.len()), (3, false, Some("the keylock is in normal"), 0));
        assert_eq!(read_message(r#"{"id": 4, "taken": true}"#), Some(Message::Taken(4)));
        assert_eq!(read_message("not json"), None);
        assert_eq!(read_message(r#"{"event": "something else"}"#), None);
    }

    #[test]
    fn status_reads_the_facts_and_the_display() {
        let facts = [
            "MACHINE| machine m /tmp/m".to_string(),
            "MACHINE| state running 120 4.5".to_string(),
            "MACHINE| panel keylock normal ipl B".to_string(),
        ];
        let s = Value::from(status(&facts, Some("PANEL| step 5 fn11 C6004031  fn12 00000001")));
        assert_eq!(s.get("machine").and_then(Value::as_str), Some("m"));
        assert_eq!(s.get("state").and_then(Value::as_str), Some("running"));
        assert_eq!(s.get("keylock").and_then(Value::as_str), Some("normal"));
        assert_eq!(s.get("ipl_type").and_then(Value::as_str), Some("B"));
        assert_eq!(s.get("src").and_then(Value::as_str), Some("C6004031"));
        assert_eq!(s.get("functions").and_then(|f| f.get("12")).and_then(Value::as_str), Some("00000001"));
        assert_eq!(Value::from(status(&[], None)).get("src"), Some(&Value::Null));
    }
}

/// A control port served as a run serves it, for the clients' tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use super::{Command, Inbound};
    use crate::feed::PanelPort;

    /// A machine directory whose session `s` is current, its lock held, and its control port
    /// open on the loopback address.
    pub(crate) struct Served {
        pub dir: PathBuf,
        pub port: PanelPort,
        _lock: std::fs::File,
    }

    impl Served {
        pub(crate) fn new(name: &str) -> Served {
            let dir = std::env::temp_dir().join(format!("solstice-served-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let session = dir.join(crate::session::SESSIONS).join("s");
            std::fs::create_dir_all(&session).unwrap();
            crate::session::point_current(&dir, "s").unwrap();
            let lock = std::fs::File::create(dir.join(crate::session::LOCK)).unwrap();
            assert!(crate::sys::lock_exclusive(&lock));
            let port = PanelPort::open(Some((&crate::config::Listen::default(), &session.join(crate::feed::PORT_FILE))), &dir, &mut |_| {});
            Served { dir, port, _lock: lock }
        }

        /// The commands the clients sent, once at least one has come (within two seconds).
        pub(crate) fn inbound(&self) -> Vec<Inbound> {
            let until = Instant::now() + Duration::from_secs(2);
            loop {
                let got = self.port.take();
                if !got.is_empty() || Instant::now() > until {
                    return got;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        /// The one command a client sent, answered `ok` with nothing said.
        pub(crate) fn command(&self) -> Command {
            let mut got = self.inbound();
            assert_eq!(got.len(), 1, "{got:?}");
            let Inbound { command, answer } = got.remove(0);
            answer.done(&[], Default::default());
            command
        }

        /// Whether no command came in a tenth of a second.
        pub(crate) fn none(&self) -> bool {
            std::thread::sleep(Duration::from_millis(100));
            self.port.take().is_empty()
        }
    }

    impl Drop for Served {
        fn drop(&mut self) {
            self.port.close();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}
