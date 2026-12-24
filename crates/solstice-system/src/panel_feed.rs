//! The MACHINE| wire: the run's chassis facts, one line per fact, for the machine console.
//!
//! The front panel's wire (`feed`: the control port, named in `control.port` in the session) carries `PANEL|` and
//! `ACT|` lines.  This family rides beside them on the same wire, under the same discipline: a
//! viewer that cannot keep up drops lines and is counted, and the run never waits for one.
//! Every fact is re-sent when it changes and the current set is part of the attach SNAPSHOT,
//! so a viewer joining late sees the whole chassis.
//!
//! ```text
//!     MACHINE| machine <name> <dir>
//!     MACHINE| state <booting|running|standby|stopped> <step> <wall-seconds>
//!     MACHINE| console port <n|none> clients <k> [station <type-model>]
//!     MACHINE| dasd <path|none> <locked|free> [unit <type-model>] [n <index>]
//!     MACHINE| optical <path|none> volume <id|->          (a machine with an optical drive)
//!     MACHINE| diskette <M1|M2|S1|S2|S3> [<position> <volume|-> <file|->]...   (a System/38's)
//!     MACHINE| printer <P.S> <type-model> <bound|unbound> jobs <n> pages <n> output <dir>
//!     MACHINE| lan <tap|none> mac <mac> link <up|down> [adapter failed] [wire ended]
//!     MACHINE| sp serial <s> model <m>
//!     MACHINE| clock offset <+seconds>
//!     MACHINE| panel keylock <position> ipl <type>
//!     MACHINE| notice <text|->
//!     MACHINE| s38 switches <L> <R> maintenance <on|off> [auto_impl on] power <on|off> checks <list|->
//!              indicator <XXXX> manual <on|off> run <on|off> io <on|off>
//! ```
//!
//! The run side publishes through [`PanelFeed::publish`] from wherever a fact is known: the console
//! link's accept and leave (on the link's thread), the media poller's apply, the panel's run
//! wrapper (machine, state, dasd, sp).  Facts published before the port opens are kept and
//! flushed into it when it opens.  A fact CHANGE is also echoed into the trace -- but the trace
//! is the machine's thread's, so the echo is queued ([`PanelFeed::take_echo`]) and said there.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

pub const PREFIX: &str = "MACHINE|";
/// The facts, in the family's order (the LAN port's sorts just before the service processor's).
pub const KEYS: [&str; 16] = ["machine", "state", "console", "dasd", "optical", "tape", "diskette", "printer", "lan", "sp", "clock", "panel", "notice", "version", "s38", "lcd"];
/// `standby`: the service processor is up and the processor has no power.
pub const STATES: [&str; 4] = ["booting", "running", "standby", "stopped"];
pub const LOOPBACK: &str = "127.0.0.1";

/// One token: a path or name with no whitespace inside (a viewer parses on whitespace at the
/// ends of a line; an inner space in a path is kept as-is and still parses).
fn tok(s: Option<&str>, empty: &str) -> String {
    let s = s.unwrap_or("").trim();
    if s.is_empty() { empty.to_string() } else { s.to_string() }
}

fn name_tok(s: Option<&str>, empty: &str) -> String {
    tok(s, empty).replace(' ', "_")
}

pub fn line_machine(name: &str, directory: &str) -> String {
    format!("{PREFIX} machine {} {}", name_tok(Some(name), "-"), tok(Some(directory), "-"))
}

pub fn line_state(state: &str, step: u64, wall: f64) -> String {
    format!("{PREFIX} state {state} {step} {wall:.1}")
}

/// The console fact of a display a plain terminal draws (a twinax controller's own code drives
/// it): the console line with the word `terminal` at its end.
pub fn line_console_terminal(port: u16, clients: usize, station: Option<&str>, addresses: &[IpAddr]) -> String {
    format!("{} terminal", line_console(Some(port), clients, station, addresses))
}

