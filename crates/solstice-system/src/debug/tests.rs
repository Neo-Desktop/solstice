//! The debugger driven against a machine with no image: a loop of constructed instructions run
//! by the system's own run loop, a client on another thread.

use std::path::PathBuf;
use std::time::Duration;

use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_machine_ppcas::PowerPcMachine;

use super::*;
use crate::config::{IplSelection, IplType, Keylock};
use crate::run::{Ea, Step};
use crate::system::Ipl;
use crate::media::Media;

/// The loop: r3 += 1, r4 += 2, r5 = r3 + r4, stored at real 0x2000, and back.
pub(crate) const LOOP: [u32; 5] = [0x3863_0001, 0x3884_0002, 0x7CA3_2214, 0x90A0_2000, 0x4BFF_FFF0];
pub(crate) const START: u64 = 0x1000;
pub(crate) const WAIT: Duration = Duration::from_secs(20);

/// A system assembled without an image, its machine a bare 1 MB one holding [`LOOP`] at
/// [`START`], its callouts installed as a boot installs them; with a debugger when `debug`.
/// Run it with `Ipl::run(Ea(START), Step(budget))`.
pub(crate) fn harness(name: &str, debug: Option<DebugOptions>) -> (Ipl<'static>, PathBuf) {
    harness_with(name, debug, &[(START, &LOOP)])
}

/// [`harness`] with other code: each `(real, words)` placed.
pub(crate) fn harness_with(name: &str, debug: Option<DebugOptions>, code: &[(u64, &[u32])]) -> (Ipl<'static>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("solstice-debug-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let shown = dir.display().to_string();
    static PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(24_100);
    let port = PORT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let req = crate::assets::InitRequest {
        edits: crate::assets::Edits { stations: vec![crate::assets::Given::station(&format!("0.0=3477-FC:{port}"))], ..Default::default() },
        ..Default::default()
    };
    crate::assets::init(&shown, &req).unwrap();
    let config = crate::assets::load_chassis(&shown).unwrap();
    let session = crate::session::open_session(&dir, crate::session::TerminalMode::Trace, true, false, Box::new(std::io::sink())).unwrap();
    let ipl = IplSelection { ipl_type: IplType::A, keylock: Keylock::Manual, machine: dir.clone(), ..IplSelection::default() };
    let mut built = Ipl::assemble(config, ipl, session, Media::default(), None, "test").unwrap();
    let mut m = Machine::sharing(1 << 20, &built.system.chassis.shared);
    for (at, words) in code {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
        m.write_real(*at, &bytes, None).unwrap();
    }
    built.machine = m;
    built.system.bus.live = false;
    built.observe(Box::new(Watcher));
    built.system.install_callouts(&mut built.machine).unwrap();
    if let Some(options) = debug {
        built.system.chassis.start_debug(options).unwrap();
    }
    (built, dir)
}

/// What a run leaves that a debugger must not change: the steps, the loop's registers and the
/// PC, the stored word, and the events (step, kind, text).
fn outcome(ipl: &Ipl, dir: &std::path::Path) -> (u64, [u64; 4], Vec<u8>, Vec<String>) {
    let m = &ipl.machine;
    let regs = [m.read(Register::Gpr(3)), m.read(Register::Gpr(4)), m.read(Register::Gpr(5)), m.read(Register::Pc)];
    let text = std::fs::read_to_string(crate::session::current(dir).unwrap().join("events.jsonl")).unwrap();
    let events = text
        .lines()
        .filter_map(|l| solstice_formats::json::parse(l).ok())
        .map(|v| {
            let f = |k: &str| v.get(k).map(|x| x.dump()).unwrap_or_default();
            format!("{} {} {}", f("step"), f("kind"), f("text"))
        })
        .collect();
    (m.instructions_retired(), regs, m.read_real(0x2000, 4).unwrap(), events)
}

/// An observer of the loop: the first 40 executions of its third instruction (where the test's
/// breakpoint is too) and every 200,000 steps, each an event naming r3 and r5.
struct Watcher;

impl solstice_observe::Observer for Watcher {
    fn name(&self) -> &str {
        "watcher"
    }
    fn arm(&mut self, cx: &mut solstice_observe::Ctx<'_>) -> Result<(), String> {
        use solstice_observe::{Budget, Deadline, ExecuteArm, Site};
        cx.execute(ExecuteArm::new("third").site(Site::Ea(START + 8)).budget(Budget::Calls(40)));
        cx.deadline("tick", Deadline::Every { period: 200_000, first: None });
        Ok(())
    }
    fn execute(&mut self, cx: &mut solstice_observe::Ctx<'_>, hit: &solstice_observe::Hit) {
        let (r3, r5) = (cx.probe.reg(Register::Gpr(3)), cx.probe.reg(Register::Gpr(5)));
        cx.emit("WATCH", &format!("third #{} at {}: r3 {r3} r5 {r5}", hit.delivery, hit.step));
    }
    fn deadline(&mut self, cx: &mut solstice_observe::Ctx<'_>, _arm: solstice_observe::ArmId, due: u64) {
        let r3 = cx.probe.reg(Register::Gpr(3));
        cx.emit("TICK", &format!("{due}: r3 {r3}"));
    }
}

pub(crate) fn waiting() -> DebugOptions {
    DebugOptions { wait_for_client: true, ..DebugOptions::loopback() }
}

pub(crate) fn stopped(r: Result<Reply, DebugError>) -> StopRecord {
    match r {
        Ok(Reply::Stopped(rec)) => rec,
        other => panic!("not a stop: {other:?}"),
    }
}

pub(crate) fn registers(c: &DebugClient, regs: &[Register]) -> Vec<u64> {
    match c.send(Command::ReadRegisters(regs.to_vec())) {
        Ok(Reply::Registers(v)) => v.into_iter().map(|(_, x)| x).collect(),
        other => panic!("{other:?}"),
    }
}

