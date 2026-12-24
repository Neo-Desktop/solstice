//! Replay a recorded bus corpus against the model, with no CPU and no machine.
//!
//! The corpus (`tests/corpus/d-ipl.txt`) is every exchange of one complete
//! D-mode IPL to the AS/400 logo panel: 116 of them.
//!
//! What is replayed here is everything THIS crate owns — the doorbell decode,
//! the TCE window and every entry consulted, the RRCB and its descriptor
//! grammar, the request id and its validity tests, the lifecycle, the IPCF
//! connection table and the service selector's routing, the DATA-IN buffers
//! offered to a controller, and the op-end record composed byte for byte.
//! The controller here is a stub that returns the status the corpus recorded:
//! what a device ANSWERS is `solstice-devices`' and `solstice-iop`'s business,
//! and is tested there.
//!
//! No payload bytes are in the fixture — an optical read's DATA-IN is the
//! install disc's own content, which the repository never holds.  The corpus
//! carries their sha256 and their shape instead, which is what the bus layer is
//! answerable for.

use std::path::PathBuf;

use solstice_bus::ioa::{Command, Ioa, Outcome, Reply};
use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::mem::FlatMemory;
use solstice_bus::rrcb::DataIn;
use solstice_bus::sink::{Event, Outbox};
use solstice_bus::wire::{self, VioAddress};
use solstice_bus::{Declared, Iommu, Iop, SpdBus, Window};

// ---------------------------------------------------------------- the fixture

#[derive(Debug, Default, Clone)]
struct Oob {
    kind: u16,
    len: u16,
    /// Kept so the fixture round-trips; the model resolves its own.
    #[allow(dead_code)]
    token: u32,
    real: Option<u64>,
}

#[derive(Debug, Default, Clone)]
struct Exchange {
    seq: u32,
    step: u64,
    wire: [u8; 12],
    token: u32,
    conn: u32,
    rrcb_len: u16,
    tce_window: Option<(u64, u32, u32)>,
    tce: Vec<(u32, [u8; 8])>,
    rrcb: Option<(u64, Vec<u8>)>,
    oob: Vec<Oob>,
    conns_before: Vec<(u32, Option<u32>, String)>,
    decision: String,
    status: u32,
    row_kind: String,
    reason: String,
    posted: Option<(u64, Vec<u8>)>,
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap_or(0))
        .collect()
}

/// Every corpus in `tests/corpus/`.  More than one is the point: a replay that
/// passes on ONE capture may be reproducing that run's addresses rather than
/// the protocol.  The two captures differ in DASD image, ring base and addresses
/// throughout, and share the wire.
fn corpora() -> Vec<(String, Option<u64>, Vec<Exchange>)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("no corpus directory at {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|x| x == "txt").unwrap_or(false))
        .collect();
    names.sort();
    assert!(names.len() >= 2, "at least two captures, or the replay proves one run");
    names
        .into_iter()
        .map(|p| {
            let (b, x) = load_one(&p);
            (p.file_name().unwrap().to_string_lossy().into_owned(), b, x)
        })
        .collect()
}

fn load() -> (Option<u64>, Vec<Exchange>) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/d-ipl.txt");
    load_one(&path)
}

