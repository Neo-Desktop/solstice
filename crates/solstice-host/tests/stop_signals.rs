//! The stop signals caught twice: a second Ctrl-C is a second request, not the end of the
//! process.  A file of its own, so the signals go to this process alone.
#![cfg(unix)]

use solstice_host::process::{install_stop_signals, interrupt, signal_pending, take_signal, StopSignal};
use std::time::{Duration, Instant};

fn noted() -> Option<StopSignal> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !signal_pending() {
        assert!(Instant::now() < deadline, "the SIGINT was not noted");
        std::thread::sleep(Duration::from_millis(1));
    }
    take_signal()
}

#[test]
fn a_second_sigint_is_caught_as_the_first_was() {
    install_stop_signals();
    let me = std::process::id() as i32;
    for _ in 0..2 {
        interrupt(me).expect("SIGINT sent");
        assert_eq!(noted(), Some(StopSignal::Int));
    }
    assert!(solstice_host::process::process_alive(me));
}