/// The first instruction waits for a client; a breakpoint stops before its instruction, and
/// continuing executes it without stopping there again until the loop comes round; a step of n
/// retires n; the interrupt pauses a running machine; reads see the paused machine; detaching
/// lets it run to its cap.  The run's steps, registers, store and events are those of the same
/// run with no debugger.
#[test]
fn a_debugger_that_only_reads_leaves_the_run_as_it_was() {
    const BUDGET: u64 = 3_000_000;
    let (mut plain, plain_dir) = harness("plain", None);
    assert_eq!(plain.run(Ea(START), Step(BUDGET)), crate::system::End::Stopped);
    assert_eq!(plain.system.stopped_by(), Some("step budget (3000000) exhausted"));
    let without = outcome(&plain, &plain_dir);
    drop(plain);

    let (mut ipl, dir) = harness("attached", Some(waiting()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        let (_, first) = handle.wait_stop(0, WAIT).expect("the first instruction waits");
        assert_eq!((first.reason.clone(), first.pc, first.step), (PauseReason::Attached, START, 0));
        let c = handle.attach("test", true).unwrap();
        let rec = stopped(c.send(Command::StopRecord));
        assert_eq!(rec.instruction, Some(LOOP[0]));
        assert_eq!(rec.disassembly.as_deref(), Some("addi r3, r3, 1"));
        let json = solstice_formats::json::Value::from(rec.to_json()).dump();
        assert!(json.starts_with("{\"reason\": \"attached\", \"step\": 0, \"pc\": \"1000\", \"real\": \"00001000\""), "{json}");

        // a breakpoint at the third instruction (an observer's site too), from its 1000th arrival
        let spec = BreakpointSpec {
            condition: Some(Condition::HitCount { compare: Compare::Ge, value: 1000 }),
            ..BreakpointSpec::at(BreakpointTarget::Effective(START + 8))
        };
        let Reply::Breakpoint(b) = c.send(Command::BreakAdd(spec)).unwrap() else { panic!() };
        assert_eq!((b.sites.clone(), b.pending.clone()), (vec![SiteAddr::Effective(START + 8)], None));
        let epoch = handle.epoch();
        assert_eq!(c.send(Command::Continue).unwrap(), Reply::Running);
        let (epoch, hit) = handle.wait_stop(epoch, WAIT).expect("the breakpoint");
        assert_eq!((hit.reason.clone(), hit.pc, hit.step), (PauseReason::Breakpoint(b.id), START + 8, 999 * 5 + 2));
        assert_eq!(registers(&c, &[Register::Gpr(3), Register::Gpr(4), Register::Gpr(5)]), [1000, 2000, 999 + 1998], "before its instruction");
        // continuing executes it and stops at the next time round, not here
        c.send(Command::Continue).unwrap();
        let (epoch, again) = handle.wait_stop(epoch, WAIT).unwrap();
        assert_eq!((again.pc, again.step), (START + 8, hit.step + 5));
        assert_eq!(registers(&c, &[Register::Gpr(5)]), [3000]);
        // a step from the breakpoint retires its instruction first
        let one = stopped(c.send(Command::Step { count: 1 }));
        assert_eq!((one.reason.clone(), one.pc, one.step), (PauseReason::SingleStep, START + 12, again.step + 1));
        assert_eq!(registers(&c, &[Register::Gpr(5)]), [3003]);
        // a step that comes round to the breakpoint stops there, short of its count
        let short = stopped(c.send(Command::Step { count: 7 }));
        assert_eq!((short.reason.clone(), short.pc, short.step), (PauseReason::Breakpoint(b.id), START + 8, one.step + 4));
        let Reply::Breakpoint(gone) = c.send(Command::BreakRemove(b.id)).unwrap() else { panic!() };
        assert_eq!((gone.id, gone.hits, gone.stops), (b.id, 1002, 3));
        let seven = stopped(c.send(Command::Step { count: 7 }));
        assert_eq!((seven.reason.clone(), seven.pc, seven.step), (PauseReason::SingleStep, START + 16, short.step + 7));
        // reads: the stored word, the translation, the instruction; refused ranges
        let Reply::Bytes(word) = c.send(Command::ReadReal { real: 0x2000, len: 4 }).unwrap() else { panic!() };
        assert_eq!(u64::from(u32::from_be_bytes([word[0], word[1], word[2], word[3]])), 1003 + 2006);
        assert_eq!(c.send(Command::ReadEffective { ea: 0x2000, len: 4 }).unwrap(), Reply::Bytes(word.clone()));
        assert_eq!(c.send(Command::Translate { ea: 0x1004, forced: false }).unwrap(), Reply::Translation { ea: 0x1004, forced: false, real: Some(0x1004) });
        assert_eq!(c.send(Command::ReadEffective { ea: (1 << 20) - 2, len: 4 }).unwrap_err().kind, "unmapped", "all or nothing");
        assert_eq!(c.send(Command::ReadReal { real: 0, len: 0 }).unwrap_err().kind, "bad-request");
        let Reply::Instruction(i) = c.send(Command::Instruction { ea: Some(START + 16) }).unwrap() else { panic!() };
        assert_eq!((i.word, i.disassembly.as_deref()), (Some(LOOP[4]), Some("b 0x1000")));
        // the interrupt pauses the running machine wherever it is
        c.send(Command::Continue).unwrap();
        assert_eq!(c.send(Command::ReadRegisters(vec![Register::Pc])).unwrap_err().kind, "not-paused");
        c.interrupt();
        let (_, int) = handle.wait_stop(epoch + 2, WAIT).expect("the interrupt");
        assert_eq!(int.reason, PauseReason::Interrupt);
        let Reply::Status(st) = c.send(Command::Status).unwrap() else { panic!() };
        assert_eq!((st.state.name(), st.step, st.client.as_deref()), ("paused", int.step, Some("test")));
        c.detach().unwrap();
    });
    let end = ipl.run(Ea(START), Step(BUDGET));
    client.join().unwrap();
    assert_eq!(end, crate::system::End::Stopped);
    let with = outcome(&ipl, &dir);
    assert_eq!((with.0, with.1, &with.2), (without.0, without.1, &without.2));
    assert_eq!(with.3.iter().filter(|e| e.contains("\"WATCH\"")).count(), 40, "{:?}", with.3);
    assert_eq!(with.3.iter().filter(|e| e.contains("\"TICK\"")).count(), 15);
    assert_eq!(with.3, without.3, "the same events at the same steps");
    let trace = std::fs::read_to_string(crate::session::current(&dir).unwrap().join("trace.log")).unwrap();
    for line in ["DEBUG| attach: test, pausing", "(attached)", "(breakpoint #1)", "(interrupt)", "(step)", "DEBUG| detach: test"] {
        assert!(trace.contains(line), "the trace says {line:?}");
    }
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(plain_dir);
}

/// The machine file with `[debug]` holding `keys`, read and validated.
fn declared(keys: &str) -> Result<crate::config::ChassisConfig, String> {
    let base = crate::config::emit(&crate::config::default_chassis(), None);
    crate::config::tests::parse(&format!("{base}\n[debug]\n{keys}\n")).map_err(|e| e.0)
}

/// The options `[debug]` holding `keys` gives, paths relative to `base`.
fn table(keys: &str, base: &std::path::Path) -> Result<Option<DebugOptions>, String> {
    options::options(&declared(keys)?.debug, base)
}