fn load_one(path: &std::path::Path) -> (Option<u64>, Vec<Exchange>) {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("the corpus at {} is missing: {e}", path.display()));
    let mut base = None;
    let mut out = Vec::new();
    let mut cur = Exchange::default();
    for line in text.lines() {
        let mut f = line.split_whitespace();
        let Some(tag) = f.next() else { continue };
        match tag {
            "H" => assert_eq!(f.next(), Some("1"), "corpus format version"),
            "B" => base = f.next().and_then(|v| v.parse::<u64>().ok()),
            "X" => {
                cur = Exchange::default();
                cur.seq = f.next().unwrap().parse().unwrap();
                cur.step = f.next().unwrap().parse().unwrap();
                let _form: u32 = f.next().unwrap().parse().unwrap();
                cur.token = f.next().unwrap().parse().unwrap();
                cur.conn = f.next().unwrap().parse::<u64>().unwrap() as u32;
                cur.rrcb_len = f.next().unwrap().parse().unwrap();
                cur.wire.copy_from_slice(&unhex(f.next().unwrap()));
            }
            "E" => {
                let t = f.next().unwrap().parse().unwrap();
                let s = f.next().unwrap().parse().unwrap();
                let z = f.next().unwrap().parse().unwrap();
                cur.tce_window = Some((t, s, z));
            }
            "T" => {
                let i: u32 = f.next().unwrap().parse().unwrap();
                let mut e = [0u8; 8];
                e.copy_from_slice(&unhex(f.next().unwrap()));
                cur.tce.push((i, e));
            }
            "R" => {
                let r = f.next().unwrap().parse().unwrap();
                cur.rrcb = Some((r, unhex(f.next().unwrap())));
            }
            "O" => {
                let kind = f.next().unwrap().parse().unwrap();
                let len = f.next().unwrap().parse().unwrap();
                let token = f.next().unwrap().parse().unwrap();
                let real = f.next().unwrap();
                cur.oob.push(Oob {
                    kind,
                    len,
                    token,
                    real: if real == "-" { None } else { real.parse().ok() },
                });
            }
            "C" => {
                let id = f.next().unwrap().parse().unwrap();
                let local = f.next().unwrap();
                let unit = f.next().unwrap_or("-").to_string();
                cur.conns_before.push((id, local.parse().ok(), unit));
            }
            "W" => {}
            "D" => {
                cur.decision = f.next().unwrap_or("?").to_string();
                let st = f.next().unwrap_or("-");
                cur.status = st.parse().unwrap_or(0);
                let rest: Vec<&str> = f.collect();
                if cur.decision == "armed" {
                    cur.row_kind = rest.join(" ");
                } else {
                    cur.reason = rest.join(" ");
                }
            }
            "P" => {
                let slot = f.next().unwrap().parse().unwrap();
                cur.posted = Some((slot, unhex(f.next().unwrap())));
            }
            "." => out.push(std::mem::take(&mut cur)),
            _ => {}
        }
    }
    (base, out)
}

// ------------------------------------------------------------- the stub Ioa

/// What the stub was asked: command, request id, the DATA-IN buffer lengths it
/// was offered, and how many DATA-OUT bytes reached it.
type Asked = Vec<(u16, u32, Vec<usize>, usize)>;
type Shared<T> = std::rc::Rc<std::cell::RefCell<T>>;

/// Answers with the status the corpus recorded, and records what it was asked.
/// It is not a device model: it exists so the BUS can be replayed without one.
#[derive(Default)]
struct Stub {
    status: Shared<u32>,
    station: Shared<Option<u32>>,
    seen: Shared<Asked>,
}

impl Ioa for Stub {
    fn name(&self) -> String {
        "corpus stub".into()
    }
    fn accepts(&self, _s: ServiceSelector) -> bool {
        true
    }
    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.seen.borrow_mut().push((
            cmd.code,
            cmd.request_id,
            data_in.segment_lens(),
            cmd.data_out.len(),
        ));
        let status = *self.status.borrow();
        match *self.station.borrow() {
            Some(id) => Outcome::CompleteWith { status, reply: Reply::StationId(id) },
            None => Outcome::Complete { status },
        }
    }
}

fn place(mem: &mut FlatMemory, x: &Exchange) {
    if let Some((table, _, _)) = x.tce_window {
        for (i, e) in &x.tce {
            mem.place(table + *i as u64 * 8, e);
        }
    }
    if let Some((real, bytes)) = &x.rrcb {
        mem.place(*real, bytes);
    }
}

