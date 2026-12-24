//! The server driven over its socket, as GDB drives it, against the debugger's test harness: a
//! loop of constructed instructions at 0x1000 in a bare 1 MB machine (`debug::tests`).

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use super::packet::{frame, to_hex, Decoder, Event};
use super::target;
use crate::debug::tests::{harness, START, WAIT};
use crate::debug::{discovery, DebugAccess, DebugOptions};
use crate::run::{Ea, Step};

/// A GDB as the tests drive it.
struct Gdb {
    s: TcpStream,
    d: Decoder,
    seen: VecDeque<Event>,
    ack: bool,
}

impl Gdb {
    fn connect(addr: SocketAddr) -> Gdb {
        let s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(WAIT)).unwrap();
        Gdb { s, d: Decoder::default(), seen: VecDeque::new(), ack: true }
    }

    fn event(&mut self) -> Event {
        loop {
            if let Some(e) = self.seen.pop_front() {
                return e;
            }
            let mut buf = [0u8; 4096];
            let n = self.s.read(&mut buf).expect("the server answers");
            assert!(n > 0, "the server closed the connection");
            self.seen.extend(self.d.feed(&buf[..n]));
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        self.s.write_all(bytes).unwrap();
    }

    /// Send a packet; in acknowledgement mode its `+` is awaited.
    fn send(&mut self, p: &str) {
        let wire = frame(p.as_bytes());
        self.write(&wire);
        if self.ack {
            assert_eq!(self.event(), Event::Ack, "{p}");
        }
    }

    /// The next packet, with the console output (`O`) before it.
    fn recv_with_console(&mut self) -> (String, String) {
        let mut console = String::new();
        loop {
            match self.event() {
                Event::Packet(p) => {
                    if self.ack {
                        self.write(b"+");
                    }
                    let text = String::from_utf8(p).unwrap();
                    match text.strip_prefix('O').filter(|h| !h.is_empty() && h.len() % 2 == 0 && h.bytes().all(|b| b.is_ascii_hexdigit())) {
                        Some(hex) => console.push_str(&String::from_utf8(super::packet::from_hex(hex.as_bytes()).unwrap()).unwrap()),
                        None => return (console, text),
                    }
                }
                Event::Ack => {}
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    fn recv(&mut self) -> String {
        self.recv_with_console().1
    }

    fn ask(&mut self, p: &str) -> String {
        self.send(p);
        self.recv()
    }

    fn monitor(&mut self, line: &str) -> String {
        self.send(&format!("qRcmd,{}", to_hex(line.as_bytes())));
        let (out, end) = self.recv_with_console();
        assert_eq!(end, "OK", "monitor {line}");
        out
    }

    fn reg(&mut self, n: usize) -> u64 {
        let r = self.ask(&format!("p{n:x}"));
        target::decode(r.as_bytes(), target::register(n).unwrap().bits).unwrap_or_else(|| panic!("p{n:x}: {r}"))
    }

    /// The step of the pause, from the monitor's stop record.
    fn step(&mut self) -> u64 {
        let json = self.monitor("stop");
        let v = solstice_formats::json::parse(json.trim()).unwrap();
        v.get("step").and_then(|s| s.as_f64()).unwrap() as u64
    }
}

fn gdb_options(access: DebugAccess) -> DebugOptions {
    DebugOptions { gdb_listen: Some("127.0.0.1:0".parse().unwrap()), api_listen: None, wait_for_client: true, access, ..DebugOptions::loopback() }
}

fn pc_reply(sig: u8, extra: &str, pc: u64) -> String {
    format!("T{sig:02x}{extra}thread:1;40:{pc:016x};")
}

/// GDB attaches to the waiting machine, reads its registers and the target description,
/// sets a breakpoint that stops before its instruction, continues without stopping there
/// again, steps exactly one instruction, reads memory up to an unmapped page, is refused the
/// writes, interrupts the running machine, detaches and stops the run; a second client is told
/// the machine is busy; malformed and fragmented packets are answered as the protocol says.
#[test]
fn gdb_drives_the_machine_over_the_remote_protocol() {
    let (mut ipl, dir) = harness("gdb", None);
    // the control port, by which the client ends the run
    let session = crate::session::current(&dir).unwrap();
    let port = crate::feed::PanelPort::open(Some((&crate::config::Listen::default(), &session.join(crate::feed::PORT_FILE))), &dir, &mut |_| {});
    ipl.system.chassis.panel.port = Some(port);
    ipl.system.chassis.start_debug(gdb_options(DebugAccess::Checkpoint)).unwrap();
    let addr = discovery::endpoint_of(&dir, discovery::Endpoint::Gdb).unwrap();
    assert!(addr.ip().is_loopback() && addr.port() != 0);
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let machine = dir.clone();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let mut g = Gdb::connect(addr);
        // a packet in fragments, a bad checksum (`-`), noise, then the handshake
        g.write(b"$qSupported:multipro");
        std::thread::sleep(Duration::from_millis(30));
        g.write(b"cess+;swbreak+;xmlRegisters=i386#");
        let sum = super::packet::checksum(b"qSupported:multiprocess+;swbreak+;xmlRegisters=i386");
        g.write(format!("{sum:02x}").as_bytes());
        assert_eq!(g.event(), Event::Ack);
        let supported = g.recv();
        for f in ["PacketSize=4000", "qXfer:features:read+", "QStartNoAckMode+", "vContSupported+", "swbreak+"] {
            assert!(supported.split(';').any(|s| s == f), "{f} in {supported}");
        }
        g.write(b"$g#00");
        assert_eq!(g.event(), Event::Nak, "a bad checksum");
        g.write(b"\r\njunk");
        assert_eq!(g.ask("vMustReplyEmpty"), "");
        assert_eq!(g.ask("qAttached"), "1");
        assert_eq!(g.ask("qC"), "QC1");
        assert_eq!((g.ask("qfThreadInfo"), g.ask("qsThreadInfo")), ("m1".to_string(), "l".to_string()));
        assert_eq!(g.ask("Hg0"), "OK");
        assert_eq!(g.ask("vCont?"), "vCont;c;C;s;S");
        // the description, read in pieces
        let mut xml = String::new();
        loop {
            let r = g.ask(&format!("qXfer:features:read:target.xml:{:x},100", xml.len()));
            xml.push_str(&r[1..]);
            if r.starts_with('l') {
                break;
            }
            assert!(r.starts_with('m'), "{r}");
        }
        assert_eq!(xml, target::target_xml());
        assert!(g.ask("qXfer:features:read:other.xml:0,100").starts_with('E'));
        // where it waits: the loop's first instruction
        assert_eq!(g.ask("?"), pc_reply(5, "", START));
        let all = g.ask("g");
        assert_eq!(all.len(), target::layout().iter().map(|r| r.bits as usize / 4).sum::<usize>());
        assert_eq!(&all[64 * 16..65 * 16], format!("{START:016x}"), "pc after r0-r31 and f0-f31");
        assert_eq!(g.reg(target::PC), START);
        assert_eq!(g.ask("p47"), "E00", "no register 0x47");
        // the instructions, as x/2i reads them
        assert_eq!(g.ask(&format!("m{START:x},8")), "3863000138840002");
        // a breakpoint stops before its instruction; continuing runs it, stopping next time round
        assert_eq!(g.ask(&format!("Z0,{:x},4", START + 8)), "OK");
        assert_eq!(g.ask(&format!("Z0,{:x},4", START + 8)), "OK", "inserted again: the same");
        assert_eq!(g.ask("vCont;c:1"), pc_reply(5, "swbreak:;", START + 8));
        assert_eq!((g.reg(3), g.reg(4), g.reg(5)), (1, 2, 0), "the add has not executed");
        let at = g.step();
        assert_eq!(g.ask("c"), pc_reply(5, "swbreak:;", START + 8));
        assert_eq!((g.reg(3), g.reg(5), g.step()), (2, 3, at + 5), "one time round, not at once");
        // stepi: one instruction
        assert_eq!(g.ask(&format!("z0,{:x},4", START + 8)), "OK");
        assert_eq!(g.ask("vCont;s:1"), pc_reply(5, "", START + 12));
        assert_eq!((g.reg(5), g.step()), (6, at + 6));
        assert_eq!(g.ask("s"), pc_reply(5, "", START + 16));
        assert_eq!(g.ask("s"), pc_reply(5, "", START), "the branch taken");
        assert_eq!(g.step(), at + 8);
        // reads up to the end of storage: the part before the page that does not translate
        assert_eq!(g.ask("mffffe,4"), "0000");
        assert_eq!(g.ask("m100000,4"), "E0e");
        assert_eq!(g.ask("m100000,0"), "");
        // writes need write access: refused before anything is parsed or written
        for w in ["M1000,4:60000000", "X1000,0:", "P3=0000000000000007", &format!("G{}", "0".repeat(all.len()))] {
            let r = g.ask(w);
            assert!(r.starts_with("E.") && r.contains("refused") && r.contains("[debug] access = \"write\""), "{w}: {r}");
        }
        assert_eq!(g.ask(&format!("m{START:x},4")), "38630001", "unchanged");
        // an unknown type is not supported
        assert_eq!(g.ask("Z9,2000,4"), "");
        // the monitor
        assert!(g.monitor("help").contains("break-object OBJECT+OFFSET"));
        assert_eq!(g.monitor("reg r4"), "r4 = 0x0000000000000004\n");
        assert_eq!(g.monitor("reg srr0"), "spr26 (srr0) = 0x0000000000000000\n");
        assert!(g.monitor("reg 287").starts_with("spr287 (pvr) = "));
        assert!(g.monitor("reg bogus").contains("no register"));
        assert_eq!(g.monitor("translate 0x1004"), "ea 0x0000000000001004: real 0x1004 (the page-table walk: real 0x1004)\n");
        assert_eq!(g.monitor("xreal 0x1000 8"), "0000000000001000:  38630001  38840002\n");
        assert!(g.monitor("xreal 0x1000 0").contains("bad-request"));
        let pending = g.monitor("break-object PROGRAM+0x48");
        assert!(pending.starts_with("breakpoint #") && pending.contains("at PROGRAM+0x48: pending: "), "{pending}");
        let real = g.monitor(&format!("break-real {:x}", START + 4));
        assert!(real.contains(&format!("real {:#x}", START + 4)), "{real}");
        assert_eq!(g.ask("c"), pc_reply(5, "swbreak:;", START + 4));
        let listed = g.monitor("breaks");
        assert_eq!(listed.lines().count(), 2, "{listed}");
        let id: String = real["breakpoint #".len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
        assert_eq!(g.monitor(&format!("delete {id}")), format!("breakpoint #{id} removed\n"));
        assert!(g.monitor("writereal 2000 00000000 00000001").contains("refused"));
        assert!(g.monitor("checkpoint save a").contains("refused: checkpoint.save: checkpoints need [debug] checkpoints = \"DIR\""));
        assert!(g.monitor("object-at 1000").contains("\"frame\": \"1000\""));
        // the screen family: the trace on (no bus here, no write), a row's history, off
        assert!(g.monitor("provenance 1000").contains("not tracked"), "the memory part is the watch family's");
        let on = g.monitor("screen-trace on rows=9 station=0.0");
        assert!(on.starts_with("screen-trace on: on (writes 0, recorded 0"), "{on}");
        assert!(g.monitor("screen-trace on rows=0").contains("a range is"));
        assert!(g.monitor("screen-trace on colour=red").contains("not a filter"));
        assert!(g.monitor("screen-trace on command=frob").contains("a 5250 command byte or name"));
        let row = g.monitor("provenance display 9 0.0");
        assert!(row.starts_with("row 9 of station 0.0") && row.contains("no traced write"), "{row}");
        assert!(g.monitor("provenance display 0").starts_with("usage: monitor provenance display"));
        assert!(g.monitor("provenance display 5 9.9").starts_with("usage:"));
        assert!(g.monitor("screen-trace show 7").contains("no record 7 is kept"));
        assert!(g.monitor("screen-trace status").starts_with("screen-trace: on"));
        assert!(g.monitor("screen-trace off").starts_with("screen-trace off: off"));
        assert!(g.monitor("screen-trace sideways").starts_with("usage: monitor screen-trace"));
        assert!(g.monitor("frobnicate").contains("not a monitor command"));
        // a second client while this one controls the machine
        let mut other = Gdb::connect(addr);
        let busy = other.ask("qSupported");
        assert!(busy.starts_with("E.busy: "), "{busy}");
        assert_eq!(other.ask("D"), "OK");
        // no acknowledgements from here
        assert_eq!(g.ask("QStartNoAckMode"), "OK");
        g.ack = false;
        g.write(&frame(b"qC"));
        assert_eq!(g.event(), Event::Packet(b"QC1".to_vec()), "no `+` before it");
        // The interrupt pauses the running machine: the continue is awaited -- the machine
        // observably running, as it does until the client stops the run -- then the interrupt.
        let running = std::time::Instant::now();
        g.write(&frame(b"c"));
        while handle.state() != crate::debug::DebugState::Running {
            assert!(running.elapsed() < WAIT, "the machine runs after the continue");
            std::thread::yield_now();
        }
        g.write(&[0x03]);
        let r = g.recv();
        assert!(r.starts_with("T02thread:1;40:"), "{r}");
        // detaching lets the machine run on, until the run is stopped
        assert_eq!(g.ask("D"), "OK");
        crate::control::ask_once(&machine, &crate::control::Ask::Stop, WAIT).unwrap();
    });
    assert_eq!(ipl.run(Ea(START), Step(1 << 62)), crate::system::End::Stopped, "stopped by the client, not a cap");
    // The run has ended, so no pause can be reported again: the server is shut down before the
    // client is awaited, and a client still waiting for one is told the run ended (W00) rather
    // than waiting out its own deadline with nothing left to answer it.
    ipl.system.chassis.debug.as_mut().unwrap().shutdown();
    client.join().unwrap();
    let trace = std::fs::read_to_string(crate::session::current(&dir).unwrap().join("trace.log")).unwrap();
    for line in ["DEBUG| gdb endpoint 127.0.0.1:", "DEBUG| attach: gdb, pausing", "(breakpoint #", "(interrupt)", "DEBUG| detach: gdb"] {
        assert!(trace.contains(line), "the trace says {line:?}");
    }
    let session = crate::session::current(&dir).unwrap();
    drop(ipl);
    assert!(!session.join(discovery::GDB_PORT_FILE).exists(), "withdrawn at the run's end");
    let _ = std::fs::remove_dir_all(dir);
}

/// With write access the writes reach the mutation family: `G` writes only what changes, `M`
/// is all or nothing over its pages, `P` one register, `monitor writereal` a guarded real
/// write; the run's end is `W00`.
#[test]
fn the_runs_end_is_an_exit_and_writes_go_to_the_mutation_family() {
    let (mut ipl, dir) = harness("gdb-end", Some(gdb_options(DebugAccess::Write)));
    let addr = discovery::endpoint_of(&dir, discovery::Endpoint::Gdb).unwrap();
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let mut g = Gdb::connect(addr);
        assert_eq!(g.ask("QEnableErrorStrings"), "OK");
        assert_eq!(g.ask("?"), pc_reply(5, "", START));
        let text_of = |r: &str| String::from_utf8(super::packet::from_hex(r.split_once(';').unwrap().1.as_bytes()).unwrap()).unwrap();
        // a G that changes nothing writes nothing (no taint)
        let all = g.ask("g");
        assert_eq!(g.ask(&format!("G{all}")), "OK");
        assert!(g.monitor("status").contains("\"tainted\": null"));
        // a write across the end of main store: refused whole, its first page untouched
        let r = g.ask("Mffffe,4:aabbccdd");
        assert!(r.starts_with("E0e;") && text_of(&r).contains("nothing written"), "{r}");
        assert_eq!(g.ask("mfffe,2"), "0000");
        assert_eq!(g.ask("Mfffe,2:aabb"), "OK");
        assert_eq!(g.ask("mfffe,2"), "aabb");
        // P: one register
        assert_eq!(g.ask("P3=0000000000000064"), "OK");
        assert_eq!(g.reg(3), 0x64);
        // the guarded real write
        assert!(g.monitor("writereal 3000 01 02").contains("mismatch: real 0x3000 [real]: expected 01, found 00; nothing written"));
        assert!(g.monitor("writereal 3000 0000 0102").contains("writereal 0x3000: 0000 -> 0102 (the run is DEBUG-TAINTED)"));
        assert!(g.monitor("writereal 3000").starts_with("usage: monitor writereal"));
        assert!(g.monitor("status").contains("\"tainted\": \"memory.write ea 0xfffe"));
        assert_eq!(g.ask("M1000,4:6000"), format!("E16;{}", to_hex(b"M: the bytes are not the length given")));
        assert_eq!(g.ask("m100000,4"), format!("E0e;{}", to_hex(b"[0x100000, +0x4): the address does not translate")));
        // malformed requests: refused with why, nothing written or run
        let e16 = |t: &str| format!("E16;{}", to_hex(t.as_bytes()));
        assert_eq!(g.ask("P3"), e16("P: want n=value"));
        assert_eq!(g.ask("P3=00"), e16("P: the value is not the register's width"));
        assert_eq!(g.ask("P99=0000000000000000"), "E00", "no register 0x99");
        assert_eq!(g.ask("G00"), e16("G: not the register file's layout"));
        assert_eq!(g.ask("vCont;t"), e16("vCont: t is not served"));
        assert_eq!(g.ask("vCont;c:2"), e16("vCont: no action for thread 1"));
        assert_eq!(g.ask("qRcmd,7a7"), e16("qRcmd: the command is not hex"));
        assert_eq!(g.reg(3), 0x64, "unchanged");
        assert_eq!(g.ask("c"), "W00", "the run ends at its cap");
    });
    assert_eq!(ipl.run(Ea(START), Step(10_000)), crate::system::End::Stopped);
    // the run has ended (the chassis unplugged): the client is told
    ipl.system.chassis.debug.as_mut().unwrap().shutdown();
    client.join().unwrap();
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// `monitor checkpoint`: a save, a restore that brings the registers back (GDB told its cache
/// is stale), a fork, the listing, a deletion; the refusals are the family's.
#[test]
fn gdb_saves_and_restores_checkpoints_through_the_monitor() {
    let cow = std::env::temp_dir().join(format!("solstice-gdb-checkpoints-{}", std::process::id()));
    let options = DebugOptions { checkpoint_dir: Some(cow.clone()), ..gdb_options(DebugAccess::Checkpoint) };
    let (mut ipl, dir) = harness("gdb-checkpoint", Some(options));
    let addr = discovery::endpoint_of(&dir, discovery::Endpoint::Gdb).unwrap();
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let mut g = Gdb::connect(addr);
        assert_eq!(g.ask("?"), pc_reply(5, "", START));
        assert_eq!(g.ask("s"), pc_reply(5, "", START + 4));
        let saved = g.monitor("checkpoint save one");
        assert!(saved.starts_with("checkpoint one saved at step 1 pc 1004 ("), "{saved}");
        let r3 = g.reg(3);
        assert_eq!(g.ask("s"), pc_reply(5, "", START + 8));
        assert_eq!(g.ask("s"), pc_reply(5, "", START + 12));
        let back = g.monitor("checkpoint restore one");
        assert!(back.starts_with("checkpoint one restored: step 1 pc 1004\nrestored: processor"), "{back}");
        assert!(back.contains("kept: breakpoints") && back.contains("maintenance flush register-cache"), "{back}");
        assert_eq!((g.reg(3), g.step()), (r3, 1));
        let fork = g.monitor("checkpoint fork two");
        assert!(fork.starts_with("checkpoint two (a fork of one) restored: step 1"), "{fork}");
        assert_eq!(g.monitor("checkpoint list"), "  one: step 1 pc 1004\n* two: step 1 pc 1004 (from one)\n");
        assert_eq!(g.monitor("checkpoint delete two"), "checkpoint two deleted (0 overlay layer(s) removed)\n");
        assert!(g.monitor("checkpoint restore nope").contains("bad-request: checkpoint.restore: no checkpoint nope"));
        assert!(g.monitor("checkpoint save a/b").contains("is not a checkpoint name"));
        assert!(g.monitor("checkpoint").starts_with("usage: monitor checkpoint"));
        assert_eq!(g.ask("D"), "OK");
    });
    let _ = ipl.run(Ea(START), Step(10_000));
    client.join().unwrap();
    drop(ipl.system.chassis.debug.take());
    drop(ipl);
    let _ = std::fs::remove_dir_all(cow);
    let _ = std::fs::remove_dir_all(dir);
}

