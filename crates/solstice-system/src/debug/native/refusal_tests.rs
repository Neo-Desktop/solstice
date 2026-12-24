//! The native endpoint's refusals, each driven over its socket: the handshake's limits, lines
//! the endpoint does not take, and requests refused before anything reaches the machine.

use solstice_host::fs::Duplicate;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use solstice_formats::json::{self, Value};

use super::ops::{FAMILY_OPS, MAX_DISASSEMBLE, MAX_TRACE};
use super::server::{AUTH_LINE_MAX, AUTH_WITHIN, CONNECTIONS_MAX, LINE_MAX};
use super::tests::{error, ok, text, Conn, Release};
use crate::debug::discovery::{self, Endpoint};
use crate::debug::tests::{harness, waiting, START};
use crate::run::{Ea, Step};

/// A raw connection to the endpoint, the hello not read.
fn raw(dir: &std::path::Path) -> (BufReader<TcpStream>, TcpStream) {
    let addr = discovery::endpoint_of(dir, Endpoint::Api).unwrap();
    let w = TcpStream::connect(addr).unwrap();
    w.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    (BufReader::new(w.duplicate().unwrap()), w)
}

fn line(r: &mut BufReader<TcpStream>) -> Option<Value> {
    let mut l = String::new();
    match r.read_line(&mut l) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(json::parse(&l).unwrap()),
    }
}