/// Every station-up reply in the corpus carries the id the IOP assigned; the
/// machine declares 1 (`solstice_iop::workstation::STATION_ID`).  Read it back out of the record so
/// the replay does not hardcode a declaration.
fn station_of(rec: &[u8]) -> Option<u32> {
    use solstice_bus::ring::{OFF_REPLY_GATE, OFF_STNID};
    // An open and a station-up share the gate (0x81); they differ in WHERE in
    // the blob the value sits — an open at blob+0, a station-up at rec+0x1e.
    if rec.get(OFF_REPLY_GATE).copied().unwrap_or(0) & 0x83 != 0x81 {
        return None;
    }
    if rec.get(0x18..0x1c).map(|b| b != [0, 0, 0, 0]).unwrap_or(false) {
        return None;
    }
    rec.get(OFF_STNID..OFF_STNID + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

struct Replay {
    bus: SpdBus,
    mem: FlatMemory,
    sink: Outbox,
    status: Shared<u32>,
    station: Shared<Option<u32>>,
    seen: Shared<Asked>,
}

fn harness(base: Option<u64>) -> Replay {
    let status = std::rc::Rc::new(std::cell::RefCell::new(0u32));
    let station = std::rc::Rc::new(std::cell::RefCell::new(None));
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stub = Stub {
        status: status.clone(),
        station: station.clone(),
        seen: seen.clone(),
    };
    let mut iop = Iop::new(1, solstice_bus::BusUnit::new(1).unwrap(), Declared::new(0xF6F7F5F6, "declared — the 6756 CFIOP"));
    iop.ioas.push(Box::new(stub));
    if let Some(b) = base {
        // Exactly as the host does it: through the register window, never by
        // reading guest storage the adapter was not handed.
        let mut sink = Outbox::new();
        iop.register_write(wire::reg::STACK_BASE, b, &mut sink);
    }
    Replay {
        bus: SpdBus::new(1).with_unit(iop),
        mem: FlatMemory::new(),
        sink: Outbox::new(),
        status,
        station,
        seen,
    }
}

/// Keep every ring slot free, as a host that is consuming records does.  The
/// corpus does not record the host's cursor updates per slot, so the
/// replay frees them all; what it proves is the RECORD, not the slot choice.
fn free_the_ring(mem: &mut FlatMemory, base: u64) {
    for i in 0..64u64 {
        mem.place(base + i * 0x40, &[solstice_bus::ring::FREE]);
    }
}

/// Post everything that is due by `at`, the way the machine does: a LIVE unit
/// posts one record per tick and asks to be ticked again at the next step
/// (`SpdBus::tick`, one record per external interrupt), and the host consumes
/// each record before the next lands.
fn drain(h: &mut Replay, base: u64, at: u64) {
    let mut at = at;
    loop {
        free_the_ring(&mut h.mem, base);
        h.bus.tick(at, &mut h.mem, &mut h.sink);
        match h.bus.next_deadline() {
            Some(d) if d == at + 1 => at = d,
            _ => break,
        }
    }
}

#[test]
fn the_corpus_is_a_whole_d_mode_ipl() {
    let (base, xs) = load();
    assert!(base.is_some(), "the corpus records the ring base the host programmed");
    assert_eq!(xs.len(), 116, "every exchange of the IPL to the logo panel");
    let armed = xs.iter().filter(|x| x.decision == "armed").count();
    let taken = xs.iter().filter(|x| x.decision == "taken").count();
    assert_eq!((armed, taken), (112, 4), "112 answered, 4 inbound responses taken");
}

#[test]
fn every_exchange_of_every_capture_composes_the_record_the_machine_posted() {
    for (name, base, xs) in corpora() {
        replay_records(&name, base, &xs);
    }
}

fn replay_records(name: &str, base: Option<u64>, xs: &[Exchange]) {
    let base = base.unwrap() & 0x0000_ffff_ffff_ffff;
    let mut h = harness(Some(base));
    let mut checked = 0usize;
    let mut records = 0usize;
    let mut mismatches: Vec<String> = Vec::new();

    for x in xs {
        place(&mut h.mem, x);
        free_the_ring(&mut h.mem, base);
        if let Some((table, start, size)) = x.tce_window {
            h.bus.units[0].iommu.program(0, Window { table, start, size });
        }
        *h.status.borrow_mut() = x.status;
        *h.station.borrow_mut() = x.posted.as_ref().and_then(|(_, r)| station_of(r));

        let ea = VioAddress::compose(1, wire::reg::DOORBELL);
        let word0 = u64::from_be_bytes([0, 0, 0, 0, x.wire[0], x.wire[1], x.wire[2], x.wire[3]]);
        let word1 = u64::from_be_bytes([
            x.wire[4], x.wire[5], x.wire[6], x.wire[7], x.wire[8], x.wire[9], x.wire[10], x.wire[11],
        ]);
        h.bus.store(ea, word0, x.step, &mut h.mem, &mut h.sink);
        h.bus.store(ea + 8, word1, x.step, &mut h.mem, &mut h.sink);

        // Post whatever is now due.
        drain(&mut h, base, x.step + 100_000);

        if let Some((_, want)) = &x.posted {
            let got = h
                .sink
                .events
                .iter()
                .rev()
                .find_map(|e| match e {
                    Event::Posted { kind, record, .. } if *kind != "suopc" => Some(record.clone()),
                    _ => None,
                });
            match got {
                Some(mine) => {
                    let mine = mine[..want.len().min(mine.len())].to_vec();
                    records += 1;
                    if mine != *want {
                        mismatches.push(format!(
                            "{name}: seq {} step {} cmd-kind {}:\n   corpus {}\n   model  {}",
                            x.seq,
                            x.step,
                            x.row_kind,
                            want.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                            mine.iter().map(|b| format!("{b:02x}")).collect::<String>(),
                        ));
                    }
                }
                None => mismatches.push(format!(
                    "{name}: seq {} step {}: the corpus posted a record and the model posted none",
                    x.seq, x.step
                )),
            }
        }
        h.sink.drain();
        checked += 1;
    }

    assert_eq!(checked, xs.len());
    assert!(records >= 100, "{name}: the corpus posts a record for all but the taken forms");
    assert!(
        mismatches.is_empty(),
        "{} of {} op-end records differ:\n{}",
        mismatches.len(),
        records,
        mismatches.join("\n")
    );
}

#[test]
fn the_service_selector_routes_every_connection_the_ipl_opens() {
    // The five opens of a D IPL, and what each serves — DERIVED by the model at
    // open time from the wire.
    let (base, xs) = load();
    let mut h = harness(base.map(|b| b & 0x0000_ffff_ffff_ffff));
    let base = base.unwrap() & 0x0000_ffff_ffff_ffff;
    let mut opened = Vec::new();
    for x in &xs {
        place(&mut h.mem, x);
        free_the_ring(&mut h.mem, base);
        if let Some((table, start, size)) = x.tce_window {
            h.bus.units[0].iommu.program(0, Window { table, start, size });
        }
        *h.status.borrow_mut() = x.status;
        let ea = VioAddress::compose(1, wire::reg::DOORBELL);
        let w0 = u64::from_be_bytes([0, 0, 0, 0, x.wire[0], x.wire[1], x.wire[2], x.wire[3]]);
        let w1 = u64::from_be_bytes([
            x.wire[4], x.wire[5], x.wire[6], x.wire[7], x.wire[8], x.wire[9], x.wire[10], x.wire[11],
        ]);
        h.bus.store(ea, w0, x.step, &mut h.mem, &mut h.sink);
        h.bus.store(ea + 8, w1, x.step, &mut h.mem, &mut h.sink);
        if x.row_kind == "open" {
            let c = h.bus.units[0].conns.iter().last().unwrap();
            opened.push((c.id, c.selector));
        }
        drain(&mut h, base, x.step + 100_000);
        h.sink.drain();
    }
    let sels: Vec<ServiceSelector> = opened.iter().map(|o| o.1).collect();
    assert_eq!(
        sels,
        vec![
            ServiceSelector::IOP_CONTROL,
            ServiceSelector::STORAGE_DISK,
            ServiceSelector::STORAGE_OPTICAL,
            ServiceSelector::WORKSTATION,
            ServiceSelector::STORAGE_OPTICAL,
        ],
        "the IPL opens the IOP's own connection, the disk, the optical, the workstation, then the optical again"
    );
    let ids: Vec<u32> = opened.iter().map(|o| o.0).collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5], "connection ids ascend as the corpus's do");
}