/// `station` is the declared display station, `TYPE-MODEL` (`3477-FC`); a line without one
/// still parses, as a viewer reads a machine that names none.  `addresses` are the ones the
/// listener binds, comma-separated, written only when they are not [`LOOPBACK`] alone.
pub fn line_console(port: Option<u16>, clients: usize, station: Option<&str>, addresses: &[IpAddr]) -> String {
    let mut line = format!("{PREFIX} console port {} clients {clients}", port.map_or("none".to_string(), |p| p.to_string()));
    if let Some(station) = station.filter(|s| !s.is_empty()) {
        line.push_str(&format!(" station {}", name_tok(Some(station), "-")));
    }
    let spelled: Vec<String> = addresses.iter().map(IpAddr::to_string).collect();
    if port.is_some() && !spelled.is_empty() && spelled != [LOOPBACK] {
        line.push_str(&format!(" address {}", spelled.join(",")));
    }
    line
}

/// `unit` is the declared disk unit, `TYPE-MODEL` (`6606-050`); `index` is the unit's place
/// among the disk units: 0 the load source (the line as it always was), 1.. a further unit.
pub fn line_dasd(path: Option<&str>, locked: bool, unit: Option<&str>, index: usize) -> String {
    let mut line = format!("{PREFIX} dasd {} {}", tok(path, "none"), if locked { "locked" } else { "free" });
    if let Some(unit) = unit.filter(|u| !u.is_empty()) {
        line.push_str(&format!(" unit {}", name_tok(Some(unit), "-")));
    }
    if index != 0 {
        line.push_str(&format!(" n {index}"));
    }
    line
}

/// A System/38's diskette magazine drive at `place` (`M1`, `M2`, `S1`-`S3`): each diskette it
/// holds, its position, its volume and the file it is kept in; none when the place is empty.
pub fn line_diskette(place: &str, held: &[(u8, &str, Option<&str>)]) -> String {
    let mut line = format!("{PREFIX} diskette {place}");
    for (position, volume, file) in held {
        line.push_str(&format!(" {position} {} {}", name_tok(Some(volume), "-"), name_tok(*file, "-")));
    }
    line
}

pub fn line_optical(path: Option<&str>, volume: Option<&str>) -> String {
    format!("{PREFIX} optical {} volume {}", tok(path, "none"), name_tok(volume, "-"))
}

pub fn line_tape(path: Option<&str>, volume: Option<&str>) -> String {
    format!("{PREFIX} tape {} volume {}", tok(path, "none"), name_tok(volume, "-"))
}

/// A twinax printer: its address (`3.0`), its device (`3812-1`), whether a writer holds it (its
/// LU-LU session is bound), the jobs begun and pages printed on in the run, and the folder its
/// jobs go into, last (a path may hold a space).
pub fn line_printer(address: &str, device: &str, bound: bool, jobs: u64, pages: u64, output: &str) -> String {
    format!(
        "{PREFIX} printer {} {} {} jobs {jobs} pages {pages} output {}",
        name_tok(Some(address), "-"),
        name_tok(Some(device), "-"),
        if bound { "bound" } else { "unbound" },
        tok(Some(output), "-")
    )
}

pub fn line_sp(serial: Option<&str>, model: Option<&str>) -> String {
    format!("{PREFIX} sp serial {} model {}", name_tok(serial, "-"), name_tok(model, "-"))
}

/// The guest's clock: the service processor's battery clock less the host's clock, in seconds
/// (zero while the guest keeps the host's time; what the operator set it to otherwise).  A viewer
/// shows the guest's time as its own clock plus the offset.
pub fn line_clock(offset_seconds: f64) -> String {
    format!("{PREFIX} clock offset {offset_seconds:+.3}")
}

/// The control panel's selections: the keylock's position (`manual`, ...) and the IPL type the
/// next IPL takes.
/// What the control panel's own display shows (a B10's sixteen characters), spaces as `_`.
pub fn line_lcd(text: &str) -> String {
    format!("{PREFIX} lcd {}", text.replace(' ', "_"))
}

pub fn line_panel(keylock: &str, ipl_type: &str) -> String {
    format!("{PREFIX} panel keylock {} ipl {}", name_tok(Some(keylock), "-"), name_tok(Some(ipl_type), "-"))
}

