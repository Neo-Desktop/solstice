//! A thread's timers: their slack (`prctl`).

use super::abi::PR_SET_TIMERSLACK;
use std::os::raw::c_int;

extern "C" {
    fn prctl(option: c_int, ...) -> c_int;
}

pub(crate) fn exact_timer_slack() {
    // SAFETY: prctl(PR_SET_TIMERSLACK, 1) changes only this thread's timer slack.
    unsafe {
        prctl(PR_SET_TIMERSLACK, 1u64);
    }
}

/// The standard library's timed waits keep the time they are asked.
pub(crate) const TIMED_WAIT_SLICE: Option<std::time::Duration> = None;

/// A slice's sleep: the standard library's.
pub(crate) use std::thread::sleep;
