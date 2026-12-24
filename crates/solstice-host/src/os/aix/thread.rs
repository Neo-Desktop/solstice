//! A thread's scheduling on AIX: no say over its timers' slack, and timed waits taken in slices.

pub(crate) use super::super::unix::thread::{exact_timer_slack, sleep};

/// IBM i's PASE takes the standard library's timed waits -- a pthread condition variable's,
/// on the monotonic clock -- to about 18 ms however short they are asked, where `nanosleep`
/// keeps to about 0.2 ms for anything under 0.1 ms.
/// A timed park sleeps this long at most, and its caller looks again.
pub(crate) const TIMED_WAIT_SLICE: Option<std::time::Duration> = Some(std::time::Duration::from_micros(100));
