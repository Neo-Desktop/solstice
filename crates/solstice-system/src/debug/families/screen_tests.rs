//! The screen trace on composed datastreams and on a constructed exchange: a workstation
//! controller with a real 5250 display behind it, driven through the real bus (a doorbell, an
//! RRCB, DATA-OUT through the translation window), the bus's events handed to the trace as the
//! system hands them.

use std::cell::RefCell;
use std::rc::Rc;

use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::sink::Event;
use solstice_devices::{Display5250, Rendered};
use solstice_formats::json::{Object, Value};
use solstice_iop::testing::{Bench, Shared, IN};
use solstice_iop::workstation::code;
use solstice_iop::WorkstationIoa;
use solstice_machine_ppcas::machine::{BusEvent, Register};
use solstice_machine_ppcas::PowerPcMachine;

use super::decode::{decode, OpKind};
use super::*;

// ------------------------------------------------------------------ composed datastreams

/// EBCDIC of an upper-case ASCII text (letters, digits, blank).
fn ebcdic(s: &str) -> Vec<u8> {
    s.bytes()
        .map(|c| match c {
            b'A'..=b'I' => 0xc1 + (c - b'A'),
            b'J'..=b'R' => 0xd1 + (c - b'J'),
            b'S'..=b'Z' => 0xe2 + (c - b'S'),
            b'0'..=b'9' => 0xf0 + (c - b'0'),
            _ => 0x40,
        })
        .collect()
}

/// Clear Unit, Write To Display, then `orders`.
fn panel(orders: &[u8]) -> Vec<u8> {
    let mut v = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18];
    v.extend_from_slice(orders);
    v
}

/// Set Buffer Address `row`, `col`, then `text`.
fn at(row: u8, col: u8, text: &str) -> Vec<u8> {
    let mut v = vec![0x11, row, col];
    v.extend(ebcdic(text));
    v
}

#[test]
fn a_datastream_decodes_to_its_commands_and_orders_with_their_addresses() {
    let mut ds = panel(&at(5, 10, "HELLO"));
    ds.extend_from_slice(&[0x1d, 0x40, 0x00, 0x24, 0x00, 0x05]); // SF: FFW 4000, attr 24, len 5
    ds.extend(ebcdic("AB"));
    ds.extend_from_slice(&[0x00, 0x00, 0x00]);
    ds.extend_from_slice(&[0x13, 0x05, 0x10]); // IC 5,16
    ds.extend_from_slice(&[0x11, 0x06, 0x05, 0x02, 0x06, 0x09, 0x5c]); // SBA 6,5; RA through 6,9 '*'
    ds.extend_from_slice(&[0x28, 0x05]); // attribute 28, an order the display does not decode
    ds.extend(at(23, 1, "FOOT"));
    let d = decode(&ds, (24, 80), None);
    let got: Vec<(&str, Option<u8>, Option<u8>, usize)> = d.ops.iter().map(|o| (o.name(), o.row, o.col, o.cells)).collect();
    assert_eq!(
        got,
        vec![
            ("command", None, None, 0),
            ("command", None, None, 0),
            ("set-address", Some(5), Some(10), 0),
            ("text", Some(5), Some(10), 5),
            ("field", Some(5), Some(15), 6),
            ("insert-cursor", Some(5), Some(16), 0),
            ("set-address", Some(6), Some(5), 0),
            ("repeat", Some(6), Some(5), 5),
            ("attribute", Some(6), Some(10), 1),
            ("unknown", Some(6), Some(11), 0),
            ("set-address", Some(23), Some(1), 0),
            ("text", Some(23), Some(1), 4),
        ]
    );
    assert_eq!(d.commands(), vec![0x40, 0x11]);
    assert_eq!(d.rows(), vec![5, 6, 23]);
    assert_eq!(d.texts(), vec![(5, 10, "HELLO".to_string()), (5, 16, "AB   ".to_string()), (23, 1, "FOOT".to_string())]);
    let field = d.ops[4].to_json();
    assert_eq!((field.get("attr").unwrap().as_str(), field.get("text").unwrap().as_str(), field.get("len").unwrap().as_i64()), (Some("24"), Some("AB   "), Some(5)));
    let cmd = d.ops[1].to_json();
    assert_eq!((cmd.get("name").unwrap().as_str(), cmd.get("control").unwrap().as_str()), (Some("Write To Display"), Some("0018")));
}