#[test]
fn nothing_in_the_corpus_halts_the_model() {
    // Every command of a working IPL is one the bus can route.  A halt here
    // would mean the model does not understand a message the machine answered.
    let (base, xs) = load();
    let base = base.unwrap() & 0x0000_ffff_ffff_ffff;
    let mut h = harness(Some(base));
    let mut halts = Vec::new();
    for x in &xs {
        place(&mut h.mem, x);
        free_the_ring(&mut h.mem, base);
        if let Some((table, start, size)) = x.tce_window {
            h.bus.units[0].iommu.program(0, Window { table, start, size });
        }
        *h.status.borrow_mut() = x.status;
        let ea = VioAddress::compose(1, wire::reg::DOORBELL);
        let w0 = u64::from_be_bytes([0, 0, 0, 0, x.wire[0], x.wire[1], x.wire[2], x.wire[3]]);
        let w1 = u64::from_be_bytes([
            x.wire[4], x.wire[5], x.wire[6], x.wire[7], x.wire[8], x.wire[9], x.wire[10], x.wire[11],
        ]);
        h.bus.store(ea, w0, x.step, &mut h.mem, &mut h.sink);
        h.bus.store(ea + 8, w1, x.step, &mut h.mem, &mut h.sink);
        if let Some(halt) = h.sink.halted() {
            halts.push(format!("seq {}: {}", x.seq, halt.what));
        }
        drain(&mut h, base, x.step + 100_000);
        h.sink.drain();
    }
    assert!(halts.is_empty(), "{halts:#?}");
}