/// `Z2` pauses after the store with `watch:` and the address; `z2` removes it; `Z3` on the
/// stored word never pauses (the loop only stores) and `Z4` on a byte of it does, as `awatch:`
/// with the watched byte's address; the monitor's watch and mapping commands answer; the run
/// goes on to its end.
#[test]
fn gdb_watchpoints_pause_after_the_access() {
    let (mut ipl, dir) = harness("gdb-watch", Some(gdb_options(DebugAccess::Checkpoint)));
    let addr = discovery::endpoint_of(&dir, discovery::Endpoint::Gdb).unwrap();
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let mut g = Gdb::connect(addr);
        assert_eq!(g.ask("?"), pc_reply(5, "", START));
        assert_eq!(g.ask("Z2,2000,4"), "OK");
        assert_eq!(g.ask("Z2,2000,4"), "OK", "set twice, one watchpoint");
        assert_eq!(g.ask("c"), pc_reply(5, "watch:2000;", START + 16), "after the store, at the branch");
        assert_eq!(g.step(), 4);
        let stop = g.monitor("stop");
        assert!(stop.contains("\"old\": \"00000000\"") && stop.contains("\"new\": \"00000003\"") && stop.contains("\"pc\": \"100c\""), "{stop}");
        // GDB's step over a watchpoint it believes stopped before the access: watchpoints out,
        // one step, back in -- the access has executed, so the step executes nothing
        assert_eq!(g.ask("z2,2000,4"), "OK");
        assert_eq!(g.ask("vCont;s:1"), pc_reply(5, "", START + 16), "nothing executed");
        assert_eq!(g.step(), 4);
        assert_eq!(g.ask("Z2,2000,4"), "OK");
        assert_eq!(g.ask("c"), pc_reply(5, "watch:2000;", START + 16));
        assert_eq!(g.step(), 9);
        // a step with the watchpoint left in place is an ordinary step
        assert_eq!(g.ask("s"), pc_reply(5, "", START), "the branch executed");
        assert_eq!(g.step(), 10);
        assert_eq!(g.ask("z2,2000,4"), "OK");
        assert_eq!(g.ask("z2,2000,4"), "OK", "removed twice");
        assert_eq!(g.ask("Z3,2000,4"), "OK");
        assert_eq!(g.ask("Z4,2003,1"), "OK");
        assert_eq!(g.ask("c"), pc_reply(5, "awatch:2003;", START + 16), "the watched byte inside the 4-byte store");
        assert_eq!(g.step(), 14);
        let listed = g.monitor("watches");
        assert!(listed.contains("\"access\": \"read\"") && listed.contains("\"access\": \"access\""), "{listed}");
        assert_eq!(g.ask("z4,2003,1"), "OK");
        // the monitor's watch and mapping commands
        assert!(g.monitor("watch-real 2000 4 write").contains("\"real\": \"2000\""));
        assert_eq!(g.ask("c"), pc_reply(5, "watch:2000;", START + 16), "a real watchpoint the client did not set: reported by its address");
        let id: String = {
            let l = g.monitor("watches");
            let v = solstice_formats::json::parse(l.trim()).unwrap();
            v.as_array().unwrap().last().unwrap().get("id").unwrap().dump()
        };
        assert!(g.monitor(&format!("unwatch {id}")).contains("\"stops\": 1"));
        assert!(g.monitor("translate-detail 2000").contains("\"form\": \"real mode\""));
        assert!(g.monitor("mappings 1000 0x2000").contains("\"ea\": \"2000\""));
        assert!(g.monitor("mappings real 1000").contains("\"mappings\": []"), "no page table: nothing maps");
        assert!(g.monitor("translation-cache").contains("\"entries\": 4096"));
        assert!(g.monitor("provenance 2000").contains("not tracked"));
        assert!(g.monitor("provenance track 2000 8").contains("\"id\""));
        assert!(g.monitor("mapping-history select 1000 0x10").contains("\"id\""));
        assert!(g.monitor("mapping-trace start 2000 4 store").contains("\"on\": true"));
        assert_eq!(g.ask("s"), pc_reply(5, "", START));
        for _ in 0..4 {
            g.ask("s");
        }
        assert!(g.monitor("provenance 2000").contains("\"by\": \"store\""));
        assert!(g.monitor("mapping-trace status").contains("STORE"));
        assert!(g.monitor("mapping-trace stop").contains("\"count\": 1"));
        assert!(g.monitor("mapping-history").contains("\"changes\""));
        assert!(g.monitor("mapping-history select").starts_with("usage: monitor mapping-history select"));
        assert!(g.monitor("watch-real 2000").starts_with("usage:"));
        // an id past u32 is refused, not cut to a smaller one; an unknown id is the family's refusal
        assert!(g.monitor("unwatch 4294967297").starts_with("usage: monitor unwatch ID"));
        assert!(g.monitor("provenance untrack 4294967297").starts_with("usage: monitor provenance untrack ID"));
        assert!(g.monitor("mapping-history unselect 4294967297").starts_with("usage: monitor mapping-history unselect ID"));
        assert!(g.monitor("unwatch 999").contains("no watchpoint #999"));
        assert!(g.monitor("provenance untrack 999").contains("no tracked range #999"));
        assert!(g.monitor("mapping-history unselect 999").contains("no mapping-history selection #999"));
        // the read watchpoint never pauses: the run reaches its cap
        assert_eq!(g.ask("c"), "W00");
    });
    assert_eq!(ipl.run(Ea(START), Step(20_000)), crate::system::End::Stopped);
    ipl.system.chassis.debug.as_mut().unwrap().shutdown();
    client.join().unwrap();
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}

