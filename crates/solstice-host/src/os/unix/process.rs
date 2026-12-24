//! Signals: SIGINT and SIGTERM caught (`signal`), and one sent (`kill`).

use super::{ffi, os_error};
use crate::os::abi::{SIGINT, SIGTERM};
use crate::process::StopSignal;
use std::os::raw::c_int;
use std::sync::atomic::{AtomicI32, Ordering};

/// The signal that asked the run to stop: written by the handler, read by the run on its own
/// thread.  Signals caught before the run reads it are one request (the last one's name).
static SIGNAL: AtomicI32 = AtomicI32::new(0);

/// The handler puts itself back: where `signal` has System V's way (AIX's), the delivery reset
/// it to the default, and a second signal would end the process.
extern "C" fn on_stop_signal(signum: c_int) {
    SIGNAL.store(signum, Ordering::Relaxed);
    // SAFETY: signal is async-signal-safe, and the handler is this function.
    unsafe {
        ffi::signal(signum, handler());
    }
}

#[allow(clippy::fn_to_numeric_cast)]
fn handler() -> usize {
    on_stop_signal as extern "C" fn(c_int) as usize
}

pub(crate) fn install_stop_signals() {
    // SAFETY: the handler touches one atomic and calls signal, both async-signal-safe.
    unsafe {
        ffi::signal(SIGINT, handler());
        ffi::signal(SIGTERM, handler());
    }
}

pub(crate) fn signal_pending() -> bool {
    SIGNAL.load(Ordering::Relaxed) != 0
}

pub(crate) fn take_signal() -> Option<StopSignal> {
    match SIGNAL.swap(0, Ordering::Relaxed) {
        SIGINT => Some(StopSignal::Int),
        SIGTERM => Some(StopSignal::Term),
        _ => None,
    }
}

pub(crate) fn interrupt(pid: i32) -> std::io::Result<()> {
    signal_process(pid, SIGINT)
}

pub(crate) fn process_alive(pid: i32) -> bool {
    match signal_process(pid, 0) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
    }
}

fn signal_process(pid: i32, sig: i32) -> std::io::Result<()> {
    if pid <= 0 {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    }
    // SAFETY: kill reads no memory of ours; a pid of 0 or below (a group) is refused above.
    if unsafe { ffi::kill(pid, sig) } != 0 {
        return Err(os_error());
    }
    Ok(())
}

pub(crate) fn exit_signal(status: &std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

pub(crate) fn own_group(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    command.process_group(0)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn exited(code: i32) -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw((code & 0xff) << 8)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn killed(signal: i32) -> Option<std::process::ExitStatus> {
    use std::os::unix::process::ExitStatusExt;
    Some(std::process::ExitStatus::from_raw(signal & 0x7f))
}