#[test]
fn the_decode_puts_text_where_the_display_paints_it() {
    let mut ds = panel(&at(2, 3, "ONE"));
    ds.extend(at(23, 70, "TWO"));
    ds.extend_from_slice(&[0x11, 0x0a, 0x4f]); // SBA 10,79: the text runs on into row 11
    ds.extend(ebcdic("WRAP"));
    let mut display = Display5250::default();
    solstice_devices::Display::write(&mut display, &ds).unwrap();
    let screen = solstice_devices::Display::screen(&display);
    let d = decode(&ds, (24, 80), None);
    for (row, col, text) in d.texts() {
        let painted: String = screen[row as usize - 1].chars().skip(col as usize - 1).take(text.len().min(80 - col as usize + 1)).collect();
        assert!(text.starts_with(&painted), "row {row} col {col}: {text:?} vs {painted:?}");
    }
    assert_eq!(d.ops.last().unwrap().rows(80), vec![10, 11], "a run past the row's end paints the next");
    assert!(screen[10].starts_with("AP"));
}

#[test]
fn bytes_the_display_skips_and_a_truncated_order_are_named() {
    // a Read MDT with its control bytes, then bytes outside any Write To Display
    let d = decode(&[0x04, 0x52, 0x00, 0x00, 0xc1, 0xc2, 0x04, 0x11, 0x00, 0x00, 0x11, 0x05], (24, 80), None);
    let names: Vec<&str> = d.ops.iter().map(|o| o.name()).collect();
    assert_eq!(names, vec!["command", "skipped", "command", "truncated"]);
    assert_eq!(d.ops[1].kind, OpKind::Skipped(vec![0xc1, 0xc2]));
    // a structured field takes its whole length; a Clear Unit Alternate selects the wide space
    let d = decode(&[0x04, 0xf3, 0x00, 0x05, 0xd9, 0x70, 0x00, 0x04, 0x20, 0x00, 0x04, 0x11, 0x00, 0x00, 0x11, 0x1b, 0x84, 0xc1], (24, 80), Some((27, 132)));
    assert_eq!(d.commands(), vec![0xf3, 0x20, 0x11]);
    assert_eq!(d.cols, 132);
    assert_eq!(d.texts(), vec![(27, 132, "A".to_string())]);
    // a nondisplay field's data is not shown
    let d = decode(&panel(&[0x11, 0x07, 0x02, 0x1d, 0x40, 0x00, 0x27, 0x00, 0x03, 0xc1, 0xc2, 0xc3]), (24, 80), None);
    let f = d.ops[3].to_json();
    assert_eq!((f.get("text").unwrap().as_str(), f.get("bytes")), (Some("***"), None));
    assert!(d.texts().is_empty());
}