/// No table, or no endpoint, no debugger (whatever the other keys say); the endpoints are the
/// loopback address's unless allow_remote; each refusal names its key.
#[test]
fn the_debug_table_is_validated_and_each_refusal_names_its_key() {
    let here = std::path::Path::new("/");
    assert_eq!(options::options(&crate::config::default_chassis().debug, here), Ok(None), "no table, no debugger");
    assert_eq!(table(r#"gdb_listen = """#, here), Ok(None), "both endpoints \"\": no debugger");
    let o = table(r#"gdb_listen = "127.0.0.1:0""#, here).unwrap().unwrap();
    assert_eq!((o.gdb_listen.unwrap().to_string(), o.api_listen, o.access), ("127.0.0.1:0".to_string(), None, DebugAccess::Read), "read is the default");
    let o = table(r#"api_listen = "localhost:4100""#, here).unwrap().unwrap();
    assert_eq!(o.api_listen.unwrap().to_string(), "127.0.0.1:4100");
    assert!(table(r#"api_listen = "[::1]:0""#, here).unwrap().unwrap().api_listen.unwrap().ip().is_loopback());
    for addr in ["0.0.0.0:1234", "10.1.2.3:0", "[::]:0"] {
        let why = declared(&format!("gdb_listen = \"{addr}\"")).unwrap_err();
        assert!(why.contains(&format!("[debug] gdb_listen = \"{addr}\": not a loopback address")) && why.contains("allow_remote = true"), "{why}");
        let why = declared(&format!("api_listen = \"{addr}\"")).unwrap_err();
        assert!(why.contains(&format!("[debug] api_listen = \"{addr}\": not a loopback address")), "{why}");
        let o = table(&format!("gdb_listen = \"{addr}\"\nallow_remote = true"), here).unwrap().unwrap();
        assert!(o.allow_remote, "allow_remote lets it");
    }
    for bad in ["4100", "localhost", "nowhere:12", "127.0.0.1:99999"] {
        assert!(declared(&format!("gdb_listen = \"{bad}\"")).unwrap_err().contains("want \"ADDRESS:PORT\""), "{bad}");
    }
    // no endpoint: no debugger, whatever the other keys say -- turning it off is emptying both
    let off = "access = \"write\"\nallow_remote = true\ncheckpoints = \"cp\"\ntoken_file = \"t\"";
    for keys in [r#"access = "write""#, "allow_remote = true", r#"checkpoints = "cp""#, r#"token_file = "t""#, off] {
        assert_eq!(table(keys, here), Ok(None), "{keys}");
        assert_eq!(table(&format!("gdb_listen = \"\"\napi_listen = \"\"\n{keys}"), here), Ok(None), "{keys}");
        assert_eq!(options::off_line(&declared(keys).unwrap()), Some("debugger: off -- [debug] names no endpoint (gdb_listen, api_listen, console_listen)"));
    }
    assert_eq!(options::off_line(&crate::config::default_chassis()), None, "no table, no line");
    assert_eq!(options::off_line(&declared(r#"api_listen = "127.0.0.1:0""#).unwrap()), None, "an endpoint, no line");
    assert!(declared("access = \"read-only\"").unwrap_err().contains("want one of read, checkpoint, write"), "a value the schema refuses still is");
    let gdb = r#"gdb_listen = "127.0.0.1:0""#;
    for (spelled, access) in [("read", DebugAccess::Read), ("checkpoint", DebugAccess::Checkpoint), ("write", DebugAccess::Write)] {
        assert_eq!(table(&format!("{gdb}\naccess = \"{spelled}\""), here).unwrap().unwrap().access, access);
    }
    let why = declared(&format!("{gdb}\naccess = \"read-only\"")).unwrap_err();
    assert!(why.contains("[debug]: access = 'read-only': want one of read, checkpoint, write"), "{why}");
    assert!(declared(&format!("{gdb}\ntoken_file = \"/tmp/t\"")).unwrap_err().contains("[debug] token_file: the token is the native API's"));
    assert!(declared("gdb_listen = \"127.0.0.1:4200\"\napi_listen = \"127.0.0.1:4200\"").unwrap_err().contains("cannot share an address"));
    let why = declared(&format!("{gdb}\ncheckpoints = \"cp\"")).unwrap_err();
    assert!(why.contains("[debug] checkpoints = \"cp\": access = \"read\" takes no checkpoint"), "{why}");
    assert!(declared("wait = true").unwrap_err().contains("[debug]: unknown key wait"));
    assert!(declared("gdb_listen = 4200").unwrap_err().contains("want text"));
    // what the host's files refuse, at power-on; paths relative to the machine file's directory
    let dir = std::env::temp_dir().join(format!("solstice-debug-table-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let o = table(&format!("{gdb}\naccess = \"checkpoint\"\ncheckpoints = \"cp\""), &dir).unwrap().unwrap();
    assert_eq!(o.checkpoint_dir.as_deref(), Some(dir.join("cp").as_path()), "relative to the machine file");
    std::fs::write(dir.join("cp"), "x").unwrap();
    let why = table(&format!("{gdb}\naccess = \"checkpoint\"\ncheckpoints = \"cp\""), &dir).unwrap_err();
    assert!(why.contains("[debug] checkpoints = \"cp\": there is a file there, not a directory"), "{why}");
    // (a host that keeps no permission bits cannot open a file to others this way)
    std::fs::write(dir.join("token"), "x").unwrap();
    if solstice_host::fs::set_mode(&dir.join("token"), 0o644).is_ok() {
        let why = table("api_listen = \"127.0.0.1:0\"\ntoken_file = \"token\"", &dir).unwrap_err();
        assert!(why.contains("[debug] token_file = \"token\": its mode is 644"), "{why}");
        solstice_host::fs::set_mode(&dir.join("token"), 0o600).unwrap();
        let o = table("api_listen = \"127.0.0.1:0\"\ntoken_file = \"token\"", &dir).unwrap().unwrap();
        assert_eq!(o.token_file.as_deref(), Some(dir.join("token").as_path()));
    }
    std::fs::create_dir(dir.join("tokdir")).unwrap();
    let why = table("api_listen = \"127.0.0.1:0\"\ntoken_file = \"tokdir\"", &dir).unwrap_err();
    assert!(why.contains("[debug] token_file = \"tokdir\": not a file"), "{why}");
    crate::remove_test_dir(&dir);
}

/// The table writes back as the file spells it, and the banner names each key's value and how
/// it got it; with no table, nothing of it is written.
#[test]
fn the_debug_table_writes_back_and_shows_in_the_banner() {
    let plain = crate::config::emit(&crate::config::default_chassis(), None);
    assert!(!plain.contains("[debug]"), "no table written at the defaults");
    let c = declared("gdb_listen = \"127.0.0.1:2345\"\naccess = \"write\"\ncheckpoints = \"cp\"").unwrap();
    let text = crate::config::emit(&c, None);
    let tail = &text[text.find("\n[debug]").unwrap()..];
    assert_eq!(tail, r#"
[debug]
gdb_listen = "127.0.0.1:2345"  # the GDB endpoint: "" = none
access = "write"               # read, checkpoint or write
checkpoints = "cp"             # the checkpoints' directory
"#);
    assert_eq!(crate::config::tests::parse(&text).unwrap().debug, c.debug, "read back as written");
    let banner: Vec<String> = crate::config::banner_lines(&c, "").into_iter().filter(|l| l.starts_with("[debug]")).collect();
    assert_eq!(banner, [
        r#"[debug] gdb_listen = "127.0.0.1:2345"  (declared)"#,
        r#"[debug] api_listen = ""                (default)"#,
        r#"[debug] access = "write"               (declared)"#,
        r#"[debug] allow_remote = false           (default)"#,
        r#"[debug] checkpoints = "cp"             (declared)"#,
        r#"[debug] token_file = ""                (default)"#,
        r#"[debug] disk_writes = "discard"        (default)"#,
        r#"[debug] disk_writes_to = ""            (default)"#,
        r#"[debug] console_listen = ""            (default)"#,
        r#"[debug] console_commands = []          (default)"#,
        r#"[debug] implicit_svl = ["CLFMF2", "CSFMF2", "CVLFPD", "CVSFPD"] (default)"#,
        r#"[debug] on_fatal = "stop"              (default)"#,
    ]);
}

/// `disk_writes` and `disk_writes_to`: discard by default; keep and new need checkpoints, new
/// its directory (relative to the machine file, absent or empty) and the others none; with no
/// endpoint neither is looked at.  Each refusal names its key.
#[test]
fn the_disk_writes_keys_are_validated_and_each_refusal_names_its_key() {
    let dir = std::env::temp_dir().join(format!("solstice-debug-disk-writes-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cp = "api_listen = \"127.0.0.1:0\"\naccess = \"checkpoint\"\ncheckpoints = \"cp\"";
    assert_eq!(table(cp, &dir).unwrap().unwrap().disk_writes, DiskWrites::Discard, "discard is the default");
    assert_eq!(table(&format!("{cp}\ndisk_writes = \"discard\""), &dir).unwrap().unwrap().disk_writes, DiskWrites::Discard);
    assert_eq!(table(&format!("{cp}\ndisk_writes = \"keep\""), &dir).unwrap().unwrap().disk_writes, DiskWrites::Keep);
    let o = table(&format!("{cp}\ndisk_writes = \"new\"\ndisk_writes_to = \"after\""), &dir).unwrap().unwrap();
    assert_eq!(o.disk_writes, DiskWrites::New(dir.join("after")), "relative to the machine file");
    assert!(o.describe().contains(&format!("written as a new machine directory {}", dir.join("after").display())), "{}", o.describe());
    // the declaration's own refusals
    let why = declared(&format!("{cp}\ndisk_writes = \"fold\"")).unwrap_err();
    assert!(why.contains("[debug] disk_writes = \"fold\": discard, keep or new"), "{why}");
    let why = declared(&format!("{cp}\ndisk_writes = \"new\"")).unwrap_err();
    assert!(why.contains("[debug] disk_writes = \"new\" writes a new machine directory: name it (disk_writes_to)"), "{why}");
    for policy in ["discard", "keep"] {
        let why = declared(&format!("{cp}\ndisk_writes = \"{policy}\"\ndisk_writes_to = \"after\"")).unwrap_err();
        assert!(why.contains(&format!("[debug] disk_writes = \"{policy}\": a directory to write to is for \"new\" only")), "{why}");
    }
    for keys in ["disk_writes = \"keep\"", "disk_writes = \"new\"\ndisk_writes_to = \"after\""] {
        let why = declared(&format!("api_listen = \"127.0.0.1:0\"\n{keys}")).unwrap_err();
        assert!(why.contains("the disk writes kept are the checkpoints' overlays' -- name a checkpoints directory too"), "{why}");
        // no endpoint: no debugger, the keys not looked at
        assert_eq!(table(keys, &dir), Ok(None), "{keys}");
    }
    assert_eq!(table("disk_writes = \"new\"", &dir), Ok(None), "no endpoint: not refused");
    assert!(declared("api_listen = \"127.0.0.1:0\"\ndisk_writes_to = 5").unwrap_err().contains("want text"));
    // what the host's files refuse, at power-on: a directory that is not empty
    std::fs::create_dir_all(dir.join("after")).unwrap();
    let new = format!("{cp}\ndisk_writes = \"new\"\ndisk_writes_to = \"after\"");
    assert!(table(&new, &dir).is_ok(), "an empty directory is written into");
    std::fs::write(dir.join("after/chassis.toml"), "x").unwrap();
    let why = table(&new, &dir).unwrap_err();
    assert!(why.contains(&format!("[debug] disk_writes_to {}: the directory is not empty", dir.join("after").display())), "{why}");
    // written back as spelled
    let c = declared(&format!("{cp}\ndisk_writes = \"new\"\ndisk_writes_to = \"after\"")).unwrap();
    let text = crate::config::emit(&c, None);
    assert!(text.contains("disk_writes = \"new\"") && text.contains("disk_writes_to = \"after\""), "{text}");
    assert_eq!(crate::config::tests::parse(&text).unwrap().debug, c.debug, "read back as written");
    crate::remove_test_dir(&dir);
}

/// The discovery files are their owner's alone and go when withdrawn; a token is 64 random hex
/// digits, kept in the token file named, and read back from it.
#[test]
fn the_discovery_files_are_private_and_the_token_is_random() {
    use discovery::*;
    let dir = std::env::temp_dir().join(format!("solstice-debug-discovery-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let addr: std::net::SocketAddr = "127.0.0.1:4321".parse().unwrap();
    let path = publish(&dir, Endpoint::Gdb, addr).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "127.0.0.1:4321\n");
    publish(&dir, Endpoint::Api, addr).unwrap();
    publish(&dir, Endpoint::Console, addr).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join(CONSOLE_PORT_FILE)).unwrap(), "127.0.0.1:4321\n", "the CISC command line's own file, not gdb.port");
    if let Some(mode) = solstice_host::fs::mode(&std::fs::metadata(&path).unwrap()) {
        assert_eq!(mode, 0o600);
    }
    let (a, b) = (new_token().unwrap(), new_token().unwrap());
    assert!(a.len() == 64 && a.bytes().all(|c| c.is_ascii_hexdigit()) && a != b);
    assert!(token_matches(&a, &a.clone()) && !token_matches(&a, &b) && !token_matches(&a, &a[..63]) && !token_matches(&a, ""));
    let file = dir.join("token");
    let made = load_or_create_token(Some(&file)).unwrap();
    assert_eq!(load_or_create_token(Some(&file)).unwrap(), made, "read back");
    if let Some(mode) = solstice_host::fs::mode(&std::fs::metadata(&file).unwrap()) {
        assert_eq!(mode, 0o600);
    }
    std::fs::write(&file, "short\n").unwrap();
    assert!(load_or_create_token(Some(&file)).unwrap_err().contains("at least 16"));
    std::fs::write(dir.join(TOKEN_FILE), "t").unwrap();
    withdraw(&dir);
    for f in [GDB_PORT_FILE, DEBUG_PORT_FILE, CONSOLE_PORT_FILE, TOKEN_FILE] {
        assert!(!dir.join(f).exists(), "{f}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Each endpoint's file says what speaks on it: only `gdb.port` is the GDB remote protocol; the
/// native API and the CISC machine's command line are solstice's own.
#[test]
fn only_gdb_port_names_a_gdb_endpoint() {
    use discovery::*;
    let kinds: Vec<_> = Endpoint::ALL.iter().map(|e| (e.file(), e.kind())).collect();
    assert_eq!(kinds, [(GDB_PORT_FILE, DebuggerKind::Gdb), (DEBUG_PORT_FILE, DebuggerKind::Internal), (CONSOLE_PORT_FILE, DebuggerKind::Internal)]);
    assert_eq!((DebuggerKind::Gdb.name(), DebuggerKind::Internal.name()), ("gdb", "internal"));
}

/// One controlling client at a time; a client that let go is not attached; between IPLs the
/// controller answers with no machine; once the run ends every command is answered `gone`.
#[test]
fn one_client_controls_and_the_standby_and_the_end_are_answered() {
    let mut dbg = DebugController::new(DebugOptions::loopback());
    let handle = dbg.handle();
    let h = handle.clone();
    let serve = std::thread::spawn(move || {
        for _ in 0..200 {
            dbg.serve_standby();
            std::thread::sleep(Duration::from_millis(2));
        }
        dbg.shutdown();
    });
    let first = h.attach("first", false).unwrap();
    assert_eq!(handle.controller().as_deref(), Some("first"));
    assert_eq!(handle.attach("second", false).err().unwrap().kind, "busy");
    let Reply::Status(st) = first.send(Command::Status).unwrap() else { panic!() };
    assert_eq!((st.state.name(), st.client.as_deref(), st.access), ("running", Some("first"), DebugAccess::Checkpoint));
    assert_eq!(first.send(Command::ReadRegisters(vec![Register::Pc])).unwrap_err().kind, "no-processor");
    assert_eq!(first.send(Command::Step { count: 1 }).unwrap_err().kind, "no-processor");
    // a breakpoint is kept without a machine, and one on a symbol stays pending
    let Reply::Breakpoint(b) = first.send(Command::BreakAdd(BreakpointSpec::at(BreakpointTarget::Symbol("handler".into())))).unwrap() else { panic!() };
    assert!(b.sites.is_empty() && b.pending.as_deref().is_some_and(|p| p.starts_with("handler: ")), "{b:?}");
    assert_eq!(first.send(Command::BreakRemove(b.id + 7)).unwrap_err().kind, "bad-request");
    first.detach().unwrap();
    let second = handle.attach("second", false).unwrap();
    let Reply::Breakpoints(left) = second.send(Command::BreakList).unwrap() else { panic!() };
    assert!(left.is_empty(), "a client's breakpoints go with it");
    drop(second);
    serve.join().unwrap();
    assert!(handle.gone());
    assert_eq!(handle.attach("third", false).err().unwrap().kind, "gone");
    assert_eq!(handle.wait_stop(0, Duration::from_millis(10)), None);
}

/// What a client may do follows `[debug] access`; a refusal names the access it needs.
#[test]
fn the_access_is_the_tables() {
    let with = |access| DebugController::new(DebugOptions { access, ..DebugOptions::loopback() });
    assert!(with(DebugAccess::Read).require(DebugAccess::Read, "read").is_ok());
    let why = with(DebugAccess::Read).require(DebugAccess::Checkpoint, "checkpoint.save").unwrap_err();
    assert_eq!((why.kind, why.message.as_str()), ("refused", "checkpoint.save: the debugger's access is read; it needs [debug] access = \"checkpoint\""));
    assert!(with(DebugAccess::Checkpoint).require(DebugAccess::Checkpoint, "checkpoint.save").is_ok());
    let why = with(DebugAccess::Checkpoint).require(DebugAccess::Write, "registers.write").unwrap_err();
    assert!(why.message.ends_with("it needs [debug] access = \"write\""), "{why}");
    assert!(with(DebugAccess::Write).require(DebugAccess::Write, "registers.write").is_ok());
}

/// A real-address breakpoint stops at whatever is fetched there; a disabled one does not
/// stop; a temporary one goes at its pause; an interrupt during a step ends it.
#[test]
fn real_disabled_and_temporary_breakpoints() {
    let (mut ipl, dir) = harness("kinds", Some(waiting()));
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        let (epoch, _) = handle.wait_stop(0, WAIT).unwrap();
        let c = handle.attach("kinds", true).unwrap();
        let add = |spec| match c.send(Command::BreakAdd(spec)).unwrap() {
            Reply::Breakpoint(b) => b,
            other => panic!("{other:?}"),
        };
        let off = add(BreakpointSpec { enabled: false, ..BreakpointSpec::at(BreakpointTarget::Effective(START + 4)) });
        assert!(off.sites.len() == 1);
        let real = add(BreakpointSpec { temporary: true, ..BreakpointSpec::at(BreakpointTarget::Real(START + 12)) });
        c.send(Command::Continue).unwrap();
        let (epoch, hit) = handle.wait_stop(epoch, WAIT).unwrap();
        assert_eq!((hit.reason.clone(), hit.pc, hit.real, hit.step), (PauseReason::Breakpoint(real.id), START + 12, Some(START + 12), 3));
        let Reply::Breakpoints(left) = c.send(Command::BreakList).unwrap() else { panic!() };
        assert_eq!(left.iter().map(|b| b.id).collect::<Vec<_>>(), [off.id], "the temporary one went");
        let Reply::Breakpoint(on) = c.send(Command::BreakEnable { id: off.id, enabled: true }).unwrap() else { panic!() };
        assert!(on.spec.enabled);
        c.send(Command::Continue).unwrap();
        let (epoch, hit) = handle.wait_stop(epoch, WAIT).unwrap();
        assert_eq!((hit.pc, hit.step), (START + 4, 6));
        c.send(Command::BreakRemove(off.id)).unwrap();
        c.send(Command::SetStopRegisters(vec![Register::Gpr(3), Register::Gpr(5)])).unwrap();
        // a long step, interrupted
        let rx = c.post(Command::Step { count: 1 << 40 }).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        c.interrupt();
        let rec = stopped(rx.recv().unwrap());
        assert_eq!(rec.reason, PauseReason::Interrupt);
        assert_eq!(rec.registers.iter().map(|(r, _)| r.to_string()).collect::<Vec<_>>(), ["r3", "r5"]);
        assert!(handle.epoch() > epoch);
        c.send(Command::Detach).unwrap();
    });
    assert_eq!(ipl.run(Ea(START), Step(2_000_000)), crate::system::End::Stopped);
    client.join().unwrap();
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// Power applied with the native endpoint keeps a fresh token in the session, its owner's
/// alone, and the clients' handle knows it; the run's end withdraws it.
#[test]
fn the_session_keeps_the_runs_token_privately() {
    let (ipl, dir) = harness("token", Some(DebugOptions { access: DebugAccess::Read, ..DebugOptions::loopback() }));
    let session = crate::session::current(&dir).unwrap();
    let file = session.join(discovery::TOKEN_FILE);
    let token = std::fs::read_to_string(&file).unwrap().trim().to_string();
    if let Some(mode) = solstice_host::fs::mode(&std::fs::metadata(&file).unwrap()) {
        assert_eq!(mode, 0o600);
    }
    assert_eq!(discovery::token_of(&dir).unwrap(), token);
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    assert!(handle.token_matches(&token) && !handle.token_matches("0123456789abcdef0123"));
    assert_eq!(handle.access(), DebugAccess::Read);
    let Ipl { machine, system } = ipl;
    drop(machine);
    let chassis = system.chassis;
    chassis.debug.as_mut().unwrap().shutdown();
    assert!(!file.exists() && handle.gone());
    let _ = std::fs::remove_dir_all(dir);
}

/// A snapshot keeps the machine's state without the debugger's sites, and the breakpoint is
/// armed again after it.
#[test]
fn a_saved_state_carries_no_breakpoint() {
    let (mut ipl, dir) = harness("saved", Some(DebugOptions::loopback()));
    let without = ipl.saved_state_file().unwrap().len();
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    {
        let mut sites = controller::Sites { m: Some(&mut ipl.machine), observers: ipl.system.observers.as_deref_mut(), env: None };
        dbg.breakpoints.add(BreakpointSpec::at(BreakpointTarget::Effective(0x8_0000)), &mut sites);
    }
    ipl.system.chassis.debug = Some(dbg);
    assert!(ipl.machine.ea_site_hits(0x8_0000).is_some());
    assert!(ipl.state_file().unwrap().len() > without, "the processor's state holds the site");
    assert_eq!(ipl.saved_state_file().unwrap().len(), without);
    assert!(ipl.machine.ea_site_hits(0x8_0000).is_some(), "armed again");
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// A step over an instruction that traps takes the interrupt in its place: the step is counted
/// and the PC is the vector; the handler steps back.  A client attaching with a pause pauses a
/// running machine.
#[test]
fn a_step_into_a_trap_lands_on_its_vector() {
    // r3 += 1; an illegal word; r5 += 1; back.  The program interrupt's handler (0x700) skips
    // the word: SRR0 += 4 through r6, and returns.
    const PROGRAM: [u32; 4] = [0x3863_0001, 0x0000_0000, 0x38A5_0001, 0x4BFF_FFF4];
    const HANDLER: [u32; 4] = [0x7CDA_02A6, 0x38C6_0004, 0x7CDA_03A6, 0x4C00_0024];
    let (mut ipl, dir) = harness_with("trap", Some(DebugOptions::loopback()), &[(START, &PROGRAM), (0x700, &HANDLER)]);
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        let c = handle.attach("trap", true).unwrap();
        let at = handle.last_stop().unwrap();
        assert_eq!(at.reason, PauseReason::Attached);
        let Reply::Breakpoint(_) = c.send(Command::BreakAdd(BreakpointSpec { temporary: true, ..BreakpointSpec::at(BreakpointTarget::Effective(START + 4)) })).unwrap() else { panic!() };
        let epoch = handle.epoch();
        c.send(Command::Continue).unwrap();
        let (_, bp) = handle.wait_stop(epoch, WAIT).unwrap();
        assert_eq!((bp.reason.name(), bp.pc), ("breakpoint", START + 4));
        let into = stopped(c.send(Command::Step { count: 1 }));
        assert_eq!((into.reason.clone(), into.pc, into.step), (PauseReason::SingleStep, solstice_machine_ppcas::vector::entry(0x700), bp.step + 1), "the trap's entry is the step");
        let back = stopped(c.send(Command::Step { count: 4 }));
        assert_eq!((back.pc, back.step), (START + 8, into.step + 4));
        c.detach().unwrap();
    });
    assert_eq!(ipl.run(Ea(START), Step(1_000_000)), crate::system::End::Stopped);
    client.join().unwrap();
    let trace = std::fs::read_to_string(crate::session::current(&dir).unwrap().join("trace.log")).unwrap();
    assert!(trace.contains("PROGRAM INTERRUPT: illegal at pc 0x0000000000001004"));
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// `[debug] on_fatal = "debugger"`: the guest's `attn` (it terminates the machine) does not end
/// the run at once.  The debugger holds the machine where it stopped -- a `fault` pause, the PC at
/// the `attn`, the registers as the guest left them, a step refused -- until the client lets it
/// go; the run then ends as it would have, the `attn`'s stop its record.
#[test]
fn a_fatal_stop_is_held_for_a_postmortem() {
    // r3 += 1; r3 += 1; attn
    const PROGRAM: [u32; 3] = [0x3863_0001, 0x3863_0001, solstice_machine_ppcas::cpu::cpu::ATTN];
    let (mut ipl, dir) = harness_with("postmortem", Some(DebugOptions::loopback()), &[(START, &PROGRAM)]);
    ipl.system.chassis.config.debug.on_fatal = "debugger".to_string();
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    // The pause count before the machine runs: read in the client, it could already count the
    // fatal stop, and the client would wait for a later one while the machine stood held.
    let epoch = handle.epoch();
    let client = std::thread::spawn(move || {
        let (_, at) = handle.wait_stop(epoch, WAIT).expect("the fatal stop is held");
        assert_eq!(at.reason.name(), "fault", "{:?}", at.reason);
        assert_eq!(at.pc, START + 8, "the machine stands at the attn");
        let c = handle.attach("postmortem", false).unwrap();
        assert_eq!(registers(&c, &[Register::Gpr(3)]), [2], "the guest's registers as it left them");
        // a step would run the machine past its fatal stop: refused, the machine where it stood
        assert_eq!(c.send(Command::Step { count: 1 }).unwrap_err().kind, "held");
        assert_eq!(registers(&c, &[Register::Pc]), [START + 8], "the step did not run");
        c.detach().unwrap();
    });
    assert_eq!(ipl.run(Ea(START), Step(1_000_000)), crate::system::End::Stopped);
    client.join().unwrap();
    assert!(ipl.system.stopped_by().unwrap().starts_with("GUEST TERMINATED THE MACHINE (attn)"), "{:?}", ipl.system.stopped_by());
    assert_eq!(ipl.system.stop_class_now(), crate::stops::Class::Guest, "the run's record is the attn's");
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// Which stops a postmortem holds: an emulator fault, a hang and the guest's termination; not
/// the budget, the operator's stops, the guest's power-off or the environment's halt request.
#[test]
fn the_fatal_stops_are_the_faults_hangs_and_the_guests_termination() {
    use crate::stops::Class;
    assert!(super::service::fatal_stop(Class::Emulator, "UNSERVICED dsi at pc 0x40"));
    assert!(super::service::fatal_stop(Class::Hang, "NO PROGRESS"));
    assert!(super::service::fatal_stop(Class::Guest, "GUEST TERMINATED THE MACHINE (attn) at EA 0x40"));
    assert!(super::service::fatal_stop(Class::Guest, "GUEST INTERRUPT machine_check (no delivery vector for it)"));
    assert!(!super::service::fatal_stop(Class::Guest, "GUEST POWERED OFF THE MACHINE (the power-off call)"));
    assert!(!super::service::fatal_stop(Class::Guest, "GUEST HALTED THE MACHINE (00000001, the halt request) at EA 0x40"), "the environment's halt request is a program's own end");
    assert!(!super::service::fatal_stop(Class::Cap, "the budget"));
    assert!(!super::service::fatal_stop(Class::Operator, "OPERATOR: stop signal"));
}

/// The control port's `status` says `paused`, with the reason, the step and the PC, while the
/// debugger holds the machine, and the machine's own state again once it runs.
#[test]
fn the_control_port_status_says_paused_while_the_debugger_holds_the_machine() {
    use crate::control::{ask_once, Ask};
    let (mut ipl, dir) = harness("control-status", None);
    let session = crate::session::current(&dir).unwrap();
    let port = crate::feed::PanelPort::open(Some((&crate::config::Listen::default(), &session.join(crate::feed::PORT_FILE))), &dir, &mut |_| {});
    ipl.system.chassis.panel.port = Some(port);
    ipl.system.chassis.start_debug(waiting()).unwrap();
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let machine = dir.clone();
    let client = std::thread::spawn(move || {
        let status = || {
            let r = ask_once(&machine, &Ask::Status, Duration::from_secs(5)).unwrap();
            r.body.get("status").cloned().unwrap()
        };
        let text = |v: &solstice_formats::json::Value, path: &[&str]| path.iter().try_fold(v.clone(), |v, k| v.get(k).cloned()).map(|v| v.as_str().map_or(v.dump(), str::to_string));
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let held = status();
        assert_eq!(text(&held, &["state"]).as_deref(), Some("paused"), "{held:?}");
        assert_eq!(text(&held, &["debug", "reason"]).as_deref(), Some("attached"));
        assert_eq!((text(&held, &["debug", "pc"]).as_deref(), text(&held, &["debug", "step"]).as_deref()), (Some("1000"), Some("0")));
        let c = handle.attach("test", true).unwrap();
        let bp = c.send(Command::BreakAdd(BreakpointSpec::at(BreakpointTarget::Effective(START + 8)))).unwrap();
        let Reply::Breakpoint(bp) = bp else { panic!("{bp:?}") };
        let epoch = handle.epoch();
        c.send(Command::Continue).unwrap();
        handle.wait_stop(epoch, WAIT).expect("the breakpoint");
        let hit = status();
        assert_eq!((text(&hit, &["state"]).as_deref(), text(&hit, &["debug", "reason"]).as_deref()), (Some("paused"), Some("breakpoint")), "{hit:?}");
        assert_eq!((text(&hit, &["debug", "client"]).as_deref(), text(&hit, &["debug", "access"]).as_deref()), (Some("test"), Some("checkpoint")));
        c.send(Command::BreakRemove(bp.id)).unwrap();
        c.send(Command::Continue).unwrap();
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            let on = status();
            if text(&on, &["debug", "state"]).as_deref() == Some("running") {
                assert_ne!(text(&on, &["state"]).as_deref(), Some("paused"), "{on:?}");
                assert_eq!(text(&on, &["debug", "reason"]), None);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the machine runs again: {on:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        c.detach().unwrap();
    });
    assert_eq!(ipl.run(Ea(START), Step(20_000_000)), crate::system::End::Stopped);
    client.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a boot is asked, as the program's extension sees it, before anything runs: the
/// debugger the boot found in `args`' machine, or the boot's refusal (`Err` with the exit
/// status).
fn asked_debug(args: &[&str]) -> Result<Option<DebugOptions>, i32> {
    struct Seen(Option<Option<DebugOptions>>);
    impl crate::cli::Extension for Seen {
        #[allow(clippy::type_complexity)]
        fn observers(
            &mut self, req: &crate::boot::BootRequest,
        ) -> Result<(Vec<Box<dyn solstice_observe::Observer>>, Vec<Box<dyn solstice_observe::ContextNamer>>), String> {
            self.0 = Some(req.debug.clone());
            Err("the request is read; nothing runs".to_string())
        }
    }
    let mut seen = Seen(None);
    let code = crate::cli::main(args.iter().map(|s| s.to_string()).collect(), &mut seen);
    seen.0.ok_or(code)
}

/// A boot's debugger is its machine file's `[debug]` table, paths relative to the file; a table
/// the host's files refuse refuses the boot before anything runs.  A snapshot carries the
/// table: the machine `init --from` makes declares it, and `boot --resume` serves it.
#[test]
fn the_boot_serves_the_table_and_a_resumed_machine_carries_it() {
    let (mut ipl, dir) = harness("follows", None);
    let shown = dir.display().to_string();
    let chassis = dir.join(crate::assets::CHASSIS_FILE);
    let plain = std::fs::read_to_string(&chassis).unwrap();
    let boot = ["solstice", "boot", shown.as_str(), "--ipl", "A", "--keyswitch", "M", "--no-panel"];
    assert_eq!(asked_debug(&boot), Ok(None), "no table, no debugger");
    let table = "\n[debug]\napi_listen = \"127.0.0.1:0\"\naccess = \"write\"\ncheckpoints = \"cp\"\n";
    std::fs::write(&chassis, format!("{plain}{table}")).unwrap();
    let o = asked_debug(&boot).unwrap().expect("the table's debugger");
    assert_eq!((o.api_listen.map(|a| a.to_string()), o.access), (Some("127.0.0.1:0".to_string()), DebugAccess::Write));
    assert_eq!(o.checkpoint_dir.as_deref(), Some(dir.join("cp").as_path()));
    for cmd in ["plugin", "pluginpanel"] {
        let args = ["solstice", cmd, shown.as_str(), "--no-panel"];
        assert_eq!(asked_debug(&args).unwrap().map(|o| o.access), Some(DebugAccess::Write), "{cmd}");
    }
    std::fs::write(dir.join("cp"), "x").unwrap();
    assert_eq!(asked_debug(&boot), Err(2), "a file where the checkpoints go refuses the boot");
    std::fs::remove_file(dir.join("cp")).unwrap();
    std::fs::write(&chassis, format!("{plain}\n[debug]\ngdb_listen = \"0.0.0.0:0\"\n")).unwrap();
    assert_eq!(asked_debug(&boot), Err(2), "a remote endpoint without allow_remote refuses the boot");
    // the snapshot carries the table into the machine init --from makes, and --resume serves it
    std::fs::write(&chassis, format!("{plain}{table}")).unwrap();
    ipl.take(crate::snapshot::Request { kind: crate::snapshot::Kind::Snapshot, reason: String::new(), stop: false, answer: None });
    let snaps = crate::assets::storage(&dir).join(crate::snapshot::SNAPSHOTS);
    let package = std::fs::read_dir(snaps).unwrap().next().expect("a snapshot package").unwrap().path();
    drop(ipl);
    // the harness's bare machine has no disk unit on its bus: the manifest is given the
    // machine's DASD image as a booted machine's names it
    let want = |n: &str| matches!(n, "manifest.json" | "machine.state") || n.starts_with("config/");
    let mut members = crate::snapshot::read_package(&package, &want).unwrap();
    let c = crate::assets::load_chassis(&shown).unwrap();
    let image = crate::assets::dasd_image_paths(&c, &dir).units[0].clone();
    let disk = crate::snapshot::DiskRef::of(&image.unit, &image.image).unwrap();
    let mut disk_json = solstice_formats::json::Object::new();
    disk_json.set("unit", disk.unit.as_str()).set("image", disk.image.as_str()).set("size", disk.size as i64).set("inode", disk.inode as i64);
    disk_json.set("device", disk.device as i64).set("mtime_ns", disk.mtime_ns).set("generation", disk.generation as i64);
    for (name, data) in members.iter_mut().filter(|(n, _)| n == "manifest.json") {
        let mut m = solstice_formats::json::parse(&String::from_utf8(data.take().unwrap()).unwrap()).unwrap();
        let solstice_formats::json::Value::Object(o) = &mut m else { panic!("{name}") };
        o.set("disks", solstice_formats::json::Value::Array(vec![disk_json.clone().into()]));
        *data = Some(m.dump().into_bytes());
    }
    let members: Vec<(String, crate::snapshot::Member)> = members.into_iter().filter_map(|(n, d)| Some((n, crate::snapshot::Member::Bytes(d?)))).collect();
    let (package, _) = crate::snapshot::write_package(&dir.join("with-disk"), &members, false).unwrap();
    let resumed = std::env::temp_dir().join(format!("solstice-debug-follows-resumed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&resumed);
    let r = resumed.display().to_string();
    crate::snapshot::init_from(&r, &package.display().to_string(), false).unwrap();
    let c = crate::config::load(&resumed.join(crate::assets::CHASSIS_FILE).display().to_string()).unwrap();
    assert_eq!((c.debug.api_listen.as_str(), c.debug.access, c.debug.checkpoints.as_str()), ("127.0.0.1:0", DebugAccess::Write, "cp"));
    let o = asked_debug(&["solstice", "boot", r.as_str(), "--resume", "--no-panel"]).unwrap().expect("the resumed run's debugger");
    assert_eq!(o.access, DebugAccess::Write);
    assert_eq!(o.checkpoint_dir.as_deref(), Some(resumed.join("cp").as_path()), "relative to the new machine file");
    let _ = std::fs::remove_dir_all(&resumed);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_cisc_debuggers_keys_write_back_and_read_back() {
    let c = declared("console_listen = \"127.0.0.1:9240\"\nconsole_commands = [\"bx *\", \"b 800000070E46 log\"]").unwrap();
    assert_eq!(c.debug.console_commands, ["bx *", "b 800000070E46 log"]);
    let text = crate::config::emit(&c, None);
    let tail = &text[text.find("\n[debug]").unwrap()..];
    assert!(tail.contains("console_listen = \"127.0.0.1:9240\""), "{tail}");
    assert!(tail.contains("console_commands = [\"bx *\", \"b 800000070E46 log\"]"), "{tail}");
    assert_eq!(crate::config::tests::parse(&text).unwrap().debug, c.debug, "read back as written");
    assert_eq!(options::off_line(&c), None, "an endpoint, no line");
}

/// `implicit_svl` names the IMPI processor's delegated forms by mnemonic: the float-to-packed
/// conversions and the MF2 power by default, [] none; read and written back on a CISC
/// chassis; an unknown name and a PowerPC AS chassis are refused.
#[test]
fn the_implicit_svl_key_names_delegated_forms() {
    use solstice_cpu_impi::system::Delegated;
    let cisc = |keys: &str| {
        let base = crate::config::emit(&crate::config::a02_chassis(), None);
        crate::config::tests::parse(&format!("{base}\n[debug]\n{keys}\n")).map_err(|e| e.0)
    };
    assert_eq!(cisc("").unwrap().debug.implicit_svl, [Delegated::Clfmf2, Delegated::Csfmf2, Delegated::Cvlfpd, Delegated::Cvsfpd], "the default");
    assert_eq!(cisc("implicit_svl = []").unwrap().debug.implicit_svl, [], "every form computed");
    let c = cisc(r#"implicit_svl = ["CVPDLF", "CVSFPD"]"#).unwrap();
    assert_eq!(c.debug.implicit_svl, [Delegated::Cvpdlf, Delegated::Cvsfpd]);
    let text = crate::config::emit(&c, None);
    assert!(text.contains(r#"implicit_svl = ["CVPDLF", "CVSFPD"]"#), "{text}");
    assert_eq!(crate::config::tests::parse(&text).unwrap().debug, c.debug, "read back as written");
    assert_eq!(cisc(r#"implicit_svl = ["CVSLF"]"#).unwrap_err(), r#"[debug] implicit_svl: "CVSLF": want one of CLFMF2, CSFMF2, CVLFPD, CVPDLF, CVPDSF, CVSFPD"#);
    assert!(cisc("implicit_svl = \"CVPDLF\"").unwrap_err().contains("implicit_svl = 'CVPDLF': want an array of text"));
    let why = declared(r#"implicit_svl = ["CVPDLF"]"#).unwrap_err();
    assert!(why.contains("[debug] implicit_svl: the IMPI processor's"), "{why}");
}

/// The run's end is posted before the frontends shut down: a frontend shut down finds the run
/// ended, as a GDB connection waiting on a `c` must to answer `W00`.
#[test]
fn the_frontends_shut_down_with_the_run_ended() {
    struct Sees(DebugHandle, std::sync::Arc<std::sync::Mutex<Option<bool>>>);
    impl Frontend for Sees {
        fn name(&self) -> &str {
            "sees"
        }
        fn shutdown(&mut self) {
            *self.1.lock().unwrap() = Some(self.0.gone());
        }
    }
    let mut dbg = DebugController::new(DebugOptions::loopback());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    dbg.frontends.push(Box::new(Sees(dbg.handle(), seen.clone())));
    dbg.shutdown();
    assert_eq!(*seen.lock().unwrap(), Some(true), "the run ended when the frontend shut down");
}
