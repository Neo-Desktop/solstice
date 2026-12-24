//! The native endpoint driven over its socket against the debugger's test harness: the token,
//! a second connection, malformed lines, and a whole session (attach, a breakpoint, continue and
//! wait, registers, memory, steps, detach); and `solstice debug` against the same.

use solstice_host::fs::Duplicate;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use solstice_formats::json::{self, Object, Value};

use super::cli;
use crate::debug::discovery::{self, Endpoint};
use crate::debug::tests::{harness, harness_with, waiting, LOOP, START};
use crate::run::{Ea, Step};

/// A connection: the hello read.
pub(crate) struct Conn {
    pub(crate) r: BufReader<TcpStream>,
    pub(crate) w: TcpStream,
    pub(crate) hello: Value,
}

impl Conn {
    pub(crate) fn open(dir: &Path) -> Conn {
        let addr = discovery::endpoint_of(dir, Endpoint::Api).unwrap();
        let w = TcpStream::connect(addr).unwrap();
        w.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let mut c = Conn { r: BufReader::new(w.duplicate().unwrap()), w, hello: Value::Null };
        c.hello = c.line().expect("the hello");
        c
    }

    pub(crate) fn line(&mut self) -> Option<Value> {
        let mut l = String::new();
        match self.r.read_line(&mut l) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(json::parse(&l).unwrap()),
        }
    }

    pub(crate) fn send(&mut self, text: &str) -> Option<Value> {
        self.w.write_all(format!("{text}\n").as_bytes()).unwrap();
        self.line()
    }

    /// A request with the token: its answer.
    pub(crate) fn ask(&mut self, dir: &Path, op: &str, args: &str) -> Value {
        let token = discovery::token_of(dir).unwrap();
        let mut o = match json::parse(args).unwrap() {
            Value::Object(o) => o,
            _ => Object::new(),
        };
        o.set("op", op);
        o.set("token", token);
        o.set("id", 9u64);
        self.send(&Value::Object(o).dump()).expect("an answer")
    }

    pub(crate) fn closed(&mut self) -> bool {
        self.line().is_none()
    }
}

/// A client thread's guard: a test that fails mid-session detaches, so the run goes to its end.
pub(crate) struct Release(pub(crate) PathBuf);

impl Drop for Release {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut c = Conn::open(&self.0);
            let _ = c.ask(&self.0, "detach", "{}");
        }
    }
}

pub(crate) fn ok(v: &Value) -> bool {
    v.get("ok").and_then(Value::as_bool) == Some(true)
}