/// Before the token, a line longer than a first request needs is refused at its limit (not
/// read on to the endpoint's general limit), and the connection closed.
#[test]
fn a_long_line_before_the_token_is_refused_at_its_limit() {
    let (ipl, dir) = harness("native-auth-line", Some(waiting()));
    let (mut r, mut w) = raw(&dir);
    assert!(line(&mut r).is_some(), "the hello");
    w.write_all(&vec![b'x'; AUTH_LINE_MAX as usize + 1]).unwrap();
    let a = line(&mut r).expect("an answer at the limit");
    assert_eq!((error(&a), text(&a, &["message"])), ("refused", "the line is too long".to_string()), "{a:?}");
    assert!(line(&mut r).is_none(), "closed");
    ipl.system.chassis.debug.take().unwrap().shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The handshake has one deadline: a client trickling a byte at a time (each read in time) is
/// refused once the deadline passes.
#[test]
fn the_handshake_has_one_deadline_not_one_per_read() {
    let (ipl, dir) = harness("native-auth-deadline", Some(waiting()));
    // before the connection: the server's deadline starts once it has written the hello, and
    // the hello read here would leave this clock behind it by however long the read took (#450)
    let began = Instant::now();
    let (mut r, mut w) = raw(&dir);
    assert!(line(&mut r).is_some(), "the hello");
    let trickle = std::thread::spawn(move || {
        while began.elapsed() < AUTH_WITHIN * 3 {
            if w.write_all(b" ").is_err() {
                return;
            }
            std::thread::sleep(AUTH_WITHIN / 8);
        }
    });
    let a = line(&mut r).expect("the refusal");
    let took = began.elapsed();
    assert_eq!((error(&a), text(&a, &["message"])), ("refused", "no request in time".to_string()), "{a:?}");
    assert!(took >= AUTH_WITHIN && took < AUTH_WITHIN * 2, "refused at the deadline: {took:?}");
    assert!(line(&mut r).is_none(), "closed");
    trickle.join().unwrap();
    // a client that sends its first request in time is served as before
    let mut c = Conn::open(&dir);
    assert_eq!(text(&c.ask(&dir, "status", "{}"), &["ok"]), "true");
    ipl.system.chassis.debug.take().unwrap().shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A timeout that is not a duration (negative, not a number, beyond what a duration holds) is
/// refused and the connection kept; a `continue` or `step --until-return` whose timeout is
/// refused leaves the machine as it stood: paused, no breakpoint added.
#[test]
fn a_bad_timeout_is_refused_before_anything_is_sent() {
    let (mut ipl, dir) = harness("native-timeouts", Some(waiting()));
    let d = dir.clone();
    let client = std::thread::spawn(move || {
        let dir = d;
        let _release = Release(dir.clone());
        let mut c = Conn::open(&dir);
        assert!(ok(&c.ask(&dir, "attach", r#"{"pause": true}"#)));
        let at = c.ask(&dir, "status", "{}");
        for t in ["-1", "1e300", "\"soon\"", "true", "[]"] {
            for (op, args) in [("wait", ""), ("pause", ""), ("continue", r#""wait": true, "#), ("step", r#""until_return": true, "#), ("attach", r#""pause": true, "#)] {
                let a = c.ask(&dir, op, &format!(r#"{{{args}"timeout": {t}}}"#));
                assert_eq!((error(&a), text(&a, &["message"])), ("bad-request", "timeout: seconds, 0 or more".to_string()), "{op} {t}: {a:?}");
            }
        }
        let now = c.ask(&dir, "status", "{}");
        assert_eq!((text(&now, &["status", "state"]), text(&now, &["status", "step"])), ("paused".to_string(), text(&at, &["status", "step"])), "still paused where it stood");
        assert_eq!(text(&c.ask(&dir, "break.list", "{}"), &["breakpoints"]), "[]", "until_return added no breakpoint");
        assert!(ok(&c.ask(&dir, "wait", r#"{"timeout": 0.5}"#)), "a fraction is a timeout");
        assert!(ok(&c.ask(&dir, "detach", "{}")));
    });
    let end = ipl.run(Ea(START), Step(1_000_000));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A connection's thread that unwinds still lets go: its place in the list is freed and the
/// attachment it controlled waits for the next connection.
#[test]
fn a_connection_that_panics_lets_go_of_the_endpoint() {
    use std::sync::{Arc, Mutex};
    let mut dbg = crate::debug::DebugController::new(crate::debug::DebugOptions::loopback());
    let native = Arc::new(super::ops::Native::new(dbg.handle()));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d = done.clone();
    let standby = std::thread::spawn(move || {
        while !d.load(std::sync::atomic::Ordering::Relaxed) {
            dbg.serve_standby();
            std::thread::sleep(Duration::from_millis(2));
        }
        dbg.shutdown();
    });
    let none = solstice_formats::json::Object::new();
    assert!(native.perform(5, "attach", &none, &|| true).is_ok());
    assert_eq!(native.perform(6, "registers.read", &none, &|| true).unwrap_err().kind, "busy");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let conns = Arc::new(Mutex::new(vec![(5u64, stream)]));
    let leaving = super::server::Leaving { id: 5, native: native.clone(), conns: conns.clone() };
    let t = std::thread::spawn(move || {
        let _guard = leaving;
        panic!("a request's bug");
    });
    assert!(t.join().is_err());
    assert!(conns.lock().unwrap().is_empty(), "its place is free");
    assert_eq!(native.perform(6, "registers.read", &none, &|| true).unwrap_err().kind, "no-processor", "the next connection controls the attachment");
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    standby.join().unwrap();
}

/// After the token: a line past the endpoint's limit, and one that is not UTF-8, are answered
/// `bad-request` and the connection closed; before it, a line that is not UTF-8 is refused.
#[test]
fn a_long_line_and_one_not_utf8_close_the_connection() {
    let (ipl, dir) = harness("native-lines", Some(waiting()));
    let mut c = Conn::open(&dir);
    assert!(ok(&c.ask(&dir, "status", "{}")));
    c.w.write_all(&vec![b'x'; LINE_MAX as usize + 1]).unwrap();
    let a = c.line().expect("an answer at the limit");
    assert_eq!((error(&a), text(&a, &["message"])), ("bad-request", "the line is too long".to_string()), "{a:?}");
    assert!(c.closed());
    let mut c = Conn::open(&dir);
    assert!(ok(&c.ask(&dir, "status", "{}")));
    c.w.write_all(b"{\"op\": \"status\", \"x\": \"\xff\xfe\"}\n").unwrap();
    let a = c.line().expect("an answer");
    assert_eq!((error(&a), text(&a, &["message"])), ("bad-request", "the line is not UTF-8".to_string()), "{a:?}");
    assert!(c.closed());
    let (mut r, mut w) = raw(&dir);
    assert!(line(&mut r).is_some(), "the hello");
    w.write_all(b"\xff\n").unwrap();
    assert_eq!(error(&line(&mut r).expect("an answer")), "refused");
    ipl.system.chassis.debug.take().unwrap().shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The endpoint serves at most CONNECTIONS_MAX connections at once: the next is refused with
/// no hello; once one closes, a new one is served.
#[test]
fn connections_past_the_cap_are_refused() {
    let (ipl, dir) = harness("native-cap", Some(waiting()));
    // each connection sends its first request as soon as it has its hello: one opened while
    // the others open after it would have them all within its AUTH_WITHIN
    let mut held: Vec<Conn> = Vec::new();
    for _ in 0..CONNECTIONS_MAX {
        let mut c = Conn::open(&dir);
        assert!(ok(&c.ask(&dir, "status", "{}")));
        held.push(c);
    }
    let (mut r, _w) = raw(&dir);
    let a = line(&mut r).expect("the refusal, in place of the hello");
    assert_eq!((error(&a), text(&a, &["message"])), ("refused", "too many connections".to_string()), "{a:?}");
    drop(held.pop());
    let began = Instant::now();
    let served = loop {
        let (mut r, _w) = raw(&dir);
        let first = line(&mut r).expect("a line");
        if first.get("hello").is_some() {
            break true;
        }
        if began.elapsed() > Duration::from_secs(10) {
            break false;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(served, "a closed connection frees its place");
    ipl.system.chassis.debug.take().unwrap().shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A peer beyond the loopback address is refused at connect (no hello) unless the endpoint
/// was started for remote clients.  Needs a non-loopback address on this host; skipped without.
#[test]
fn a_peer_beyond_the_loopback_is_refused() {
    let Some(local) = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|u| u.connect("192.0.2.1:9").and_then(|_| u.local_addr())).ok().map(|a| a.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified()) else {
        eprintln!("no non-loopback address: skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("solstice-debug-native-remote-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut dbg = crate::debug::DebugController::new(crate::debug::DebugOptions::loopback());
    let any: std::net::SocketAddr = "0.0.0.0:0".parse().unwrap();
    for (allow, refused) in [(false, true), (true, false)] {
        let mut server = super::server::NativeServer::start(any, allow, &dbg.handle(), &dir).unwrap();
        let w = TcpStream::connect((local, server.addr().port())).unwrap();
        w.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let first = line(&mut BufReader::new(w)).expect("a line");
        if refused {
            assert_eq!(error(&first), "refused", "{first:?}");
            assert!(text(&first, &["message"]).contains("loopback address only"), "{first:?}");
        } else {
            assert_eq!(text(&first, &["hello"]), "solstice-debug", "{first:?}");
        }
        crate::debug::Frontend::shutdown(&mut server);
    }
    dbg.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Requests refused before anything is sent to the machine: a pause with no attachment, a
/// traced step past its limit, a step of 0, reads and disassemblies past their lengths, a
/// breakpoint with no target, an op no family claims.  Every family op of the list is claimed
/// by a family of this build (none answers `unsupported`).
#[test]
fn requests_refused_before_the_machine() {
    let (ipl, dir) = harness("native-refusals", Some(waiting()));
    let mut c = Conn::open(&dir);
    let refused = |c: &mut Conn, op: &str, args: &str, kind: &str, why: &str| {
        let a = c.ask(&dir, op, args);
        assert_eq!(error(&a), kind, "{op} {args}: {a:?}");
        assert!(text(&a, &["message"]).contains(why), "{op} {args}: {a:?}");
    };
    refused(&mut c, "pause", "{}", "not-attached", "attach first");
    refused(&mut c, "step", &format!(r#"{{"count": {}, "trace": true}}"#, MAX_TRACE + 1), "bad-request", "at most 100000 with trace");
    refused(&mut c, "step", r#"{"count": 0}"#, "bad-request", "count: at least 1");
    refused(&mut c, "memory.read", r#"{"ea": "1000", "length": 0}"#, "bad-request", "length: 1 to");
    refused(&mut c, "memory.read", &format!(r#"{{"ea": "1000", "length": {}}}"#, crate::debug::READ_MAX + 1), "bad-request", "length: 1 to");
    refused(&mut c, "disassemble", r#"{"count": 0}"#, "bad-request", "count: 1 to 4096");
    refused(&mut c, "disassemble", &format!(r#"{{"count": {}}}"#, MAX_DISASSEMBLE + 1), "bad-request", "count: 1 to 4096");
    refused(&mut c, "break.add", "{}", "bad-request", "one of ea, real, object");
    refused(&mut c, "break.add", r#"{"ea": "1000", "real": "1000"}"#, "bad-request", "one of ea, real, object");
    refused(&mut c, "fly", "{}", "bad-request", "no op \"fly\"");
    for op in FAMILY_OPS {
        assert!(super::super::families::from_op(op, &solstice_formats::json::Object::new()).is_some(), "{op}: claimed by a family");
    }
    ipl.system.chassis.debug.take().unwrap().shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