#[test]
fn filters_and_requests_refuse_what_they_cannot_read() {
    let f = Filter::parse_words(&["station=0.0,1.2", "rows=20..24", "steps=0x10-0x20", "object=OBJ", "command=wtd,0x40"]).unwrap();
    assert_eq!(f, Filter { stations: vec![0, 9], rows: Some((20, 24)), steps: Some((16, 32)), objects: vec!["OBJ".into()], commands: vec![0x11, 0x40] });
    for (words, want) in [
        (&["rows"][..], "a filter is key=value"),
        (&["rows=0"], "a range is"),
        (&["rows=5..2"], "a range is"),
        (&["steps=x"], "a range is"),
        (&["station=8.0"], "port 8 is not 0..7"),
        (&["station=77"], "an LU number 0..55"),
        (&["command=frob"], "a 5250 command byte or name"),
        (&["colour=red"], "not a filter"),
    ] {
        let e = Filter::parse_words(words).unwrap_err();
        assert!(e.contains(want), "{words:?}: {e}");
    }
    let args = |text: &str| solstice_formats::json::parse(text).unwrap().as_object().unwrap().clone();
    assert_eq!(
        Command::from_request("screen-trace.start", &args(r#"{"station": ["0.0"], "rows": "9", "command": "clear"}"#)),
        Some(Ok(Command::Start(Filter { stations: vec![0], rows: Some((9, 9)), commands: vec![0x40], ..Filter::default() })))
    );
    assert_eq!(Command::from_request("screen-trace.history", &args(r#"{"row": 9, "station": "1.0"}"#)), Some(Ok(Command::History { station: Some(7), row: 9, limit: 64 })));
    assert!(Command::from_request("screen-trace.history", &args("{}")).unwrap().unwrap_err().contains("\"row\""));
    assert!(Command::from_request("screen-trace.history", &args(r#"{"row": 3, "station": "x.y"}"#)).unwrap().is_err());
    assert!(Command::from_request("screen-trace.get", &args("{}")).unwrap().unwrap_err().contains("\"record\""));
    assert!(Command::from_request("screen-trace.start", &args(r#"{"rows": true}"#)).unwrap().unwrap_err().contains("not a filter value"));
    assert_eq!(Command::from_request("memory.read", &args("{}")), None);
    assert!(Command::Stop.answered_running() && Command::Status.name() == "screen-trace.status");
}

// ------------------------------------------------------------------ a constructed exchange

/// The trace's view of the bench: the controller's display, the bench's storage, a fixed
/// submission naming `TESTOBJ`.
struct BenchEnv<'a> {
    ws: &'a Rc<RefCell<WorkstationIoa>>,
    bench: &'a mut Bench,
    said: Vec<String>,
}

impl Env for BenchEnv<'_> {
    fn step(&self) -> u64 {
        self.bench.step
    }
    fn screen(&self, port: u16, lu: u8) -> Option<Rendered> {
        self.ws.borrow().display_render(port, lu)
    }
    fn submission(&mut self) -> Option<Object> {
        Some(Object::new().with("pc", "0000000000004000").with("object", "TESTOBJ").with("offset", "40").with("backtrace", Value::from(Vec::<Value>::new())))
    }
    fn read_real(&mut self, real: u64, len: usize) -> Option<Vec<u8>> {
        Some(self.bench.mem.snapshot(real, len))
    }
    fn effective_forms(&mut self, real: u64) -> Vec<u64> {
        vec![0x8000_0000_0000_0000 | real]
    }
    fn say(&mut self, line: &str) {
        self.said.push(line.to_string());
    }
}

/// A controller with a real display on port 1, its connection open, the station up, the SSCP
/// and LU-LU sessions bound; the bus reporting provenance and a trace running.
struct Kit {
    b: Bench,
    ws: Rc<RefCell<WorkstationIoa>>,
    conn: u32,
    stnid: u32,
    tracer: Tracer,
    said: Vec<String>,
}

fn station_block(cmd: u16, id: u32, port: u16) -> Vec<u8> {
    let mut b = vec![0u8; 0x12];
    b[0x00..0x02].copy_from_slice(&0x0012u16.to_be_bytes());
    b[0x02..0x04].copy_from_slice(&cmd.to_be_bytes());
    b[0x04..0x06].copy_from_slice(&0x0002u16.to_be_bytes());
    b[0x08..0x0c].copy_from_slice(&id.to_be_bytes());
    b[0x0c..0x10].copy_from_slice(&(port as u32).to_be_bytes());
    b
}

fn ld_write_block(stnid: u32, data_out_len: u16) -> Vec<u8> {
    let mut b = vec![0u8; 0x0c];
    b[0x00..0x02].copy_from_slice(&0x000cu16.to_be_bytes());
    b[0x02..0x04].copy_from_slice(&code::LD_WRITE.to_be_bytes());
    b[0x04..0x06].copy_from_slice(&data_out_len.to_be_bytes());
    b[0x08..0x0c].copy_from_slice(&stnid.to_be_bytes());
    b
}

/// A normal-flow FMD on the LU-LU session: definite response (`rh1` 0x80) or exception only
/// (0x90).
fn fmd(rh1: u8, datastream: &[u8]) -> Vec<u8> {
    let mut v = vec![0x3c, 0xc0, 0x03, rh1, 0x00];
    v.extend_from_slice(datastream);
    v
}

/// A BIND's RU, composed: the negotiable fields the controller echoes.
const BIND_RU: [u8; 26] = [
    0x31, 0x00, 0x07, 0x07, 0xb0, 0xb0, 0x10, 0x81, 0x00, 0x00, 0x99, 0x99, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x02, 0x00,
];

impl Kit {
    fn new(devtype: &str, model: &str) -> Kit {
        let display = Display5250::declared(devtype, model).unwrap();
        let (shared, ws) = Shared::new(WorkstationIoa::new().with_display(1, Box::new(display)));
        let mut b = Bench::new(Box::new(shared));
        let conn = b.open(ServiceSelector::WORKSTATION, 0x0001_c003);
        b.ring(conn, &station_block(code::STATION_UP, 0xffff_ffff, 1), &[0, 0], &[]);
        let stnid = b
            .sink
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::Posted { kind: "command", record, .. } => Some(u32::from_be_bytes([record[0x1e], record[0x1f], record[0x20], record[0x21]])),
                _ => None,
            })
            .unwrap();
        let mut k = Kit { b, ws, conn, stnid, tracer: Tracer::default(), said: Vec::new() };
        k.ring(&[0x3d, 0x40, 0x6b, 0x80, 0x00, 0x0d, 0x01, 0x01]);
        let mut bind = vec![0x3d, 0xc0, 0x6b, 0x80, 0x00];
        bind.extend_from_slice(&BIND_RU);
        k.ring(&bind);
        k.feed();
        k.b.bus.set_provenance(true);
        k.tracer.start(Filter::default(), k.b.step, None).unwrap();
        let now = k.ws.borrow().display_render(1, 0);
        k.tracer.refresh(1, 0, now);
        k
    }

    /// One 0x0d10 carrying `piu`, its DATA-OUT out of line in the first buffer, with `tail`
    /// placed just past it.
    fn ring_with_tail(&mut self, piu: &[u8], tail: &[u8]) {
        let (token, real) = IN[0];
        self.b.mem.place(real + piu.len() as u64, tail);
        let block = ld_write_block(self.stnid, piu.len() as u16);
        self.b.ring_ool(self.conn, &block, &[(token, piu.to_vec())]);
    }

    fn ring(&mut self, piu: &[u8]) {
        self.ring_with_tail(piu, &[]);
    }

    /// The bus's events since the last call, to the trace (the system's drain).
    fn feed(&mut self) {
        let events: Vec<BusEvent> = self.b.sink.drain().into_iter().filter_map(BusEvent::of).collect();
        let mut env = BenchEnv { ws: &self.ws, bench: &mut self.b, said: Vec::new() };
        if self.tracer.on {
            for ev in &events {
                self.tracer.observe(ev, &mut env);
            }
        }
        self.said.extend(env.said);
    }

    fn write(&mut self, rh1: u8, ds: &[u8]) {
        self.ring(&fmd(rh1, ds));
        self.feed();
    }

    fn record(&self, id: u64) -> Object {
        self.tracer.records().find(|r| r.id == id).unwrap_or_else(|| panic!("no record {id}")).to_json()
    }
}

/// The value at a path of keys.
fn s<'a>(o: &'a Object, path: &[&str]) -> &'a Value {
    let mut v = o.get(path[0]).unwrap_or_else(|| panic!("no {}", path[0]));
    for k in &path[1..] {
        v = v.get(k).unwrap_or_else(|| panic!("no {k} in {}", v.dump()));
    }
    v
}

#[test]
fn a_write_is_traced_from_the_guest_buffer_to_the_screen() {
    let mut k = Kit::new("3477", "FC");
    let ds = panel(&at(7, 2, "SAMPLE TEXT"));
    k.ring_with_tail(&fmd(0x80, &ds), &[0xde, 0xad, 0xbe, 0xef]);
    k.feed();
    let r = k.record(1);
    let (token, real) = IN[0];
    // the source: where the bus gathered the PIU, its bytes, the bytes past it
    let seg = &s(&r, &["source", "segments"]).as_array().unwrap()[0];
    assert_eq!(seg.get("real").unwrap().as_str(), Some(format!("{real:08x}").as_str()));
    assert_eq!(seg.get("token").unwrap().as_str(), Some(format!("{token:08x}").as_str()));
    assert_eq!(seg.get("in_line").unwrap().as_bool(), Some(false));
    assert_eq!(seg.get("ea").unwrap().as_array().unwrap()[0].as_str(), Some(format!("{:016x}", 0x8000_0000_0000_0000u64 | real).as_str()));
    let piu = fmd(0x80, &ds);
    assert_eq!(seg.get("bytes").unwrap().as_str().unwrap(), decode::hex(&piu));
    assert!(seg.get("past_end").unwrap().as_str().unwrap().starts_with("deadbeef"));
    let at0 = &s(&r, &["source", "datastream_at"]).as_array().unwrap()[0];
    assert_eq!((at0.get("data_out_offset").unwrap().as_i64(), at0.get("len").unwrap().as_i64()), (Some(5), Some(ds.len() as i64)));
    assert_eq!(s(&r, &["source", "datastream_found"]).as_bool(), Some(true));
    // the submission, the frame, the decode
    assert_eq!(s(&r, &["submit", "object"]).as_str(), Some("TESTOBJ"));
    assert_eq!((s(&r, &["th"]).as_str(), s(&r, &["rh"]).as_str()), (Some("3cc0"), Some("038000")));
    assert_eq!(s(&r, &["datastream"]).as_str().unwrap(), decode::hex(&ds));
    let text = s(&r, &["ops"]).as_array().unwrap().iter().find(|o| o.get("op").unwrap().as_str() == Some("text")).unwrap().clone();
    assert_eq!((text.get("row").unwrap().as_i64(), text.get("col").unwrap().as_i64(), text.get("text").unwrap().as_str()), (Some(7), Some(2), Some("SAMPLE TEXT")));
    // the screen: row 7 before and after, and no other row
    let diff = s(&r, &["diff"]).as_array().unwrap();
    assert_eq!(diff.len(), 1, "{diff:?}");
    assert_eq!(diff[0].get("row").unwrap().as_i64(), Some(7));
    assert_eq!(diff[0].get("before").unwrap().as_str().unwrap().trim(), "");
    assert_eq!(diff[0].get("after").unwrap().as_str().unwrap().trim(), "SAMPLE TEXT");
    // the bus: the request id, its op-end, the +RSP the definite response asked for
    assert_eq!(s(&r, &["bus", "code"]).as_str(), Some("0d10"));
    assert!(s(&r, &["bus", "request_id"]).as_str().is_some());
    assert_eq!(s(&r, &["bus", "op_end", "status"]).as_str().map(str::len), Some(8));
    assert!(s(&r, &["bus", "response", "what"]).as_str().unwrap().starts_with("+RSP(FMD write) on LSID 0xc0"));
    assert!(k.said.iter().any(|l| l.starts_with("screen-trace #1 step ") && l.contains("row(s) 7 changed") && l.contains("TESTOBJ+40")), "{:?}", k.said);
    // an exception-response write owes no response
    k.write(0x90, &[0x04, 0x11, 0x00, 0x18, 0x11, 0x05, 0x01, 0xc1]);
    let r2 = k.record(2);
    assert_eq!(s(&r2, &["bus", "response"]), &Value::Null);
    assert!(s(&r2, &["bus", "op_end"]).get("slot").is_some());
}

#[test]
fn a_later_clear_overwrite_or_full_screen_write_is_named_as_the_replacement() {
    let mut k = Kit::new("3477", "FC");
    k.write(0x80, &panel(&at(7, 2, "SAMPLE")));
    k.write(0x80, &[0x04, 0x11, 0x00, 0x18, 0x11, 0x05, 0x01, 0xc1]); // row 5 only: no replacement
    assert_eq!(k.record(1).get("replaced"), Some(&Value::Null));
    k.write(0x80, &[0x04, 0x11, 0x00, 0x18, 0x11, 0x07, 0x02, 0xc2, 0xc3]); // overwrite row 7
    let rep = s(&k.record(1), &["replaced"]).clone();
    assert_eq!((rep.get("how").unwrap().as_str(), rep.get("by").unwrap().as_i64()), (Some("overwrite"), Some(3)));
    assert_eq!(rep.get("rows").unwrap().as_array().unwrap(), &[Value::from(7u64)]);
    // a clear replaces whatever an earlier write left
    k.write(0x80, &panel(&at(1, 1, "X")));
    let rep = s(&k.record(2), &["replaced"]).clone();
    assert_eq!((rep.get("how").unwrap().as_str(), rep.get("by").unwrap().as_i64()), (Some("clear"), Some(4)));
    // a write that paints every row, with no clear
    let mut every = vec![0x04, 0x11, 0x00, 0x18];
    for row in 1..=24u8 {
        every.extend(at(row, 1, "ROW"));
    }
    k.write(0x80, &every);
    assert_eq!(s(&k.record(4), &["replaced", "how"]).as_str(), Some("full-screen write"));
    // the history of row 7: the sample, its overwrite, the clear that blanked it, the repaint
    let h = k.tracer.history(Some(0), 7, 10);
    let writes = h.get("writes").unwrap().as_array().unwrap();
    let ids: Vec<i64> = writes.iter().map(|w| w.get("id").unwrap().as_i64().unwrap()).collect();
    assert_eq!(ids, vec![1, 3, 4, 5]);
    assert_eq!(writes[0].get("after").unwrap().as_str().unwrap().trim(), "SAMPLE");
    assert_eq!(writes[1].get("after").unwrap().as_str().unwrap().trim(), "BCMPLE");
    assert_eq!(writes[0].get("replaced").unwrap().get("how").unwrap().as_str(), Some("overwrite"));
    assert_eq!(h.get("now").unwrap().as_str().unwrap().trim(), "ROW");
    assert_eq!(k.tracer.history(Some(0), 7, 1).get("writes").unwrap().as_array().unwrap().len(), 1, "the newest only");
}

#[test]
fn a_filter_selects_by_station_row_step_object_and_command_and_an_unselected_write_still_replaces() {
    let mut k = Kit::new("3477", "FC");
    k.tracer.start(Filter::parse_words(&["rows=7"]).unwrap(), k.b.step, None).unwrap();
    k.write(0x80, &panel(&at(7, 2, "SAMPLE")));
    k.write(0x80, &[0x04, 0x11, 0x00, 0x18, 0x11, 0x05, 0x01, 0xc1]);
    assert_eq!(k.tracer.counts, Counts { writes: 2, recorded: 1, replaced: 0 });
    // a clear the filter leaves out still replaces #1
    k.tracer.start(Filter::parse_words(&["command=wsf"]).unwrap(), k.b.step, None).unwrap();
    k.write(0x80, &panel(&at(1, 1, "X")));
    assert_eq!(s(&k.record(1), &["replaced", "how"]).as_str(), Some("clear"));
    assert_eq!(s(&k.record(1), &["replaced", "by"]), &Value::Null, "the clear was not recorded");
    for (words, recorded) in [
        (&["station=1.0"][..], false),
        (&["station=0.0"], true),
        (&["object=OTHER"], false),
        (&["object=testobj"], true),
        (&["steps=0..10"], false),
        (&["command=clear"], true),
        (&["command=restore"], false),
    ] {
        k.tracer.start(Filter::parse_words(words).unwrap(), k.b.step, None).unwrap();
        let before = k.tracer.counts.recorded;
        k.write(0x80, &panel(&at(2, 2, "Y")));
        assert_eq!(k.tracer.counts.recorded > before, recorded, "{words:?}");
    }
}

#[test]
fn a_write_the_display_refuses_is_traced_with_its_sense_and_negative_response() {
    // a 24 x 80 station: a Clear Unit Alternate is refused (SA21-9247-06 2-10)
    let mut k = Kit::new("3179", "2");
    k.write(0x80, &panel(&at(7, 2, "SAMPLE")));
    k.write(0x80, &[0x04, 0x20, 0x00, 0x04, 0x11, 0x00, 0x18, 0x11, 0x07, 0x02, 0xc1]);
    let r = k.record(2);
    assert_eq!(s(&r, &["rejected", "sense"]).as_str(), Some("10030101"));
    assert_eq!(s(&r, &["datastream"]).as_str(), Some("04200004110018110702c1"));
    assert_eq!(s(&r, &["definite"]).as_bool(), Some(true));
    assert!(s(&r, &["bus", "response", "what"]).as_str().unwrap().starts_with("-RSP sense 10030101"));
    assert_eq!(s(&r, &["diff"]).as_array().unwrap().len(), 0, "a refused write changes nothing");
    assert_eq!(k.record(1).get("replaced"), Some(&Value::Null), "nor replaces anything");
    assert!(k.said.iter().any(|l| l.contains("REJECTED sense 10030101")));
}

#[test]
fn the_bus_reports_provenance_only_while_asked() {
    let mut k = Kit::new("3477", "FC");
    k.b.bus.set_provenance(false);
    k.ring(&fmd(0x80, &panel(&at(1, 1, "A"))));
    assert!(!k.b.sink.events.iter().any(|e| matches!(e, Event::Provenance(_))), "off: nothing reported");
    k.b.sink.drain();
    k.b.bus.set_provenance(true);
    k.ring(&fmd(0x80, &panel(&at(1, 1, "A"))));
    let kinds: Vec<&str> = k
        .b
        .sink
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Provenance(solstice_bus::Provenance::Command { .. }) => Some("command"),
            Event::Provenance(solstice_bus::Provenance::Inbound { .. }) => Some("inbound"),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, vec!["command", "inbound"]);
    // a trace that is not on stops as nothing
    let mut t = Tracer::default();
    t.stop(0);
    assert_eq!(t.status().get("on").unwrap().as_bool(), Some(false));
}

// ------------------------------------------------------------------ the machine's side

#[test]
fn a_real_page_is_named_by_its_effective_forms_from_a_constructed_page_table() {
    let (mut ipl, _dir) = crate::debug::tests::harness("screen-forms", None);
    let m = &mut ipl.machine;
    // a 256 KB table at real 0x40000
    let base = 0x40000u64;
    m.write(Register::Spr(25), base);
    m.write(Register::Msr, (1 << 63) | (1 << 62)); // SF TAG: the forms are tags-active addresses
    let real = 0x7000u64;
    let entry = |ea: u64, secondary: bool| -> (u64, Vec<u8>) {
        let hash = ((ea >> 28) & 0xF_FFFF_FFFF) ^ ((ea >> 12) & 0xFFFF);
        let group = if secondary { !hash & 0x7FF } else { hash & 0x7FF };
        let pte0 = ((ea >> 23) << 7) | if secondary { 2 } else { 0 } | 1;
        let mut bytes = pte0.to_be_bytes().to_vec();
        bytes.extend_from_slice(&(real | 0x2).to_be_bytes());
        (base + group * 128, bytes)
    };
    // EA 0x0000123456789000 in its primary group, slot 3; EA 0x0000004200003000 in its secondary
    let (ea1, ea2) = (0x0000_1234_5678_9000u64, 0x0000_0042_0000_3000u64);
    let (p1, e1) = entry(ea1, false);
    m.write_real(p1 + 3 * 16, &e1, None).unwrap();
    let (p2, e2) = entry(ea2, true);
    m.write_real(p2, &e2, None).unwrap();
    let mut forms = effective_forms(m, real + 0x24);
    assert_eq!(forms.remove(0), 0x8000_0000_0000_7024, "the E=R form first");
    forms.sort_unstable();
    assert_eq!(forms, vec![ea2 + 0x24, ea1 + 0x24]);
    assert_eq!(effective_forms(m, 0x9000), vec![0x8000_0000_0000_9000], "an unmapped page has its E=R form only");
}

#[test]
fn a_restore_reads_the_screens_again_and_keeps_the_records() {
    let (mut ipl, _dir) = crate::debug::tests::harness("screen-restore", Some(crate::debug::DebugOptions::loopback()));
    let mut dbg = ipl.system.chassis.debug.take().unwrap();
    let mut k = Kit::new("3477", "FC");
    k.write(0x80, &panel(&at(7, 2, "SAMPLE")));
    dbg.screen = std::mem::take(&mut k.tracer);
    assert_eq!(dbg.screen.stations(), vec![(1, 0)]);
    let mut cx = Cx { m: Some(&mut ipl.machine), sys: Some(&mut ipl.system), dbg: &mut dbg, paused: true };
    on_restore(&mut cx);
    // the harness's machine has no display: the station's old screen is not kept as the restored one
    assert!(dbg.screen.stations().is_empty());
    assert_eq!(dbg.screen.records().count(), 1, "the records are the run's, kept");
    dbg.shutdown();
}