/// At most `CONNECTIONS_MAX` connections are served at once: one more is sent an error packet
/// and closed; once a served one closes, a new one is served again.
#[test]
fn connections_beyond_the_limit_are_refused() {
    let (mut ipl, dir) = harness("gdb-cap", Some(gdb_options(DebugAccess::Checkpoint)));
    let addr = discovery::endpoint_of(&dir, discovery::Endpoint::Gdb).unwrap();
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).expect("the first instruction waits");
        let mut g = Gdb::connect(addr);
        assert!(g.ask("qSupported").starts_with("PacketSize="));
        let mut others: Vec<Gdb> = (1..super::CONNECTIONS_MAX).map(|_| Gdb::connect(addr)).collect();
        for o in &mut others {
            assert!(o.ask("qSupported").starts_with("E.busy: "), "served, and told the machine is busy");
        }
        let mut extra = TcpStream::connect(addr).unwrap();
        extra.set_read_timeout(Some(WAIT)).unwrap();
        let mut got = Vec::new();
        let _ = extra.read_to_end(&mut got);
        let mut d = Decoder::default();
        let refused = format!("E.refused: too many connections ({} are served at once)", super::CONNECTIONS_MAX);
        assert_eq!(d.feed(&got), vec![Event::Packet(refused.into_bytes())], "an error packet, then closed");
        // one closes: a new connection is served
        drop(others.pop());
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            let mut again = Gdb::connect(addr);
            again.write(&frame(b"qSupported"));
            match again.event() {
                Event::Ack => {
                    assert!(again.recv().starts_with("E.busy: "));
                    break;
                }
                Event::Packet(p) => assert!(p.starts_with(b"E.refused") && std::time::Instant::now() < deadline, "{p:?}"),
                other => panic!("{other:?}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(g.ask("D"), "OK");
    });
    assert_eq!(ipl.run(Ea(START), Step(100_000)), crate::system::End::Stopped);
    client.join().unwrap();
}