pub(crate) fn error(v: &Value) -> &str {
    v.get("error").and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn at(v: &Value, path: &[&str]) -> Value {
    path.iter().fold(v.clone(), |v, k| v.get(k).cloned().unwrap_or(Value::Null))
}

pub(crate) fn text(v: &Value, path: &[&str]) -> String {
    match at(v, path) {
        Value::String(s) => s,
        other => other.dump(),
    }
}

/// The endpoint says hello, names itself in the session (owner-only files) and refuses a
/// connection whose first request has no token, a wrong one, or is not JSON, closing it.
#[test]
fn a_connection_without_the_token_is_refused() {
    let (ipl, dir) = harness("native-token", Some(waiting()));
    let session = crate::session::current(&dir).unwrap();
    for f in [discovery::DEBUG_PORT_FILE, discovery::TOKEN_FILE] {
        if let Some(mode) = solstice_host::fs::mode(&std::fs::metadata(session.join(f)).unwrap()) {
            assert_eq!(mode, 0o600, "{f}");
        }
    }
    let mut c = Conn::open(&dir);
    assert_eq!(text(&c.hello, &["hello"]), "solstice-debug");
    assert_eq!(at(&c.hello, &["protocol"]), Value::Int(1));
    let token = discovery::token_of(&dir).unwrap();
    assert_eq!(token.len(), 64);
    for first in [
        r#"{"id": 1, "op": "status"}"#.to_string(),
        format!(r#"{{"id": 2, "op": "status", "token": "{}"}}"#, &token[..63]),
        format!(r#"{{"id": 3, "op": "status", "token": "{token}0"}}"#),
        r#"{"id": 4, "op": "status", "token": 5}"#.to_string(),
        "not json".to_string(),
        r#"[1, 2]"#.to_string(),
    ] {
        let mut c = Conn::open(&dir);
        let a = c.send(&first).expect("an answer");
        assert_eq!((ok(&a), error(&a)), (false, "refused"), "{first}: {a:?}");
        assert!(c.closed(), "{first}: closed after the refusal");
    }
    // the right token: answered, and the connection stays
    let a = c.ask(&dir, "status", "{}");
    assert!(ok(&a), "{a:?}");
    assert_eq!(at(&a, &["id"]), Value::Int(9));
    assert_eq!(text(&a, &["status", "state"]), "running", "no IPL has run: the board's state");
    assert_eq!(text(&a, &["status", "access"]), waiting().access.name(), "the machine file's access, before any attach");
    // after it, a malformed line is answered and the connection kept
    for (bad, kind) in [("{nope", "bad-request"), ("[]", "bad-request"), (r#"{"id": 5}"#, "bad-request"), (r#"{"id": 6, "op": "fly"}"#, "bad-request"), (r#"{"id": 7, "op": "watch.add"}"#, "bad-request")] {
        let a = c.send(bad).expect("an answer");
        assert_eq!((ok(&a), error(&a)), (false, kind), "{bad}: {a:?}");
    }
    let a = c.send(r#"{"id": "x", "op": "registers.read"}"#).unwrap();
    assert_eq!((at(&a, &["id"]), error(&a)), (Value::String("x".into()), "not-attached"));
    ipl.system.chassis.debug.take().unwrap().shutdown();
    assert!(c.closed(), "the endpoint closes its connections when the run ends");
    assert!(!session.join(discovery::DEBUG_PORT_FILE).exists(), "and its file is withdrawn");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A whole session over the socket: attach (the machine waits at its first instruction), a
/// breakpoint, continue and wait for it, registers and memory, a step, a traced step, the
/// disassembly; a second connection is refused control but sees the status and may pause;
/// detaching lets the run go to its end.
#[test]
fn a_session_over_the_socket() {
    let (mut ipl, dir) = harness("native-session", Some(waiting()));
    let d = dir.clone();
    let client = std::thread::spawn(move || {
        let dir = d;
        let _release = Release(dir.clone());
        let mut c = Conn::open(&dir);
        let a = c.ask(&dir, "attach", r#"{"pause": true}"#);
        assert!(ok(&a), "{a:?}");
        assert_eq!((text(&a, &["state"]), text(&a, &["stop", "reason"]), text(&a, &["stop", "pc"])), ("paused".into(), "attached".into(), "1000".into()));
        assert_eq!(text(&a, &["stop", "disassembly"]), "addi r3, r3, 1");

        let mut other = Conn::open(&dir);
        let b = other.ask(&dir, "attach", "{}");
        assert_eq!(error(&b), "busy", "{b:?}");
        let b = other.ask(&dir, "registers.read", "{}");
        assert_eq!(error(&b), "busy");
        let b = other.ask(&dir, "status", "{}");
        assert_eq!((text(&b, &["status", "state"]), text(&b, &["status", "client"])), ("paused".into(), "native".into()));

        let bp = c.ask(&dir, "break.add", r#"{"ea": "0x1008", "condition": "hits >= 10"}"#);
        assert_eq!((text(&bp, &["breakpoint", "id"]), text(&bp, &["breakpoint", "target"])), ("1".into(), "ea 0x1008".into()), "{bp:?}");
        let hit = c.ask(&dir, "continue", r#"{"wait": true, "timeout": 20}"#);
        assert_eq!((text(&hit, &["stop", "reason"]), text(&hit, &["stop", "breakpoint"]), text(&hit, &["stop", "pc"])), ("breakpoint".into(), "1".into(), "1008".into()), "{hit:?}");
        assert_eq!(text(&hit, &["stop", "step"]), (9 * 5 + 2).to_string());
        let regs = c.ask(&dir, "registers.read", r#"{"registers": ["r3", "r4", "pc"]}"#);
        assert_eq!(regs.get("registers").unwrap().dump(), r#"{"r3": "a", "r4": "14", "pc": "1008"}"#);
        let mem = c.ask(&dir, "memory.read", r#"{"real": "1000", "length": 8}"#);
        assert_eq!(text(&mem, &["bytes"]), format!("{:08x}{:08x}", LOOP[0], LOOP[1]));
        let mem = c.ask(&dir, "memory.read", r#"{"ea": 8192, "length": 4}"#);
        assert_eq!((text(&mem, &["space"]), text(&mem, &["address"]), text(&mem, &["bytes"])), ("ea".into(), "2000".into(), format!("{:08x}", 9 + 18)));
        assert_eq!(error(&c.ask(&dir, "memory.read", r#"{"ea": "fffff", "length": 4}"#)), "unmapped");
        assert_eq!(error(&c.ask(&dir, "memory.read", r#"{"ea": 1, "real": 1}"#)), "bad-request");
        let t = c.ask(&dir, "translate", r#"{"ea": "0x1004"}"#);
        assert_eq!((text(&t, &["ea"]), text(&t, &["real"])), ("1004".into(), "1004".into()));
        // a record's pc goes back as it came (hex); a count's string is decimal (numbers.rs)
        let back = c.ask(&dir, "translate", &format!(r#"{{"ea": "{}"}}"#, text(&hit, &["stop", "pc"])));
        assert_eq!(text(&back, &["real"]), "1008", "{back:?}");
        let ten = c.ask(&dir, "disassemble", r#"{"ea": "1000", "count": "10"}"#);
        assert!(matches!(at(&ten, &["instructions"]), Value::Array(v) if v.len() == 10 && text(&v[0], &["ea"]) == "1000"), "{ten:?}");
        let dis = c.ask(&dir, "disassemble", r#"{"count": 3}"#);
        let list: Vec<String> = (0..3).map(|i| match at(&dis, &["instructions"]) {
            Value::Array(v) => text(&v[i], &["disassembly"]),
            _ => panic!("{dis:?}"),
        }).collect();
        assert_eq!(list, ["add r5, r3, r4", "stw r5, 0x2000(0)", "b 0x1000"]);

        let one = c.ask(&dir, "step", "{}");
        assert_eq!((text(&one, &["stop", "reason"]), text(&one, &["stop", "pc"]), text(&one, &["stop", "step"])), ("step".into(), "100c".into(), "48".into()));
        let traced = c.ask(&dir, "step", r#"{"count": 3, "trace": true}"#);
        let Value::Array(trace) = at(&traced, &["trace"]) else { panic!("{traced:?}") };
        let pcs: Vec<String> = trace.iter().map(|r| text(r, &["pc"])).collect();
        assert_eq!(pcs, ["1010", "1000", "1004"], "a record after each instruction");
        assert_eq!((text(&traced, &["from", "pc"]), text(&traced, &["stop", "step"])), ("100c".into(), "51".into()));
        let list = c.ask(&dir, "break.list", "{}");
        assert_eq!(text(&list, &["breakpoints"]).matches("\"id\"").count(), 1);
        let off = c.ask(&dir, "break.disable", r#"{"breakpoint": 1}"#);
        assert_eq!(text(&off, &["breakpoint", "enabled"]), "false", "{off:?}");
        assert_eq!(error(&c.ask(&dir, "break.remove", r#"{"breakpoint": 99}"#)), "bad-request");

        // running: the second connection's pause stops it, and its wait sees the pause
        let run = c.ask(&dir, "continue", "{}");
        assert_eq!(text(&run, &["state"]), "running");
        assert_eq!(error(&c.ask(&dir, "registers.read", "{}")), "not-paused");
        let p = other.ask(&dir, "pause", r#"{"timeout": 20}"#);
        assert_eq!(text(&p, &["stop", "reason"]), "interrupt", "{p:?}");
        let w = other.ask(&dir, "wait", "{}");
        assert_eq!(text(&w, &["stop", "step"]), text(&p, &["stop", "step"]));
        let rec = other.ask(&dir, "stop-record", "{}");
        assert_eq!(text(&rec, &["stop", "reason"]), "interrupt", "an observer reads the board's record");

        // the screen family: no bus in this machine, so no write; the trace's state and queries
        let st = c.ask(&dir, "screen-trace.start", r#"{"station": "0.0", "rows": "20..24", "command": ["wtd", "clear"]}"#);
        assert_eq!(at(&st, &["on"]), Value::Bool(true), "{st:?}");
        assert!(text(&st, &["file"]).ends_with("screen-trace.jsonl"), "{st:?}");
        assert_eq!(st.get("filter").unwrap().dump(), r#"{"stations": ["0.0"], "rows": [20, 24], "steps": null, "objects": [], "commands": ["11", "40"]}"#);
        let h = c.ask(&dir, "screen-trace.history", r#"{"row": 21}"#);
        assert_eq!((at(&h, &["row"]), h.get("writes").unwrap().dump()), (Value::Int(21), "[]".to_string()), "{h:?}");
        assert_eq!(c.ask(&dir, "screen-trace.records", "{}").get("value").unwrap().dump(), "[]");
        // the envelope's "id" is stripped; a record is named by its own field
        assert_eq!(error(&c.ask(&dir, "screen-trace.get", r#"{"id": 9}"#)), "bad-request");
        let e = c.ask(&dir, "screen-trace.get", r#"{"record": 9}"#);
        assert!(text(&e, &["message"]).contains("no record 9 is kept"), "{e:?}");
        assert_eq!(error(&c.ask(&dir, "screen-trace.start", r#"{"rows": "0"}"#)), "bad-request");
        let off = c.ask(&dir, "screen-trace.stop", "{}");
        assert_eq!(at(&off, &["on"]), Value::Bool(false), "{off:?}");

        let gone = c.ask(&dir, "detach", "{}");
        assert_eq!((ok(&gone), text(&gone, &["state"])), (true, "running".into()), "{gone:?}");
        assert_eq!(error(&c.ask(&dir, "registers.read", "{}")), "not-attached");
    });
    let end = ipl.run(Ea(START), Step(3_000_000));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A watchpoint is removed by its id over the native endpoint.  Regression: the server strips a
/// request's "id" from its arguments, so `watch.remove` (like `mapping-history.unselect` and
/// `provenance.untrack`) must carry the id in its own field ("watchpoint"), never "id" -- else
/// the id never reaches the machine and the watchpoint cannot be removed without detaching.
#[test]
fn a_watchpoint_is_removed_by_its_id() {
    let (mut ipl, dir) = harness("native-watch-remove", Some(waiting()));
    let d = dir.clone();
    let client = std::thread::spawn(move || {
        let _release = Release(d.clone());
        let mut c = Conn::open(&d);
        assert!(ok(&c.ask(&d, "attach", r#"{"pause": true}"#)));
        // the reply's "id" is the envelope's; the new watchpoint's is in its own field
        let added = c.ask(&d, "watch.add", r#"{"real": "1000", "length": 4, "access": "write"}"#);
        assert_eq!((at(&added, &["id"]), at(&added, &["watchpoint"])), (Value::Int(9), Value::Int(1)), "{added:?}");
        // so are a selection's and a tracked range's (the envelope's id 9 is not theirs)
        let sel = c.ask(&d, "mapping-history.select", r#"{"real": "2000", "length": 16}"#);
        assert_eq!((at(&sel, &["id"]), at(&sel, &["selection"])), (Value::Int(9), Value::Int(2)), "{sel:?}");
        let tr = c.ask(&d, "provenance.track", r#"{"real": "2000", "length": 8}"#);
        assert_eq!((at(&tr, &["id"]), at(&tr, &["track"])), (Value::Int(9), Value::Int(3)), "{tr:?}");
        assert!(ok(&c.ask(&d, "mapping-history.unselect", r#"{"selection": 2}"#)));
        assert!(ok(&c.ask(&d, "provenance.untrack", r#"{"track": 3}"#)));
        // the id is readable from the list too
        let list = c.ask(&d, "watch.list", "{}");
        let Value::Array(ws) = at(&list, &["value"]) else { panic!("{list:?}") };
        assert_eq!((ws.len(), text(&ws[0], &["id"])), (1, "1".into()), "{list:?}");
        // the request envelope's "id" is stripped: it cannot carry the watchpoint id
        assert_eq!(error(&c.ask(&d, "watch.remove", r#"{"id": 1}"#)), "bad-request");
        // its own field removes it
        let removed = c.ask(&d, "watch.remove", r#"{"watchpoint": 1}"#);
        assert_eq!(at(&removed, &["watchpoint"]), Value::Int(1), "watch.remove by its field: {removed:?}");
        assert_eq!(at(&c.ask(&d, "watch.list", "{}"), &["value"]).dump(), "[]");
        let _ = c.ask(&d, "detach", "{}");
    });
    let end = ipl.run(Ea(START), Step(3_000_000));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The attachment outlives its connection: a script's separate calls keep the breakpoint, the
/// next connection takes control; `solstice debug` makes each call and exits 0, or 1 when the
/// request is refused.
#[test]
fn solstice_debug_calls_share_one_attachment() {
    let (mut ipl, dir) = harness("native-cli", Some(waiting()));
    let d = dir.clone();
    let client = std::thread::spawn(move || {
        let dir: PathBuf = d;
        let _release = Release(dir.clone());
        let shown = dir.display().to_string();
        let run = |line: &str| -> i32 {
            let mut args = vec![shown.clone(), "--json".to_string()];
            args.extend(line.split_whitespace().map(str::to_string));
            cli::main("solstice", &args)
        };
        let ask = |line: &str| -> Object {
            let words: Vec<String> = line.split_whitespace().map(str::to_string).collect();
            let (op, a) = cli::request_of(&words).unwrap();
            cli::ask(&dir, &op, &a).unwrap()
        };
        let s = |o: &Object, path: &[&str]| text(&Value::Object(o.clone()), path);
        assert_eq!(run("registers"), 1, "not attached yet");
        assert_eq!(run("attach --pause"), 0);
        assert_eq!(run("break add --ea 0x100c"), 0);
        let hit = ask("continue --wait --timeout 20");
        assert_eq!((s(&hit, &["stop", "reason"]), s(&hit, &["stop", "pc"])), ("breakpoint".into(), "100c".into()), "{hit:?}");
        let regs = ask("registers r5 pc");
        assert_eq!((s(&regs, &["registers", "r5"]), s(&regs, &["registers", "pc"])), ("3".into(), "100c".into()));
        let mem = ask("memory read --real 0x1000 --length 4");
        assert_eq!(s(&mem, &["bytes"]), format!("{:08x}", LOOP[0]));
        let st = ask("step --count 2");
        assert_eq!(s(&st, &["stop", "pc"]), "1000");
        assert_eq!(run("step --count 30 --trace"), 0);
        assert_eq!(run("memory read --ea 0x8000000000400100 --length 64"), 1, "unmapped: exit 1");
        assert_eq!(run("watch list"), 0, "the watch family");
        assert_eq!(run("break remove x"), 2, "usage");
        assert_eq!(run("detach"), 0);
        assert_eq!(run("status"), 0);
    });
    let end = ipl.run(Ea(START), Step(3_000_000));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    ipl.system.chassis.debug.take().unwrap().shutdown();
    assert_eq!(cli::main("solstice", &[dir.display().to_string(), "status".into()]), 1, "the run ended: no endpoint");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `step --until-return` runs until the function returns to its caller: a call (bl) into a
/// two-instruction function, stepped into, then run out of.
#[test]
fn step_until_return_runs_out_of_the_function() {
    // 0x1000: bl 0x1100; addi r3,r3,1; b 0x1000.   0x1100: addi r4,r4,1; blr
    let main: [u32; 3] = [0x4800_0101, 0x3863_0001, 0x4BFF_FFF8];
    let func: [u32; 2] = [0x3884_0001, 0x4E80_0020];
    let (mut ipl, dir) = harness_with("native-return", Some(waiting()), &[(START, &main), (0x1100, &func)]);
    let d = dir.clone();
    let client = std::thread::spawn(move || {
        let dir = d;
        let _release = Release(dir.clone());
        let mut c = Conn::open(&dir);
        assert!(ok(&c.ask(&dir, "attach", r#"{"pause": true}"#)));
        let into = c.ask(&dir, "step", "{}");
        assert_eq!(text(&into, &["stop", "pc"]), "1100");
        let out = c.ask(&dir, "step", r#"{"until_return": true, "timeout": 20}"#);
        assert_eq!((text(&out, &["stop", "pc"]), text(&out, &["until_return", "returned"]), text(&out, &["stop", "step"])), ("1004".into(), "true".into(), "3".into()), "{out:?}");
        let list = c.ask(&dir, "break.list", "{}");
        assert_eq!(text(&list, &["breakpoints"]), "[]", "the temporary breakpoint is gone");
        assert!(ok(&c.ask(&dir, "detach", "{}")));
    });
    let end = ipl.run(Ea(START), Step(1_000_000));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The families through `solstice debug`: a manifest loaded, registers and memory written with a
/// guard (a wrong guard writes nothing), a patch from files over the bytes a file expects, the
/// audit; a checkpoint saved, stepped past and restored, forked, listed and deleted.
#[test]
fn the_families_through_solstice_debug() {
    use crate::debug::DebugAccess;
    let cow = std::env::temp_dir().join(format!("solstice-debug-native-cow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cow);
    let options = crate::debug::DebugOptions { access: DebugAccess::Write, checkpoint_dir: Some(cow.clone()), ..waiting() };
    let (mut ipl, dir) = harness("native-families", Some(options));
    let files = dir.join("client");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("m.json"), r#"{"schema": "solstice-debug-symbols-v1", "object": "OBJA", "labels": {"top": "0x0"}}"#).unwrap();
    std::fs::write(files.join("old.bin"), LOOP[2].to_be_bytes()).unwrap();
    std::fs::write(files.join("new.bin"), 0x38A0_0007u32.to_be_bytes()).unwrap();
    let d = dir.clone();
    let client = std::thread::spawn(move || {
        let dir: PathBuf = d;
        let _release = Release(dir.clone());
        let f = |n: &str| dir.join("client").join(n).display().to_string();
        let ask = |line: &str| -> Value {
            let words: Vec<String> = line.split_whitespace().map(str::to_string).collect();
            let (op, a) = cli::request_of(&words).unwrap();
            Value::Object(cli::ask(&dir, &op, &a).unwrap())
        };
        let must = |line: &str| -> Value {
            let v = ask(line);
            assert!(ok(&v), "{line}: {v:?}");
            v
        };
        must("attach --pause");
        let m = must(&format!("symbols load {}", f("m.json")));
        assert_eq!(text(&m, &["object"]), "OBJA", "{m:?}");
        assert!(text(&must("symbols list"), &[]).contains("OBJA"));
        must("registers write r3=0x10");
        assert_eq!(text(&must("registers r3"), &["registers", "r3"]), "10");
        let bad = ask("memory write --target real:0x2000 --bytes 0000002a --expect 11111111");
        assert_eq!(error(&bad), "mismatch", "{bad:?}");
        must("memory write --target real:0x2000 --bytes 0000002a --expect 00000000");
        assert_eq!(text(&must("memory read --real 0x2000 --length 4"), &["bytes"]), "0000002a");
        must(&format!("patch apply p1 --target real:0x1008 --file {} --expect-file {}", f("new.bin"), f("old.bin")));
        assert!(text(&must("disassemble 0x1008"), &["instructions"]).contains("li r5, 7"));
        assert!(text(&must("patch list"), &[]).contains("p1"));
        assert!(text(&must("audit"), &[]).contains("registers.write"), "the audit names the writes");

        must("checkpoint save c1");
        must("step --count 5");
        assert_eq!(text(&must("registers r3"), &["registers", "r3"]), "11");
        must("checkpoint restore c1");
        let back = must("registers r3 pc");
        assert_eq!((text(&back, &["registers", "r3"]), text(&back, &["registers", "pc"])), ("10".into(), "1000".into()));
        must("checkpoint fork c2 c1");
        let list = text(&must("checkpoint list"), &[]);
        assert!(list.contains("c1") && list.contains("c2"), "{list}");
        must("checkpoint delete c2");
        assert_eq!(error(&ask("checkpoint restore nope")), "bad-request");
        must("patch undo p1");
        must("detach");
    });
    let end = ipl.run(Ea(START), Step(1_000_000));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&cow);
}

/// A client that dies with its connection still open keeps control of the attachment: another
/// connection with the token takes it over (`attach` with `take_over`), the old one is refused
/// from then on, and the new one detaches, so the run goes on.
#[test]
fn a_stale_attachment_is_taken_over() {
    let (mut ipl, dir) = harness("native-take-over", Some(waiting()));
    let d = dir.clone();
    let client = std::thread::spawn(move || {
        let dir = d;
        let _release = Release(dir.clone());
        let mut hung = Conn::open(&dir);
        assert!(ok(&hung.ask(&dir, "attach", r#"{"pause": true}"#)));
        assert!(ok(&hung.ask(&dir, "break.add", r#"{"ea": "1008"}"#)));
        // the client hangs: its connection stays open, it sends nothing more
        let mut next = Conn::open(&dir);
        let busy = next.ask(&dir, "attach", "{}");
        assert_eq!(error(&busy), "busy", "{busy:?}");
        assert!(text(&busy, &["message"]).contains("take_over"), "the refusal names the way out: {busy:?}");
        let took = next.ask(&dir, "attach", r#"{"take_over": true}"#);
        assert!(ok(&took), "{took:?}");
        assert_eq!((text(&took, &["taken_over"]), text(&took, &["again"]), text(&took, &["state"])), ("true".into(), "true".into(), "paused".into()));
        assert_eq!(text(&next.ask(&dir, "break.list", "{}"), &["breakpoints"]).matches("\"id\"").count(), 1, "the attachment, breakpoints and all");
        assert_eq!(error(&hung.ask(&dir, "registers.read", "{}")), "busy", "the old connection has lost control");
        let gone = next.ask(&dir, "detach", "{}");
        assert_eq!((ok(&gone), text(&gone, &["state"])), (true, "running".into()), "{gone:?}");
        // with no attachment, take_over is a plain attach
        let again = next.ask(&dir, "attach", r#"{"take_over": true}"#);
        assert!(ok(&again) && at(&again, &["taken_over"]) == Value::Null, "{again:?}");
        assert!(ok(&next.ask(&dir, "detach", "{}")));
    });
    let end = ipl.run(Ea(START), Step(3_000_000));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    let _ = std::fs::remove_dir_all(&dir);
}