#[test]
fn the_controller_is_offered_the_same_data_in_buffers_the_machine_filled() {
    // The 0x4800 descriptors are what a reply is written into.  If the model
    // offered a controller a different set, every reply would be the wrong
    // shape even when the bytes were right.
    let (base, xs) = load();
    let base = base.unwrap() & 0x0000_ffff_ffff_ffff;
    let mut h = harness(Some(base));
    let mut compared = 0;
    for x in &xs {
        place(&mut h.mem, x);
        free_the_ring(&mut h.mem, base);
        if let Some((table, start, size)) = x.tce_window {
            h.bus.units[0].iommu.program(0, Window { table, start, size });
        }
        *h.status.borrow_mut() = x.status;
        h.seen.borrow_mut().clear();
        let ea = VioAddress::compose(1, wire::reg::DOORBELL);
        let w0 = u64::from_be_bytes([0, 0, 0, 0, x.wire[0], x.wire[1], x.wire[2], x.wire[3]]);
        let w1 = u64::from_be_bytes([
            x.wire[4], x.wire[5], x.wire[6], x.wire[7], x.wire[8], x.wire[9], x.wire[10], x.wire[11],
        ]);
        h.bus.store(ea, w0, x.step, &mut h.mem, &mut h.sink);
        h.bus.store(ea + 8, w1, x.step, &mut h.mem, &mut h.sink);
        let seen = h.seen.borrow().clone();
        if let Some((_, _, lens, data_out)) = seen.first() {
            // The out-of-line DATA-OUT the corpus carries must reach the
            // controller.  A gatherer that reads only the in-line type hands it
            // an empty buffer, and every write of a page or more is silently
            // lost — an RRCB is capped at 0x1000, so 4160 bytes cannot ride in
            // line.  In this IPL: 0x6800 out of line, 0x7000 in.
            let ool: usize = x
                .oob
                .iter()
                .filter(|o| o.kind == solstice_bus::rrcb::desc_type::DATA_OUT_OOL && o.real.is_some())
                .map(|o| o.len as usize)
                .sum();
            assert!(
                *data_out >= ool,
                "seq {}: the corpus has {ool:#x} out-of-line DATA-OUT byte(s) and the controller saw {data_out:#x}",
                x.seq
            );
            let want: Vec<usize> = x
                .oob
                .iter()
                .filter(|o| o.kind == solstice_bus::rrcb::desc_type::IOP_FILLS && o.real.is_some())
                .map(|o| o.len as usize)
                .collect();
            assert_eq!(*lens, want, "seq {} command DATA-IN buffers", x.seq);
            compared += 1;
        }
        drain(&mut h, base, x.step + 100_000);
        h.sink.drain();
    }
    assert!(compared > 40, "compared {compared} command exchanges");
}

#[test]
fn a_halt_does_not_also_post_an_answer() {
    // Stopping and answering are contradictory: a halt on a TCE fault must not
    // also queue a completion for the doorbell it refused.  Drive an
    // unresolvable token and assert the bus says one thing.
    let mut h = harness(Some(0x2ba6000));
    free_the_ring(&mut h.mem, 0x2ba6000);
    h.bus.units[0].iommu.program(0, Window { table: 0x10_0000, start: 0, size: 1 });
    let ea = VioAddress::compose(1, wire::reg::DOORBELL);
    // form 0x01, a token whose TCE entry is all zeros (the valid bit clear).
    let wire_bytes: [u8; 12] = [0x00, 0x00, 0x48, 0x01, 0x00, 0x0a, 0x10, 0x00, 0x00, 0x00, 0x00, 0x01];
    let w0 = u64::from_be_bytes([0, 0, 0, 0, wire_bytes[0], wire_bytes[1], wire_bytes[2], wire_bytes[3]]);
    let w1 = u64::from_be_bytes([
        wire_bytes[4], wire_bytes[5], wire_bytes[6], wire_bytes[7],
        wire_bytes[8], wire_bytes[9], wire_bytes[10], wire_bytes[11],
    ]);
    h.bus.store(ea, w0, 1, &mut h.mem, &mut h.sink);
    h.bus.store(ea + 8, w1, 1, &mut h.mem, &mut h.sink);
    assert!(h.sink.halted().is_some(), "an invalid TCE entry halts");
    let posts = h
        .sink
        .events
        .iter()
        .filter(|e| matches!(e, Event::Posted { .. }))
        .count();
    assert_eq!(posts, 0, "nothing is posted after a halt");
}

