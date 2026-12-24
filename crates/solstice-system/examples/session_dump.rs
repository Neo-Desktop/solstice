//! Run a session through its paces with a fixed clock and zone, so that what it writes can be
//! compared with another writer's: events, an annotated pair, the banner, a mark, the STOP block.
//!
//!     cargo run -p solstice-system --example session_dump -- DIR operator|trace
//!
//! With STAMP set, trace lines carry their stamps.

use std::path::Path;

use solstice_formats::json::Object;
use solstice_system::run::Step;
use solstice_system::session::{open_session, LastPanel, StopLine, StopView, TerminalMode};
use solstice_system::stops::{classify, Class};

/// 2026-09-27 14:03:07.25 UTC.
const NOW: f64 = 1_790_517_787.25;

struct Machine;

impl StopView for Machine {
    fn stopped_by(&self) -> Option<String> {
        Some("STOP: the run's step cap 41871424 reached".to_string())
    }

    fn stop_class(&self) -> Class {
        classify(&self.stopped_by().unwrap_or_default())
    }

    fn steps(&self) -> Step {
        Step(41_871_424)
    }

    fn stop_lines(&self) -> Vec<StopLine> {
        vec![StopLine { label: "pc", text: "0x1234 in someFunction+0x10".into() }, StopLine { label: "src", text: "C600 4031".into() }]
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = if args[2] == "trace" { TerminalMode::Trace } else { TerminalMode::Operator };
    let stamp = std::env::var_os("STAMP").is_some();
    let mut s = open_session(Path::new(&args[1]), mode, stamp, true, Box::new(std::io::stdout())).expect("the session opens");
    s.t0 = NOW - 12.4;
    s.clock = Box::new(|| NOW);
    s.tz = Some(7_200);
    s.say("-- power on");
    s.event(Step(0), "RUN", &format!("Session {} -- stop=none chassis=-", s.dir.display()), None, "machine");
    s.event(Step(21_420_000), "SRC", "fn11 C6004300  [front panel]", None, "machine");
    let fields = Object::new().with("src", "C6004031").with("words", vec![1i64, 2, 3]).with("ratio", 0.5).with("step", 7i64);
    s.event(Step(40_400_000), "CONSOLE", "Panel: \u{201c}IPL or Install the System\u{201d} \u{bb} caf\u{e9}", Some(&fields), "machine");
    s.event_pair(Step(41_000_000), "LOAD", "an object was placed", "an object was placed [named by the observer]", "lab");
    s.config_line("==== RUN CONFIG ====");
    s.config_line("cmdline: solstice boot DIR");
    s.config_line("==== END RUN CONFIG ====");
    s.write("a partial line");
    s.mark("dump");
    s.say("== STOP DUMP ==");
    s.last_panel = Some(LastPanel { step: Step(40_400_000), text: "IPL or Install the System".to_string() });
    std::fs::write(s.path(&["captures", "frames", "0001.bin"]).expect("a per-run output"), b"frame").expect("it writes");
    println!("exit {}", s.finish(Some(&Machine)).exit_status());
}
