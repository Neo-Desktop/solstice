//! A pause asked and its client gone: a detach takes the pause it asked with it, the next IPL's
//! that an attach between IPLs asked among them; an attach with a pause between IPLs holds the
//! next IPL at its first instruction; and a pause's wake of the run loop's nap is cleared when
//! no pause will be taken.

use std::time::{Duration, Instant};

use super::native::tests::{error, ok, text, Conn, Release};
use super::tests::{harness, stopped, waiting, START};
use super::*;
use crate::run::{Ea, Step};
use crate::system::Ipl;
use solstice_machine_ppcas::PowerPcMachine;

/// Serve the controller while the machine stands between laps (no instruction runs) until
/// `client` ends, then once more for what it queued last.
fn serve_until(ipl: &mut Ipl<'static>, client: std::thread::JoinHandle<()>) {
    while !client.is_finished() {
        ipl.system.debug_serve_running(&mut ipl.machine);
        std::thread::sleep(Duration::from_millis(1));
    }
    client.join().unwrap();
    ipl.system.debug_serve_running(&mut ipl.machine);
}

/// GDB's Ctrl-C raised the interrupt, and the client was killed before the pause was taken: its
/// detach (queued as the client is dropped) lowers the interrupt, so the machine runs on with
/// no client to hold it -- the run reaches its end with no pause.
#[test]
fn a_ctrl_c_then_the_client_killed_leaves_no_pause() {
    let (mut ipl, dir) = harness("detach-ctrl-c", Some(DebugOptions::loopback()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let h = handle.clone();
    let client = std::thread::spawn(move || {
        let c = h.attach("gdb", false).unwrap();
        c.interrupt();
        drop(c);
    });
    serve_until(&mut ipl, client);
    assert!(!ipl.debug_due(), "no pause is due once its client has gone");
    assert_eq!(ipl.run(Ea(START), Step(200_000)), crate::system::End::Stopped);
    assert_eq!(handle.epoch(), 0, "no pause taken");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A native `pause --no-wait` then `detach`: the interrupt goes with the attachment.
#[test]
fn a_pause_without_waiting_then_a_detach_leaves_no_pause() {
    let (mut ipl, dir) = harness("detach-pause-no-wait", Some(DebugOptions::loopback()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let d = dir.clone();
    let client = std::thread::spawn(move || {
        let mut c = Conn::open(&d);
        assert!(ok(&c.ask(&d, "attach", "{}")));
        let p = c.ask(&d, "pause", r#"{"wait": false}"#);
        assert_eq!(text(&p, &["state"]), "pausing", "{p:?}");
        assert!(ok(&c.ask(&d, "detach", "{}")));
        assert_eq!(error(&c.ask(&d, "pause", "{}")), "not-attached");
    });
    serve_until(&mut ipl, client);
    assert!(!ipl.debug_due(), "the interrupt went with the attachment");
    assert_eq!(ipl.run(Ea(START), Step(200_000)), crate::system::End::Stopped);
    assert_eq!(handle.epoch(), 0, "no pause taken");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What replaces a boot that waits for its debugger: `plugin` stands by with the endpoints up,
/// a client attaches with a pause there -- answered at once, the pause pending (status names
/// it) -- and the next IPL is held at its first instruction, the attach's pause; the client
/// then drives it as any.  A detach in standby takes the pending pause back.
#[test]
fn an_attach_with_a_pause_in_standby_holds_the_next_ipl_at_its_first_instruction() {
    let (mut ipl, dir) = harness("standby-attach-pause", Some(DebugOptions::loopback()));
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let handle = dbg.handle();
    // standby: a detach takes the pending pause back
    let h = handle.clone();
    let asked = std::thread::spawn(move || {
        let c = h.attach("gdb", true).unwrap();
        let Reply::Status(st) = c.send(Command::Status).unwrap() else { panic!() };
        assert_eq!((st.state.name(), st.pause_pending), ("running", true), "answered in standby, the pause pending");
        c.detach().unwrap();
    });
    while !asked.is_finished() {
        dbg.serve_standby();
        std::thread::sleep(Duration::from_millis(1));
    }
    asked.join().unwrap();
    dbg.serve_standby();
    assert!(!dbg.due(), "the detach took the pending pause back");
    // standby again: attached with a pause, kept
    let h = handle.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let attached = std::thread::spawn(move || {
        let c = h.attach("gdb", true).unwrap();
        tx.send(()).unwrap();
        c
    });
    let t = Instant::now();
    while rx.try_recv().is_err() {
        dbg.serve_standby();
        std::thread::sleep(Duration::from_millis(1));
        assert!(t.elapsed() < Duration::from_secs(20), "the attach is answered in standby");
    }
    let c = attached.join().unwrap();
    dbg.serve_standby();
    assert!(dbg.due(), "the pause pends for the next IPL");
    // the next IPL: held before its first instruction, then driven
    ipl.system.chassis.debug = Some(dbg);
    let client = std::thread::spawn(move || {
        let (_, first) = c.handle().wait_stop(0, Duration::from_secs(20)).expect("the IPL is held");
        assert_eq!((first.reason.clone(), first.pc, first.step), (PauseReason::Attached, START, 0));
        let rec = stopped(c.send(Command::Step { count: 3 }));
        assert_eq!(rec.step, 3);
        c.detach().unwrap();
    });
    assert_eq!(ipl.run(Ea(START), Step(200_000)), crate::system::End::Stopped);
    client.join().unwrap();
    assert_eq!(handle.epoch(), 2, "the hold and the step");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `plugin --resume`: a client attached with a pause in standby holds the resumed IPL at the
/// instruction the state stood at -- its step and PC, before anything of the resumed run
/// executes.
#[test]
fn an_attach_with_a_pause_in_standby_holds_a_resumed_ipl_where_its_state_stood() {
    let (mut old, old_dir) = harness("resume-hold-old", None);
    let _ = old.run(Ea(START), Step(1234));
    let (pc, step) = (old.machine.read(solstice_machine_ppcas::machine::Register::Pc), old.machine.instructions_retired());
    assert!(step > 0);
    let state = old.state_file().unwrap().to_bytes();
    drop(old);
    let _ = std::fs::remove_dir_all(&old_dir);
    let (mut ipl, dir) = harness("resume-hold", Some(DebugOptions::loopback()));
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let handle = dbg.handle();
    let h = handle.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let attached = std::thread::spawn(move || {
        let c = h.attach("gdb", true).unwrap();
        tx.send(()).unwrap();
        c
    });
    let t = Instant::now();
    while rx.try_recv().is_err() {
        dbg.serve_standby();
        std::thread::sleep(Duration::from_millis(1));
        assert!(t.elapsed() < Duration::from_secs(20), "the attach is answered in standby");
    }
    let c = attached.join().unwrap();
    dbg.serve_standby();
    ipl.system.chassis.debug = Some(dbg);
    let client = std::thread::spawn(move || {
        let (_, first) = c.handle().wait_stop(0, Duration::from_secs(20)).expect("the resumed IPL is held");
        assert_eq!((first.reason.clone(), first.pc, first.step), (PauseReason::Attached, pc, step), "where the state stood");
        assert_eq!(stopped(c.send(Command::Step { count: 2 })).step, step + 2);
        c.detach().unwrap();
    });
    let resume = crate::snapshot::Resume::state("the test's state", state);
    assert_eq!(ipl.resume(&resume, Step(200_000)).unwrap(), crate::system::End::Stopped);
    client.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A controller between IPLs, its nap's cells `shared`, served on a thread until the returned
/// flag is raised.
pub(crate) fn standby() -> (DebugHandle, solstice_machine_ppcas::machine::Shared, std::sync::Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>) {
    let mut dbg = DebugController::new(DebugOptions::loopback());
    let shared = solstice_machine_ppcas::machine::Shared::new();
    *handle::lock(&dbg.shared.waker) = Some(shared.clone());
    let handle = dbg.handle();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d = done.clone();
    let serve = std::thread::spawn(move || {
        while !d.load(std::sync::atomic::Ordering::Relaxed) {
            dbg.serve_standby();
            std::thread::sleep(Duration::from_millis(2));
        }
        dbg.shutdown();
    });
    (handle, shared, done, serve)
}

/// How long a nap between laps of `secs` lasts.
pub(crate) fn nap(shared: &solstice_machine_ppcas::machine::Shared, secs: f64) -> Duration {
    let t = Instant::now();
    shared.sleep_between_laps(secs);
    t.elapsed()
}

/// An attach with no pause, made between IPLs, has no pause to take: the nap's wake it raised
/// is lowered, so the next IPL's naps between laps last as long as they should; an attach with
/// a pause, or an interrupt, keeps it for the next IPL, and a detach lowers it.
#[test]
fn an_attach_in_standby_leaves_the_next_ipls_naps_whole() {
    let (handle, shared, done, serve) = standby();
    let c = handle.attach("gdb", false).unwrap();
    assert!(nap(&shared, 0.3) >= Duration::from_millis(250), "a nap is whole");
    c.interrupt();
    assert!(nap(&shared, 10.0) < Duration::from_secs(2), "a pause still due keeps the wake for the next IPL");
    c.detach().unwrap();
    assert!(nap(&shared, 0.3) >= Duration::from_millis(250), "and the detach lowers it");
    let c = handle.attach("gdb", true).unwrap();
    assert!(nap(&shared, 10.0) < Duration::from_secs(2), "an attach's pause is due at the next IPL");
    c.detach().unwrap();
    assert!(nap(&shared, 0.3) >= Duration::from_millis(250), "and the detach lowers it");
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    serve.join().unwrap();
}

/// A long step holds no lock while it runs: a second connection's `status` and `pause` are
/// answered during it, and the pause ends the step.
#[test]
fn a_second_connection_pauses_a_long_step() {
    let (mut ipl, dir) = harness("native-pause-step", Some(waiting()));
    let d = dir.clone();
    let client = std::thread::spawn(move || {
        let dir = d;
        let _release = Release(dir.clone());
        let mut c = Conn::open(&dir);
        assert!(ok(&c.ask(&dir, "attach", r#"{"pause": true}"#)));
        let d2 = dir.clone();
        let stepping = std::thread::spawn(move || c.ask(&d2, "step", r#"{"count": "2000000000"}"#));
        std::thread::sleep(Duration::from_millis(200));
        let mut other = Conn::open(&dir);
        other.w.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let st = other.ask(&dir, "status", "{}");
        assert_eq!(text(&st, &["status", "state"]), "running", "answered during the step: {st:?}");
        let p = other.ask(&dir, "pause", r#"{"timeout": 10}"#);
        assert_eq!(text(&p, &["stop", "reason"]), "interrupt", "{p:?}");
        let stepped = stepping.join().unwrap();
        assert_eq!((text(&stepped, &["stop", "reason"]), text(&stepped, &["stop", "step"])), ("interrupt".into(), text(&p, &["stop", "step"])), "{stepped:?}");
        let mut c = Conn::open(&dir);
        assert!(ok(&c.ask(&dir, "detach", "{}")));
    });
    let end = ipl.run(Ea(START), Step(20_000_000));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An attach that pauses, whose pause the IPL's end put off: the wait ends at the request's
/// timeout, attached, the pause still asked; the attachment is then used and let go as any.
#[test]
fn an_attach_whose_pause_the_ipl_end_put_off_is_bounded() {
    let (mut ipl, dir) = harness("native-attach-ipl-end", Some(DebugOptions::loopback()));
    let d = dir.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let client = std::thread::spawn(move || {
        let mut c = Conn::open(&d);
        let a = c.ask(&d, "attach", r#"{"pause": true, "timeout": 0.5}"#);
        tx.send(()).unwrap();
        assert_eq!(error(&a), "timeout", "{a:?}");
        assert!(text(&a, &["message"]).contains("the pause stays asked"), "{a:?}");
        let st = c.ask(&d, "status", "{}");
        assert_eq!(text(&st, &["status", "client"]), "native", "attached: {st:?}");
        assert!(ok(&c.ask(&d, "detach", "{}")));
    });
    // the attach is taken while the machine runs (its pause owed), then the IPL ends
    let t = Instant::now();
    while ipl.system.chassis.debug.as_ref().unwrap().waiters.is_empty() {
        ipl.system.debug_serve_running(&mut ipl.machine);
        std::thread::sleep(Duration::from_millis(1));
        assert!(t.elapsed() < Duration::from_secs(20), "the attach arrives");
    }
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let answered = loop {
        dbg.serve_standby();
        if rx.try_recv().is_ok() {
            break true;
        }
        if t.elapsed() > Duration::from_secs(10) {
            break false;
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(answered, "the attach is answered within its timeout");
    while !client.is_finished() {
        dbg.serve_standby();
        std::thread::sleep(Duration::from_millis(2));
    }
    client.join().unwrap();
    assert!(!dbg.due(), "the detach took the pause asked with it");
    dbg.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A native `pause`, and an `attach` with `pause` made again while attached, end the run
/// loop's nap between laps at once (the pause is taken before the next lap, not at the nap's
/// end).
#[test]
fn a_native_pause_ends_the_nap() {
    let (handle, shared, done, serve) = standby();
    let native = super::native::ops::Native::new(handle);
    let args = |text: &str| match solstice_formats::json::parse(text).unwrap() {
        solstice_formats::json::Value::Object(o) => o,
        _ => unreachable!(),
    };
    assert!(native.perform(1, "attach", &args("{}"), &|| true).is_ok());
    assert!(nap(&shared, 0.3) >= Duration::from_millis(250), "a nap is whole");
    let p = native.perform(1, "pause", &args(r#"{"wait": false}"#), &|| true).unwrap();
    assert_eq!(p.get("state").and_then(|v| v.as_str()), Some("pausing"));
    assert!(nap(&shared, 10.0) < Duration::from_secs(2), "pause: the nap ended");
    assert!(native.perform(1, "detach", &args("{}"), &|| true).is_ok());
    assert!(nap(&shared, 0.3) >= Duration::from_millis(250), "the detach lowered it");
    assert!(native.perform(1, "attach", &args("{}"), &|| true).is_ok());
    // in standby the pause is not taken: the attach's wait ends at its timeout
    let again = native.perform(1, "attach", &args(r#"{"pause": true, "timeout": 0.2}"#), &|| true);
    assert_eq!(again.unwrap_err().kind, "timeout");
    assert!(nap(&shared, 10.0) < Duration::from_secs(2), "attach again with pause: the nap ended");
    assert!(native.perform(1, "detach", &args("{}"), &|| true).is_ok());
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    serve.join().unwrap();
}

/// The native endpoint's `attach` with a pause in standby is answered at once, attached, with
/// `pause_pending` (and `solstice debug` says the next IPL waits); `status` names it until a
/// detach takes it back.
#[test]
fn a_native_attach_with_a_pause_in_standby_says_the_pause_is_pending() {
    let (handle, _shared, done, serve) = standby();
    let native = super::native::ops::Native::new(handle);
    let mut pause = solstice_formats::json::Object::new();
    pause.set("pause", true);
    let a = native.perform(1, "attach", &pause, &|| true).unwrap();
    assert_eq!((a.get("state").and_then(|v| v.as_str()), a.get("pause_pending").and_then(|v| v.as_bool())), (Some("running"), Some(true)), "{a:?}");
    assert!(super::native::cli::human(&a).ends_with("; the pause is pending: the next IPL waits at its first instruction"), "{}", super::native::cli::human(&a));
    let none = solstice_formats::json::Object::new();
    let st = native.perform(1, "status", &none, &|| true).unwrap();
    assert_eq!(st.get("status").and_then(|s| s.get("pause_pending")).and_then(|v| v.as_bool()), Some(true), "{st:?}");
    native.perform(1, "detach", &none, &|| true).unwrap();
    let a = native.perform(1, "attach", &none, &|| true).unwrap();
    assert!(a.get("pause_pending").is_none(), "no pause asked: {a:?}");
    let st = native.perform(1, "status", &none, &|| true).unwrap();
    assert_eq!(st.get("status").and_then(|s| s.get("pause_pending")).and_then(|v| v.as_bool()), Some(false), "the detach took it back: {st:?}");
    native.perform(1, "detach", &none, &|| true).unwrap();
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    serve.join().unwrap();
}