#[test]
fn an_inbound_buffer_is_placed_in_a_page_of_the_units_own_iommu_window() {
    // The page a device-originated record names needs no wire source of its
    // own: it is a page of the unit's TCE table (at real 0x2800000 in a D IPL,
    // its first entries an EBCDIC eyecatcher, "TCE TABLE START 0/15").  So the
    // page is a valid entry of the window the adapter already has, and the
    // token is that entry's index.
    use solstice_bus::ioa::InboundRecord;
    use solstice_bus::ring::OFF_MSGDATA;

    struct Speaker(bool);
    impl Ioa for Speaker {
        fn name(&self) -> String {
            "speaker".into()
        }
        fn accepts(&self, _s: ServiceSelector) -> bool {
            true
        }
        fn command(&mut self, _c: &Command<'_>, _d: &mut DataIn<'_>) -> Outcome {
            Outcome::Complete { status: 0 }
        }
        fn tick(&mut self, _step: u64) -> Vec<InboundRecord> {
            if !self.0 {
                return Vec::new();
            }
            self.0 = false;
            vec![InboundRecord {
                class: 0xc0,
                mtype: 0x81,
                msgdata: vec![0u8; 12],
                buffer: vec![0xab; 0x30],
                conn: 1,
                why: "a test response".into(),
                spill: Vec::new(),
                from_unit: None,
                answer: None,
            }]
        }
    }

    let base = 0x2ba6000u64;
    let mut mem = FlatMemory::new();
    free_the_ring(&mut mem, base);
    // A window whose entry 17 is the first valid one, exactly as the machine's
    // is: entries below it are the eyecatcher and fail the valid bit.
    let table = 0x2800000u64;
    mem.place(table + 17 * 8, &[0x00, 0x00, 0x00, 0x00, 0x01, 0xf6, 0x0c, 0x01]);
    let mut iop = Iop::new(1, solstice_bus::BusUnit::new(1).unwrap(), Declared::new(0, "test"));
    iop.ioas.push(Box::new(Speaker(true)));
    iop.iommu.program(0, Window { table, start: 0, size: 1 });
    // No storage-list exchange here: the unit takes a page of its window.
    iop.storage = solstice_bus::bus::Storage::Scanning;
    iop.ring.program_base(base);
    // The connection whose LOCAL token becomes the connection key.
    iop.conns.open(0x0001_c005, ServiceSelector::WORKSTATION, Some(0), 1);
    let mut bus = SpdBus::new(1).with_unit(iop);
    let mut sink = Outbox::new();

    // The page must read as UNUSED before the adapter may take it: a mapped page
    // is the guest's, and most valid entries hold live data.  Frame 0x1f60 is
    // zeroed here, which is what makes it acquirable.
    mem.place(0x01f6_0000, &[0u8; 0x80]);
    bus.tick(10, &mut mem, &mut sink);

    let rec = sink
        .events
        .iter()
        .find_map(|e| match e {
            Event::Posted { kind, record, .. } if *kind == "inbound" => Some(record.clone()),
            _ => None,
        })
        .expect("the record is posted");
    // msgdata+4 is the page token: entry 17 -> 17 << 12.
    assert_eq!(&rec[OFF_MSGDATA + 4..OFF_MSGDATA + 8], &(17u32 << 12).to_be_bytes());
    // msgdata+8 is the connection key: the connection's LOCAL token from its open.
    assert_eq!(&rec[OFF_MSGDATA + 8..OFF_MSGDATA + 12], &0x0001_c005u32.to_be_bytes());
    // ...and the buffer really landed in that page (frame 0x1f60).
    assert_eq!(mem.snapshot(0x01f6_0000, 4), vec![0xab; 4]);
}

