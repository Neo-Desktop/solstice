//! The calling thread's scheduling.

use crate::os::imp;

/// The calling thread's timers fire when asked, not batched with others' (the slack Linux gives
/// a timer, one nanosecond); nothing where the host has no say.
pub fn exact_timer_slack() {
    imp::thread::exact_timer_slack()
}

/// Park the calling thread for up to `dur`, until another unparks it, or spuriously: the
/// contract of `std::thread::park_timeout`, whose callers wait in a loop that looks again.
/// IBM i's PASE takes every one of the standard library's timed waits (`park_timeout`,
/// `Condvar::wait_timeout`, `recv_timeout`) to about 18 ms however short it is asked, where its
/// `nanosleep` keeps to about 0.2 ms, and Windows its timed park to its 15.5 ms tick, where a
/// high-resolution timer keeps to about 0.5 ms: there the thread sleeps at most a slice (0.1 ms)
/// and returns, an unpark found at the caller's next look.
pub fn park_timeout(dur: std::time::Duration) {
    match imp::thread::TIMED_WAIT_SLICE {
        None => std::thread::park_timeout(dur),
        Some(slice) => imp::thread::sleep(dur.min(slice)),
    }
}
