//! Processes: the requests that ask the run to stop, and a signal to another process.

use crate::os::imp;

/// A signal that asks the run to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopSignal {
    Int,
    Term,
}

impl std::fmt::Display for StopSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StopSignal::Int => "SIGINT",
            StopSignal::Term => "SIGTERM",
        })
    }
}

/// Catch SIGINT and SIGTERM: the handler notes them, and the run reads [`take_signal`] at
/// its next crossing.
pub fn install_stop_signals() {
    imp::process::install_stop_signals()
}

/// Whether a stop signal is waiting for [`take_signal`] (it stays waiting).
pub fn signal_pending() -> bool {
    imp::process::signal_pending()
}

/// The stop signal received since the last call.
pub fn take_signal() -> Option<StopSignal> {
    imp::process::take_signal()
}

/// Ask the process `pid` to stop, as Ctrl-C at its terminal would (SIGINT).
pub fn interrupt(pid: i32) -> std::io::Result<()> {
    imp::process::interrupt(pid)
}

/// Whether the process `pid` exists (one of another user's counts).
pub fn process_alive(pid: i32) -> bool {
    imp::process::process_alive(pid)
}

/// The signal that ended a process, when one did (and not its own exit).
pub fn exit_signal(status: &std::process::ExitStatus) -> Option<i32> {
    imp::process::exit_signal(status)
}

/// `command`'s process in a group of its own: the terminal's Ctrl-C is not its.
pub fn own_group(command: &mut std::process::Command) -> &mut std::process::Command {
    imp::process::own_group(command)
}

/// The status of a process that exited with `code`.
#[cfg(any(test, feature = "test-support"))]
pub fn exited(code: i32) -> std::process::ExitStatus {
    imp::process::exited(code)
}

/// The status of a process the signal `signal` ended; `None` where the host has no signals.
#[cfg(any(test, feature = "test-support"))]
pub fn killed(signal: i32) -> Option<std::process::ExitStatus> {
    imp::process::killed(signal)
}

/// A command that runs the program `program` -- a name the host's search path finds, or a
/// path.  Every process the workspace starts is made here (or as a [`crate::tool::Tool`]'s):
/// what a host needs of a child it starts is said in one place.
pub fn program(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    std::process::Command::new(program)
}

/// A command that runs this program again.
pub fn this_program() -> std::io::Result<std::process::Command> {
    std::env::current_exe().map(program)
}
