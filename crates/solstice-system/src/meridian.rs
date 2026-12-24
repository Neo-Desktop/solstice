//! Meridian in the machine's run: the lines a machine sets to `"meridian"` (`[mfiop] line`,
//! `[communications_line."OU"] line`) go to a Meridian in this process (`[meridian]`), each
//! line a [`pair`]'s two ends -- one the machine's port takes, the other Meridian's converter.
//! Nothing crosses a socket between them.
//!
//! The Meridian is started when the machine's lines are fitted and lives as long as the run
//! (or until the lines are fitted again, at a System/38's next IML: the old one is stopped
//! first).  Its log is the session's `meridian.log`; its lines' `status`, `commands` and
//! summary files, when relative, are the session directory's too.
//!
//! [`pair`]: solstice_host::net::pseudowire::pair

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use solstice_host::net::pseudowire::{pair, Line};

use crate::vm::Chassis;

/// The file in the session directory Meridian's log goes to.
pub const LOG_FILE: &str = "meridian.log";

/// The machine's ends of its lines that go to Meridian, by line.
pub type Ends = BTreeMap<String, Box<dyn Line>>;

/// The machine's ends of its lines that go to Meridian, by line (`mfiop`, a System/38 line's
/// transmit OU in hex), with Meridian started on the other ends; and the banner's lines, for
/// [`say_banner`].  Nothing
/// when no line goes to Meridian.  A Meridian already running for this run is stopped first.
pub fn attach(chassis: &mut Chassis) -> Result<(Ends, Vec<String>), String> {
    if let Some(running) = chassis.meridian.take() {
        running.stop();
    }
    let Some(section) = chassis.config.meridian.as_ref() else { return Ok((BTreeMap::new(), Vec::new())) };
    let dir = chassis.session.dir.clone();
    let mut cfg = section.config.clone();
    in_session(&mut cfg, &dir);
    let path = dir.join(LOG_FILE);
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| format!("[meridian]: {}: {e}", path.display()))?;
    let file = Arc::new(Mutex::new(file));
    let log: solstice_meridian::Log = Arc::new(move |line: &str| {
        let mut f = file.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(f, "{line}");
    });
    let ctx = solstice_meridian::Context { log, stop: Default::default() };
    let mut ends = Ends::new();
    let lines = cfg.lines.iter().map(|l| (l.machine.clone(), describe(l))).collect::<Vec<_>>();
    let running = solstice_meridian::start(
        cfg,
        &mut |machine| {
            let (ours, theirs) = pair();
            ends.insert(machine.to_string(), Box::new(theirs));
            Ok(Box::new(ours))
        },
        ctx,
    )
    .map_err(|e| format!("[meridian]: {e}"))?;
    chassis.meridian = Some(running);
    let tls = if solstice_meridian::TLS {
        "TLS built in"
    } else {
        "no TLS (built with --no-default-features)"
    };
    let mut banner = vec![format!("in this run, its log the session's {LOG_FILE}; {tls}")];
    banner.extend(lines.into_iter().map(|(m, d)| format!("line {m}: {d}")));
    Ok((ends, banner))
}

/// The banner's lines as run events of kind MERIDIAN: the operator log, the trace and the
/// terminal (whether this build has TLS is the operator's to see).
pub fn say_banner(chassis: &mut Chassis, banner: &[String]) {
    banner.iter().for_each(|b| chassis.session.run_event(KIND, b));
}

/// The banner's event kind.
const KIND: &str = "MERIDIAN";

/// A line's far side, for the banner.
fn describe(l: &solstice_meridian::config::LineConfig) -> String {
    use solstice_meridian::config::Lan;
    let station = format!("station {:02X}", l.station);
    match &l.lan {
        Lan::Tap(t) => format!("{station}, on the host's TAP {t}"),
        Lan::Dlsw => format!("{station}, over DLSw ([meridian.dlsw])"),
        Lan::Snusnu { target, cp, .. } => format!("{station}, to {target} through the snusnu concentrator ([meridian.snusnu]) as {cp}"),
    }
}

/// The lines' status and commands files and the summary's files, when relative, in `dir`.
fn in_session(cfg: &mut solstice_meridian::Config, dir: &Path) {
    let at = |f: &mut Option<String>| {
        if let Some(name) = f.as_mut().filter(|n| Path::new(n.as_str()).is_relative()) {
            *name = dir.join(name.as_str()).to_string_lossy().into_owned();
        }
    };
    for l in &mut cfg.lines {
        at(&mut l.status);
        at(&mut l.commands);
    }
    at(&mut cfg.summary.file);
    at(&mut cfg.summary.json);
}