/// Packets sent while the machine runs are kept for its stop up to `QUEUED_MAX`; one more is
/// refused with an error packet and the connection closed, the client detached and the run
/// going on to its end.
#[test]
fn packets_beyond_the_running_queue_end_the_connection() {
    let (mut ipl, dir) = harness("gdb-flood", Some(gdb_options(DebugAccess::Checkpoint)));
    let addr = discovery::endpoint_of(&dir, discovery::Endpoint::Gdb).unwrap();
    let handle = ipl.system.chassis.debug.as_ref().unwrap().handle();
    let client = std::thread::spawn(move || {
        handle.wait_stop(0, WAIT).unwrap();
        let mut g = Gdb::connect(addr);
        assert_eq!(g.ask("QStartNoAckMode"), "OK");
        g.ack = false;
        g.write(&frame(b"c"));
        let flood: Vec<u8> = (0..super::conn::QUEUED_MAX + 1).flat_map(|_| frame(b"g")).collect();
        g.write(&flood);
        let mut got = Vec::new();
        let _ = g.s.read_to_end(&mut got);
        let refused = format!("E.refused: more than {} packets sent while the machine runs", super::conn::QUEUED_MAX);
        assert_eq!(Decoder::default().feed(&got), vec![Event::Packet(refused.into_bytes())], "an error packet, then closed");
    });
    assert_eq!(ipl.run(Ea(START), Step(20_000_000)), crate::system::End::Stopped);
    client.join().unwrap();
    ipl.system.chassis.debug.as_mut().unwrap().shutdown();
    drop(ipl);
    let _ = std::fs::remove_dir_all(dir);
}