/// The System/38's operator/service panel, as [`line_s38`] writes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct S38Line {
    /// The rotary switches' positions (0-F) and the maintenance mode switch.
    pub left: u8,
    pub right: u8,
    pub maintenance: bool,
    /// The Auto-IMPL switch, on the line only when it is on (a line without it is the line as it
    /// was before the switch).
    pub auto_impl: bool,
    /// The system has power (the Power On switch's backlight; Control Supply is on whenever
    /// the chassis runs).
    pub power: bool,
    /// The check lights lit, comma-separated, from `power`, `thermal`, `sca`, `machine`.
    pub checks: String,
    /// The condition indicators as their four hex digits.
    pub indicator: u16,
    pub manual: bool,
    pub run: bool,
    pub io: bool,
}

/// The System/38's operator/service panel: its switches and its lights (`s38_panel`).  Run and
/// I/O, which move with every look, are its last words and are not echoed into the trace.
pub fn line_s38(l: &S38Line) -> String {
    let on = |b: bool| if b { "on" } else { "off" };
    format!(
        "{PREFIX} s38 switches {:X} {:X} maintenance {}{} power {} checks {} indicator {:04X} manual {} run {} io {}",
        l.left & 0xF,
        l.right & 0xF,
        on(l.maintenance),
        if l.auto_impl { " auto_impl on" } else { "" },
        on(l.power),
        tok(Some(&l.checks), "-"),
        l.indicator,
        on(l.manual),
        on(l.run),
        on(l.io)
    )
}

/// The program the run is: its version and build, as `solstice --version` says them.
pub fn line_version(line: &str) -> String {
    format!("{PREFIX} version {line}")
}

/// What the machine says at its front panel in its own words -- why a power-on was refused --
/// or `-` when it has nothing to say.  It is not a system reference code.
pub fn line_notice(text: Option<&str>) -> String {
    format!("{PREFIX} notice {}", tok(text, "-"))
}

pub fn line_lan(tap: Option<&str>, mac: Option<&str>, up: bool, failed: bool, ended: bool) -> String {
    format!(
        "{PREFIX} lan {} mac {} link {}{}{}",
        name_tok(tap, "none"),
        name_tok(mac, "-"),
        if up { "up" } else { "down" },
        if failed { " adapter failed" } else { "" },
        if ended { " wire ended" } else { "" }
    )
}

/// The fact a MACHINE| line carries (its first word), or `None` for any other line.
pub fn key_of(line: &str) -> Option<&'static str> {
    let rest = line.strip_prefix(PREFIX)?;
    let first = rest.split_whitespace().next()?;
    KEYS.iter().find(|k| **k == first).copied()
}

/// The fact a MACHINE| line is the latest of: its key, and for a further disk unit's dasd line
/// its index too ("dasd#1"), for a printer its address ("printer#3.0"); `None` for any other
/// line.
pub fn slot_of(line: &str) -> Option<String> {
    let key = key_of(line)?;
    if key == "printer" {
        return line.split_whitespace().nth(2).map(|address| format!("printer#{address}"));
    }
    if key == "diskette" {
        return line.split_whitespace().nth(2).map(|place| format!("diskette#{place}"));
    }
    if key == "dasd" {
        let words: Vec<&str> = line.split_whitespace().collect();
        if let Some(at) = words.iter().rposition(|w| *w == "n") {
            if let Some(n) = words.get(at + 1).and_then(|n| n.parse::<usize>().ok()) {
                if n != 0 {
                    return Some(format!("dasd#{n}"));
                }
            }
        }
    }
    Some(key.to_string())
}

/// The lines of a map keyed by [`slot_of`], in the family's order (a unit's after the load
/// source's).
pub fn ordered(lines: &BTreeMap<String, String>) -> Vec<String> {
    let mut slots: Vec<&String> = lines.keys().collect();
    let order = |slot: &String| {
        let (k, n) = slot.split_once('#').unwrap_or((slot, "0"));
        (KEYS.iter().position(|x| *x == k).unwrap_or(KEYS.len()), n.parse::<usize>().unwrap_or(0), n.to_string())
    };
    slots.sort_by_key(|s| order(s));
    slots.iter().map(|s| lines[*s].clone()).collect()
}

/// The viewers' sink: whoever carries lines to them (the panel's feed).
pub type Sink = Arc<dyn Fn(&str) + Send + Sync>;