#[test]
fn a_page_the_guest_is_using_is_never_taken_for_an_inbound_buffer() {
    // Taking "the first valid entry" writes a buffer over whatever the guest
    // keeps there.  Being MAPPED is not being FREE.
    let mut mem = FlatMemory::new();
    let table = 0x2800000u64;
    // Entry 17 is valid and its page holds live data; entry 18 is valid and free.
    mem.place(table + 17 * 8, &[0x00, 0x00, 0x00, 0x00, 0x01, 0xf6, 0x0c, 0x01]);
    mem.place(0x01f6_0000, b"the guest keeps something here");
    mem.place(table + 18 * 8, &[0x00, 0x00, 0x00, 0x00, 0x01, 0xf7, 0x0c, 0x01]);
    let mut io = Iommu::new();
    io.program(0, Window { table, start: 0, size: 1 });

    let (idx, token, _base) = io.inbound_page(&mut mem, 0, &[], &[]).expect("a free page");
    assert_eq!(idx, 18, "the used page is skipped");
    assert_eq!(token, 18 << 12);
    // Once ours it is recycled rather than re-acquired, even though its head is
    // no longer zero.
    mem.place(0x01f7_0000, &[0xcc; 4]);
    let (again, _, _) = io.inbound_page(&mut mem, 0, &[18], &[]).expect("our own page");
    assert_eq!(again, 18);
    // ...unless the guest has not consumed its record yet, and then nothing is free.
    assert!(io.inbound_page(&mut mem, 0, &[18], &[18]).is_none());
}

#[test]
fn a_device_originated_record_carries_its_own_unit_index_not_the_op_ends() {
    // An op-end carries 1 at rec+0x08 and an inbound record carries 0.  A
    // record that carries the op-end's 1 instead is never consumed and ends in
    // a transport failure.
    use solstice_bus::ioa::InboundRecord;

    struct Speaker(bool);
    impl Ioa for Speaker {
        fn name(&self) -> String {
            "speaker".into()
        }
        fn accepts(&self, _s: ServiceSelector) -> bool {
            true
        }
        fn command(&mut self, _c: &Command<'_>, _d: &mut DataIn<'_>) -> Outcome {
            Outcome::Complete { status: 0 }
        }
        fn tick(&mut self, _step: u64) -> Vec<InboundRecord> {
            if !self.0 {
                return Vec::new();
            }
            self.0 = false;
            vec![InboundRecord {
                class: 0xc0,
                mtype: 0x81,
                msgdata: vec![0u8; 12],
                buffer: Vec::new(),
                conn: 1,
                why: "a test response".into(),
                spill: Vec::new(),
                from_unit: None,
                answer: None,
            }]
        }
    }

    let base = 0x2ba6000u64;
    let mut mem = FlatMemory::new();
    free_the_ring(&mut mem, base);
    let mut iop = Iop::new(1, solstice_bus::BusUnit::new(1).unwrap(), Declared::new(0, "test"));
    assert_eq!(iop.unit.number(), 1, "an op-end says unit 1");
    assert_eq!(iop.inbound_unit.value().number(), 0, "an inbound record says unit 0");
    iop.ioas.push(Box::new(Speaker(true)));
    iop.ring.program_base(base);
    let mut bus = SpdBus::new(1).with_unit(iop);
    let mut sink = Outbox::new();
    bus.tick(10, &mut mem, &mut sink);

    let rec = sink
        .events
        .iter()
        .find_map(|e| match e {
            Event::Posted { kind, record, .. } if *kind == "inbound" => Some(record.clone()),
            _ => None,
        })
        .expect("the record is posted");
    assert_eq!(rec[0x08], 0, "rec+0x08 is the INBOUND unit index, not the op-end's");
    assert_eq!(rec[0x09], 0xc0);
}

#[test]
fn the_bus_number_addresses_the_window_and_keys_the_interrupt() {
    // One number: the register window and the interrupt source both follow the bus.
    for number in [0u8, 1, 2] {
        let mut bus = SpdBus::new(number).with_unit(Iop::new(number, solstice_bus::BusUnit::new(1).unwrap(), Declared::new(0, "test")));
        assert_eq!(bus.xirr(), 0x0010_0000 | (u32::from(number) << 4));
        let here = VioAddress::decode(VioAddress::compose(number, wire::reg::STACK_BASE)).unwrap();
        let other = VioAddress::decode(VioAddress::compose(number + 1, wire::reg::STACK_BASE)).unwrap();
        assert!(bus.unit_mut(here).is_some());
        assert!(bus.unit_mut(other).is_none());
        // the unit the system built is unit 1 whatever the bus is numbered
        assert_eq!(bus.unit_mut(here).unwrap().unit.number(), 1);
    }
}
