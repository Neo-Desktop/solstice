//! **solstice-qa** -- the test operator: a machine run through a written procedure (a pack) at
//! its console, unattended, and a verdict on each phase from what the machine did.
//!
//! [`pack`] reads the procedure, [`machine`] operates the `solstice` program on a machine
//! directory, [`operator`] is the TN5250 client at the console, [`engine`] runs a phase, and
//! [`report`] writes what happened for a person to read, and [`stats`] what many runs did.
//! [`ftp`] is the host's side of an FTP soak over a machine's LAN port.

pub mod engine;
pub mod ftp;
pub mod glass;
pub mod machine;
pub mod operator;
pub mod pack;
pub mod report;
pub mod stats;

use std::fmt::Write as _;
use std::sync::OnceLock;

use solstice_system::sys::{self, Civil, StopSignal};

/// Print `text` on standard output, each line stamped with the host's local date and time
/// (`[2026-10-08T17:34:10] ...`, as the machine's operator log stamps its own); a blank line
/// stays blank.
pub fn say(text: &str) {
    print!("{}", stamped(text, &Civil::local(sys::now().floor() as i64).iso()));
}

fn stamped(text: &str, stamp: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if line.is_empty() {
            out.push('\n');
        } else {
            let _ = writeln!(out, "[{stamp}] {line}");
        }
    }
    out
}

/// The stop signal this program was sent -- Ctrl-C, SIGTERM -- once one has come.  Once
/// [`sys::install_stop_signals`] has run, a signal no longer ends the program where it stands:
/// it asks the run to end the way a run ends anyway -- the phase under way fails, the machine is
/// stopped, its logs are filed, the report is written, the machine directory goes unless
/// `--keep` -- and nothing after it begins.
pub fn interrupted() -> Option<StopSignal> {
    static FIRST: OnceLock<StopSignal> = OnceLock::new();
    if let Some(s) = sys::take_signal() {
        let _ = FIRST.set(s);
    }
    FIRST.get().copied()
}

#[cfg(test)]
mod tests {
    #[test]
    fn each_line_said_is_stamped_and_a_blank_one_stays_blank() {
        assert_eq!(super::stamped("\n== phase 1 ==\nnext", "2026-10-08T17:34:10"), "\n[2026-10-08T17:34:10] == phase 1 ==\n[2026-10-08T17:34:10] next\n");
    }
}
