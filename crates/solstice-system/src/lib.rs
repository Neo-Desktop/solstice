//! **solstice-system** — one machine, built from a declaration and operated: declare, operate,
//! observe.  The system knows no operating-system image: what the image was built to be run
//! under is `solstice-environment`'s, and the system calls it to place and to answer.
//!
//! * declare -- [`config`] and [`topology`]: the chassis file and its validation; [`assets`]:
//!   the machine directory `init` makes and `info` reads; [`chassis`]: main store and the
//!   service processor's store; [`clock`]: the machine's time model, declared once to the
//!   processor; [`twinax`]: the stations on the workstation controller, as a chassis declares
//!   them.
//! * operate -- [`system`] and [`run`]: the run loop's laps, the callout, the stop, the
//!   heartbeat; [`boot`], [`cli`]: the commands; [`bus`] and [`media`]: the devices and the
//!   media changed under them; [`console`] and [`link`]: the TN5250 console link and the
//!   operator's input; [`printer`]: a twinax printer's print data; [`feed`], [`panel`],
//!   [`panel_feed`]: the front panel's wire; [`viewer`]: what a picture of the panel reads from it;
//!   [`ansi`] and [`window`]: the panel drawn in a terminal and in a window ([`gtk`]: the host's
//!   GTK 4 and cairo, loaded when the window is asked for);
//!   [`service_processor`]: the battery clock and the power-off; [`sys`]: the host system's
//!   calls the standard library does not carry; [`version`]: the program's version and build.
//! * observe -- [`session`]: the directory one machine's runs put everything they produce
//!   into (the operator log, the trace, the events, the STOP block); [`stops`]: why a run
//!   stopped, as a class an operator can act on; [`metrics`]: the counters the panel reads;
//!   [`observers`]: the observers of a run (`solstice_observe`, re-exported here), what each
//!   armed, and their delivery at the crossings; [`debug`]: the debugger, its controller on the
//!   emulation thread and its clients' commands.

pub mod ansi;
pub mod assets;
pub mod boot;
pub mod bus;
pub mod chassis;
pub mod cisc;
pub mod cli;
pub mod clock;
pub mod config;
pub mod communications_line;
pub mod console;
pub mod control;
pub mod dasd;
pub mod debug;
#[cfg(test)]
mod docs;
pub mod ethernet;
pub mod feed;
pub mod gtk;
pub mod link;
pub mod media;
pub mod meridian;
pub mod metrics;
pub mod observers;
pub mod run;
pub mod panel;
pub mod printer;
pub mod cable_printer;
pub mod rawterm;
pub mod service_processor;
pub mod s38;
pub mod s38_panel;
pub mod s38_icon;
pub mod s38_screen;
pub mod s38_window;
pub mod s38tn;
pub mod session;
pub mod snapshot;
pub mod stops;
pub mod sys;
pub mod system;
pub mod topology;
pub mod twinax;
pub mod version;
pub mod viewer;
pub mod vm;
pub mod twinax_controller;
pub mod work_station;
pub mod window;
pub mod panel_feed;

pub use solstice_observe;

/// Remove a test's directory: where the host cannot remove a file still open
/// (`solstice_host::fs::removes_open_files`: Windows) and a test's run keeps its session's files
/// open to the end of the process, what is left goes at the test's next run.
#[cfg(test)]
pub(crate) fn remove_test_dir(dir: &std::path::Path) {
    if let Err(e) = std::fs::remove_dir_all(dir) {
        assert!(!solstice_host::fs::removes_open_files(), "{}: {e}", dir.display());
    }
}
