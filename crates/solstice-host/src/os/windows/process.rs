//! Console control events in place of signals: Ctrl-C is the run's SIGINT, Ctrl-Break, the
//! console's closing, the user's logoff and the shutdown its SIGTERM.  Windows ends the process
//! as soon as the handler of the last three returns: it returns only after [`HOLD`], and the run,
//! stopping in order meanwhile, exits the process itself (Windows ends it sooner, about 5 s on).

use super::abi::*;
use crate::process::StopSignal;
use std::sync::atomic::{AtomicU8, Ordering};

/// The request to stop, as the handler noted it: 1 Ctrl-C, 2 another.
static SIGNAL: AtomicU8 = AtomicU8::new(0);

/// How long the handler of an event that ends the process holds it for the run to stop.
const HOLD: std::time::Duration = std::time::Duration::from_secs(30);

unsafe extern "system" fn on_control(event: u32) -> Bool {
    SIGNAL.store(if event == CTRL_C_EVENT { 1 } else { 2 }, Ordering::Relaxed);
    if matches!(event, CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT) {
        // the handler runs on a thread of its own: the run's exit ends it
        std::thread::sleep(HOLD);
    }
    1
}

pub(crate) fn install_stop_signals() {
    // SAFETY: the handler touches one atomic and sleeps.
    unsafe {
        SetConsoleCtrlHandler(Some(on_control), 1);
    }
}

pub(crate) fn signal_pending() -> bool {
    SIGNAL.load(Ordering::Relaxed) != 0
}

pub(crate) fn take_signal() -> Option<StopSignal> {
    match SIGNAL.swap(0, Ordering::Relaxed) {
        1 => Some(StopSignal::Int),
        2 => Some(StopSignal::Term),
        _ => None,
    }
}

/// Ctrl-Break to the process group `pid` leads: a child started in a group of its own
/// ([`own_group`]) has one.
pub(crate) fn interrupt(pid: i32) -> std::io::Result<()> {
    if pid <= 0 {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    }
    // SAFETY: no memory of ours.
    if unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid as u32) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn process_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: the handle is ours to close.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid as u32);
        if h.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED as u32;
        }
        // a process's handle is signalled once it has exited (an exit code of 259 is no sign)
        let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        CloseHandle(h);
        alive
    }
}

/// No signal ends a Windows process.
pub(crate) fn exit_signal(_status: &std::process::ExitStatus) -> Option<i32> {
    None
}

pub(crate) fn own_group(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn exited(code: i32) -> std::process::ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(code as u32)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn killed(_signal: i32) -> Option<std::process::ExitStatus> {
    None
}

#[cfg(test)]
mod tests {
    /// A process that has exited is not alive, whatever its exit code -- 259 among them, the
    /// code Windows reports for one still running.
    #[test]
    fn a_process_exited_with_259_is_not_alive() {
        let mut child = std::process::Command::new("cmd").args(["/c", "exit 259"]).spawn().unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(259));
        // `child` keeps its handle, and so the process, until it drops
        assert!(!super::process_alive(child.id() as i32));
    }
}