struct State {
    /// slot -> the line last published
    facts: BTreeMap<String, String>,
    sink: Option<Sink>,
    /// The wall clock the state's seconds count from (the run's start).
    t0: Option<f64>,
    /// Echo fact CHANGES (not the state's step refreshes) into the trace.
    echo: bool,
    /// The echoes owed to the trace, for the machine's thread to say.
    echoes: Vec<String>,
}

/// The run side of the wire: the facts published so far, and where they go.
#[derive(Clone)]
pub struct PanelFeed(Arc<Mutex<State>>);

impl Default for PanelFeed {
    fn default() -> Self {
        PanelFeed::new()
    }
}

fn lock(m: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl PanelFeed {
    pub fn new() -> PanelFeed {
        PanelFeed(Arc::new(Mutex::new(State { facts: BTreeMap::new(), sink: None, t0: None, echo: false, echoes: Vec::new() })))
    }

    /// Also echo each fact change into the trace.  Turning the echo on echoes what is
    /// already held (the console listener speaks before the machine exists).
    pub fn echo(&self, on: bool) {
        let mut st = lock(&self.0);
        st.echo = on;
        if on {
            let held = ordered(&st.facts);
            st.echoes.extend(held);
        }
    }

    /// The wall clock the state's seconds count from: the session's own start.
    pub fn set_t0(&self, t: f64) {
        lock(&self.0).t0 = Some(t);
    }

    /// The facts published so far, as lines in family order.
    pub fn current(&self) -> Vec<String> {
        ordered(&lock(&self.0).facts)
    }

    /// Route the wire into `sink`; everything published before is replayed into it.
    pub fn set_sink(&self, sink: Option<Sink>) {
        let lines = {
            let mut st = lock(&self.0);
            st.sink = sink.clone();
            ordered(&st.facts)
        };
        if let Some(sink) = sink {
            for line in lines {
                sink(&line);
            }
        }
    }

    /// The echoes owed to the trace, in order.
    pub fn take_echo(&self) -> Vec<String> {
        std::mem::take(&mut lock(&self.0).echoes)
    }

    /// Publish one MACHINE| line.  Unchanged facts are not re-sent unless `force`.
    pub fn publish(&self, line: &str, force: bool) -> bool {
        let Some(key) = key_of(line) else { return false };
        let slot = slot_of(line).unwrap_or_else(|| key.to_string());
        let sink = {
            let mut st = lock(&self.0);
            let prev = st.facts.get(&slot).cloned();
            if !force && prev.as_deref() == Some(line) {
                return false;
            }
            st.facts.insert(slot, line.to_string());
            if st.echo && said(key, prev.as_deref()) != said(key, Some(line)) {
                st.echoes.push(line.to_string());
            }
            st.sink.clone()
        };
        if let Some(sink) = sink {
            sink(line);
        }
        true
    }

    pub fn machine(&self, name: &str, directory: &str) -> bool {
        self.publish(&line_machine(name, directory), false)
    }

    /// The state, `wall` seconds after the run's start (now, when not given).
    pub fn state(&self, state: &str, step: u64, wall: Option<f64>) -> bool {
        let wall = wall.unwrap_or_else(|| {
            let mut st = lock(&self.0);
            let now = crate::sys::now();
            let t0 = *st.t0.get_or_insert(now);
            now - t0
        });
        self.publish(&line_state(state, step, wall), false)
    }

    /// The console fact of a display a plain terminal draws, with the terminal's clients.
    pub fn console_terminal(&self, port: u16, clients: usize, station: Option<&str>, addresses: &[IpAddr]) -> bool {
        self.publish(&line_console_terminal(port, clients, station, addresses), false)
    }

    pub fn console(&self, port: Option<u16>, clients: usize, station: Option<&str>, addresses: &[IpAddr]) -> bool {
        self.publish(&line_console(port, clients, station, addresses), false)
    }

    /// `locked`: whether the unit's lock file is beside the image, unless given.
    pub fn dasd(&self, path: Option<&str>, locked: Option<bool>, unit: Option<&str>, index: usize) -> bool {
        let locked = locked.unwrap_or_else(|| path.is_some_and(|p| !p.is_empty() && solstice_devices::dasd::lock_path_for(std::path::Path::new(p)).exists()));
        self.publish(&line_dasd(path, locked, unit, index), false)
    }

    pub fn diskette(&self, place: &str, held: &[(u8, &str, Option<&str>)]) -> bool {
        self.publish(&line_diskette(place, held), false)
    }

    pub fn optical(&self, path: Option<&str>, volume: Option<&str>) -> bool {
        self.publish(&line_optical(path, volume), false)
    }

    pub fn tape(&self, path: Option<&str>, volume: Option<&str>) -> bool {
        self.publish(&line_tape(path, volume), false)
    }

    pub fn printer(&self, address: &str, device: &str, bound: bool, jobs: u64, pages: u64, output: &str) -> bool {
        self.publish(&line_printer(address, device, bound, jobs, pages, output), false)
    }

    pub fn sp(&self, serial: Option<&str>, model: Option<&str>) -> bool {
        self.publish(&line_sp(serial, model), false)
    }

    pub fn panel(&self, keylock: &str, ipl_type: &str) -> bool {
        self.publish(&line_panel(keylock, ipl_type), false)
    }

    /// The control panel's own display, as the machine's panel shows it.
    pub fn lcd(&self, text: &str) -> bool {
        self.publish(&line_lcd(text), false)
    }

    pub fn clock(&self, offset_seconds: f64) -> bool {
        self.publish(&line_clock(offset_seconds), false)
    }

    pub fn notice(&self, text: Option<&str>) -> bool {
        self.publish(&line_notice(text), false)
    }

    pub fn version(&self, line: &str) -> bool {
        self.publish(&line_version(line), false)
    }

    pub fn lan(&self, tap: Option<&str>, mac: Option<&str>, up: bool, failed: bool, ended: bool) -> bool {
        self.publish(&line_lan(tap, mac, up, failed, ended), false)
    }
}

/// What of a fact's line the trace is told when it changes: the state's word (not its step's
/// refreshes), a printer without its counts (not every page), any other fact whole.
fn said(key: &str, line: Option<&str>) -> Option<String> {
    let words: Vec<&str> = line?.split_whitespace().collect();
    Some(match key {
        "state" => words.get(2)?.to_string(),
        // MACHINE| printer 3.0 3812-1 bound jobs N pages N output DIR: N at 6 and 8
        "printer" => words.iter().enumerate().filter(|(i, _)| *i != 6 && *i != 8).map(|(_, w)| *w).collect::<Vec<_>>().join(" "),
        // the S/38 panel: Run and I/O, its last four words, move with every look
        "s38" => words[..words.len().saturating_sub(4)].join(" "),
        _ => words.join(" "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_printers_line_is_its_slot_and_its_counts_are_not_echoed() {
        let line = line_printer("3.0", "3812-1", false, 0, 0, "/m/printers/3.0");
        assert_eq!(line, "MACHINE| printer 3.0 3812-1 unbound jobs 0 pages 0 output /m/printers/3.0");
        assert_eq!(slot_of(&line).as_deref(), Some("printer#3.0"));
        let feed = PanelFeed::new();
        feed.echo(true);
        assert!(feed.printer("3.0", "3812-1", false, 0, 0, "/m/printers/3.0"));
        assert!(feed.printer("4.0", "3812-1", false, 0, 0, "/m/printers/4.0"));
        assert!(feed.printer("3.0", "3812-1", true, 0, 0, "/m/printers/3.0"));
        assert!(feed.printer("3.0", "3812-1", true, 1, 1, "/m/printers/3.0"));
        assert!(feed.printer("3.0", "3812-1", true, 1, 2, "/m/printers/3.0"));
        assert!(!feed.printer("3.0", "3812-1", true, 1, 2, "/m/printers/3.0"), "unchanged: not re-sent");
        let echoed: Vec<String> = feed.take_echo();
        assert_eq!(
            echoed,
            [
                "MACHINE| printer 3.0 3812-1 unbound jobs 0 pages 0 output /m/printers/3.0",
                "MACHINE| printer 4.0 3812-1 unbound jobs 0 pages 0 output /m/printers/4.0",
                "MACHINE| printer 3.0 3812-1 bound jobs 0 pages 0 output /m/printers/3.0",
            ],
            "the trace hears a printer's session, not each page"
        );
        assert_eq!(feed.current().iter().filter(|l| l.contains(" printer ")).count(), 2);
    }

    #[test]
    fn the_lines_and_their_slots() {
        assert_eq!(line_machine("my run", "/x/y"), "MACHINE| machine my_run /x/y");
        assert_eq!(line_state("booting", 0, 0.0), "MACHINE| state booting 0 0.0");
        assert_eq!(line_panel("manual", "B"), "MACHINE| panel keylock manual ipl B");
        assert_eq!(line_lcd("11     C100 9002"), "MACHINE| lcd 11_____C100_9002");
        assert_eq!(slot_of(&line_lcd("01       B      ")), Some("lcd".to_string()));
        assert_eq!(crate::viewer::parse_fact(&line_lcd("01       B      ")), Some(("lcd", crate::viewer::Fact::Lcd { text: "01       B      ".to_string() })));
        assert_eq!(
            crate::viewer::parse_fact(&line_panel("normal", "A")),
            Some(("panel", crate::viewer::Fact::Panel { keylock: "normal".to_string(), ipl_type: "A".to_string() }))
        );
        let ip = |a: &str| a.parse::<IpAddr>().unwrap();
        assert_eq!(line_console(Some(2323), 1, Some("3477-FC"), &[ip("127.0.0.1")]), "MACHINE| console port 2323 clients 1 station 3477-FC");
        assert_eq!(line_console(None, 0, Some("3477-FC"), &[ip("0.0.0.0")]), "MACHINE| console port none clients 0 station 3477-FC");
        assert_eq!(line_console(Some(2323), 0, None, &[ip("0.0.0.0")]), "MACHINE| console port 2323 clients 0 address 0.0.0.0");
        assert_eq!(line_console(Some(2323), 0, None, &[ip("127.0.0.1"), ip("::1")]), "MACHINE| console port 2323 clients 0 address 127.0.0.1,::1");
        assert_eq!(line_dasd(Some("/d/dasd1.img"), false, Some("6607-050"), 1), "MACHINE| dasd /d/dasd1.img free unit 6607-050 n 1");
        assert_eq!(slot_of("MACHINE| dasd /d/dasd1.img free unit 6607-050 n 1"), Some("dasd#1".to_string()));
        assert_eq!(slot_of("MACHINE| dasd none free"), Some("dasd".to_string()));
        assert_eq!(key_of("PANEL| step 1"), None);
        assert_eq!(line_optical(None, None), "MACHINE| optical none volume -");
        assert_eq!(line_diskette("S1", &[]), "MACHINE| diskette S1");
        let m1 = line_diskette("M1", &[(1, "SLV1A", Some("01-SLV1A.img")), (2, "", None)]);
        assert_eq!(m1, "MACHINE| diskette M1 1 SLV1A 01-SLV1A.img 2 - -");
        assert_eq!(slot_of(&m1), Some("diskette#M1".to_string()));
        assert_eq!(line_lan(Some("sol0"), Some("02:00:35:27:23:01"), false, true, false), "MACHINE| lan sol0 mac 02:00:35:27:23:01 link down adapter failed");
    }

    #[test]
    fn publish_keeps_the_latest_fact_and_echoes_changes_only() {
        let w = PanelFeed::new();
        w.echo(true);
        assert!(w.state("booting", 0, Some(0.0)));
        assert!(!w.state("booting", 0, Some(0.0)));
        assert!(w.state("running", 5, Some(1.0)));
        assert!(w.state("running", 9, Some(2.0)));
        assert_eq!(w.take_echo(), vec!["MACHINE| state booting 0 0.0", "MACHINE| state running 5 1.0"]);
        w.dasd(Some("/d/dasd0.img"), Some(true), Some("6607-050"), 0);
        w.dasd(Some("/d/dasd1.img"), Some(false), Some("6607-050"), 1);
        w.machine("s", "/d");
        assert_eq!(w.current(), vec![
            "MACHINE| machine s /d",
            "MACHINE| state running 9 2.0",
            "MACHINE| dasd /d/dasd0.img locked unit 6607-050",
            "MACHINE| dasd /d/dasd1.img free unit 6607-050 n 1"
        ]);
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        w.set_sink(Some(Arc::new(move |line: &str| g.lock().unwrap().push(line.to_string()))));
        assert_eq!(got.lock().unwrap().len(), 4, "the sink is replayed what was held");
    }
}
