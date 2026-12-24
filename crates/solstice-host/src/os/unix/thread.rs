//! A thread's scheduling: a Unix family with no say over its timers' slack.

pub(crate) fn exact_timer_slack() {}

/// The standard library's timed waits keep the time they are asked.
#[allow(dead_code)] // AIX's are coarse
pub(crate) const TIMED_WAIT_SLICE: Option<std::time::Duration> = None;

/// A slice's sleep: the standard library's.
#[allow(unused_imports)] // Linux has its own
pub(crate) use std::thread::sleep;
