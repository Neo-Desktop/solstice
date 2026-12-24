//! Every exchange of the twinax controller's table, driven through the REAL bus
//! — a doorbell, a TCE window, an RRCB and its descriptors — with a fake
//! display behind the controller.
//!
//! Each test asserts the EXACT bytes of its exchange.  The response PIU is read
//! back out of the controller's own composed `0x4d10` buffer
//! ([`WorkstationIoa::take_buffers`]) rather than out of guest storage, so the
//! controller is tested apart from the bus that addresses it.
//!
//! The display here is a FAKE: `Display5250` is a separate device, and a
//! controller test that used it would be testing the 5250 decoder.  The one
//! exception is the controller's answer to a REJECTED write, which is driven by
//! a real 24 × 80 station so the rejection is the driver's own.

use std::cell::RefCell;
use std::rc::Rc;

use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::sink::Event;
use solstice_devices::display::{aid, read_kind_of, Display, Inbound, ReadKind, Rejection};
use solstice_devices::display5250::SAVE_IMAGE_MAX;
use solstice_devices::Display5250;
use solstice_iop::testing::{Bench, Shared, IN};
use solstice_iop::workstation::{
    self, code, HostKey, InputOutcome, KeyOutcome, LuState, NegativeOutcome, RetractAnswer, STATION_ID, STATUS_LD_WRITE,
    STATUS_STATION_DOWN, STATUS_STATION_UP,
};
use solstice_iop::WorkstationIoa;

// ------------------------------------------------------------ a fake display

/// What the test can see and set.  A `Display` is a pure function of the
/// datastream it is handed (`display.rs`), so this is all of it.
#[derive(Default)]
struct Screen {
    /// Every datastream the controller forwarded, verbatim.
    writes: Vec<Vec<u8>>,
    pending: Option<ReadKind>,
    input: Option<Inbound>,
    save: Vec<u8>,
    query: Vec<u8>,
    /// What a `04 62` Read Screen reads back.
    image: Vec<u8>,
    /// The system request state, as the fake keeps it (SA21-9247-06 2-127).
    sysreq: bool,
    /// Every SS-LU message the controller posted on the error line.
    posted: Vec<Vec<u8>>,
}

struct Fake(Rc<RefCell<Screen>>);

impl Display for Fake {
    fn describe(&self) -> String {
        "a fake display".into()
    }
    fn write(&mut self, datastream: &[u8]) -> Result<(), Rejection> {
        let mut s = self.0.borrow_mut();
        s.writes.push(datastream.to_vec());
        s.pending = read_kind_of(datastream);
        Ok(())
    }
    fn pending_read(&self) -> Option<ReadKind> {
        self.0.borrow().pending
    }
    fn take_input(&mut self) -> Option<Inbound> {
        let mut s = self.0.borrow_mut();
        let r = s.input.take();
        if r.is_some() {
            s.pending = None;
        }
        r
    }
    fn push_input(&mut self, record: Inbound) {
        self.0.borrow_mut().input = Some(record);
    }
    fn discard_input(&mut self) -> Vec<Inbound> {
        self.0.borrow_mut().input.take().into_iter().collect()
    }
    fn queued_input(&self) -> usize {
        usize::from(self.0.borrow().input.is_some())
    }
    fn save_image(&mut self) -> Vec<u8> {
        self.0.borrow().save.clone()
    }
    fn screen_image(&self) -> Vec<u8> {
        self.0.borrow().image.clone()
    }
    fn query_reply(&self) -> Vec<u8> {
        self.0.borrow().query.clone()
    }
    fn screen(&self) -> Vec<String> {
        Vec::new()
    }
    fn begin_system_request(&mut self) -> bool {
        let mut s = self.0.borrow_mut();
        if s.sysreq {
            return false;
        }
        s.sysreq = true;
        true
    }
    fn end_system_request(&mut self) {
        self.0.borrow_mut().sysreq = false;
    }
    fn in_system_request(&self) -> bool {
        self.0.borrow().sysreq
    }
    fn post_error_line(&mut self, text: &[u8]) {
        self.0.borrow_mut().posted.push(text.to_vec());
    }
}

/// The Save Screen image — Restore Screen, Clear Unit, empty WTD.  DECLARED;
/// the fake asserts the framing, not the image.
const SAVE_IMAGE: [u8; 8] = [0x04, 0x12, 0x04, 0x40, 0x04, 0x11, 0x00, 0x00];
/// A stand-in regeneration buffer: 24×80 EBCDIC blanks with one word painted,
/// the shape of a client's answer to `04 62`.
const SCREEN_IMAGE_LEN: usize = 24 * 80;
fn screen_image_fixture() -> Vec<u8> {
    let mut v = vec![0x40u8; SCREEN_IMAGE_LEN];
    // EBCDIC "Crea", a panel title's first word at row 1 column 26.
    v[25..29].copy_from_slice(&[0xc3, 0x99, 0x85, 0x81]);
    v
}
/// A stand-in Query Reply: the first bytes of the 61-byte record.
const QUERY_REPLY: [u8; 8] = [0x00, 0x00, 0x88, 0x00, 0x3a, 0xd9, 0x70, 0x80];

// ------------------------------------------------------------- the harness

struct Kit {
    b: Bench,
    ws: Rc<RefCell<WorkstationIoa>>,
    screen: Rc<RefCell<Screen>>,
    conn: u32,
    stnid: u32,
}

impl Kit {
    /// A controller with one station on port 1, its connection open and the
    /// station up.  No `0x0aa3` here: it arrives on connection 1 /
    /// `IOP_CONTROL`, before this connection exists.
    fn new() -> Kit {
        // The product-default policies, pinned regardless of the environment.
        Kit::with_policy(|ioa| ioa.with_retract_answer(RetractAnswer::Record).with_rh_only_arms(false))
    }

    /// The same controller with a policy applied to it before the station
    /// comes up (chosen here explicitly so a test never depends on the
    /// environment).
    fn with_policy(policy: impl FnOnce(WorkstationIoa) -> WorkstationIoa) -> Kit {
        let screen = Rc::new(RefCell::new(Screen {
            save: SAVE_IMAGE.to_vec(),
            query: QUERY_REPLY.to_vec(),
            image: screen_image_fixture(),
            ..Screen::default()
        }));
        Kit::with_display(policy, Box::new(Fake(screen.clone())), screen)
    }

    /// The same controller with `display` on port 1.  `screen` is the fake's
    /// view; a real display leaves it untouched.
    fn with_display(
        policy: impl FnOnce(WorkstationIoa) -> WorkstationIoa,
        display: Box<dyn Display>,
        screen: Rc<RefCell<Screen>>,
    ) -> Kit {
        let ioa = policy(WorkstationIoa::new().with_display(1, display));
        let (shared, ws) = Shared::new(ioa);
        let mut b = Bench::new(Box::new(shared));
        // The workstation connection opens with 0x0005/0x0003; router keys
        // look like 0x1c003 / 0x1c004 / 0x1c00a.
        let conn = b.open(ServiceSelector::WORKSTATION, 0x0001_c003);
        let a = b.ring(conn, &station_block(code::STATION_UP, 0xffff_ffff, 1), &[0, 0], &[]);
        assert_eq!(a.completed(), STATUS_STATION_UP.value());
        let rec = last_command_record(&b);
        // rec+0x0e gates the copy and rec+0x1e..0x22 carries the id.
        assert_eq!(rec[0x0e], 0x81, "the reply gate the twinax chain needs");
        let stnid = u32::from_be_bytes([rec[0x1e], rec[0x1f], rec[0x20], rec[0x21]]);
        assert_eq!(stnid, STATION_ID.value());
        Kit { b, ws, screen, conn, stnid }
    }

    /// One `0x0d10` with `piu` in its DATA-OUT, on `conn`.
    fn write_on(&mut self, conn: u32, piu: &[u8]) -> u32 {
        let block = ld_write_block(self.stnid, piu.len() as u16);
        self.b.ring(conn, &block, piu, &[]).completed()
    }

    fn write(&mut self, piu: &[u8]) -> u32 {
        self.write_on(self.conn, piu)
    }

    /// The same, expecting a halt.
    fn write_halts(&mut self, piu: &[u8]) -> String {
        let block = ld_write_block(self.stnid, piu.len() as u16);
        self.b.ring(self.conn, &block, piu, &[]).halted().to_string()
    }

    /// Let the clock run on, so a queued record comes due.
    ///
    /// TWO ticks, because that is the real shape: the controller notices an
    /// operator record on one tick and posts it on the next, after
    /// `INPUT_DELAY` — which is what `next_deadline()` asks the bus for.
    fn advance(&mut self, steps: u64) {
        for _ in 0..2 {
            self.b.step += steps / 2;
            let at = self.b.step;
            self.b.settle(at);
        }
    }

    /// The PIUs the controller has composed since the last call, oldest first.
    fn pius(&mut self) -> Vec<Vec<u8>> {
        self.ws.borrow_mut().take_buffers().into_iter().map(|b| b.piu).collect()
    }

    /// Exactly one PIU, and its bytes.
    fn one_piu(&mut self) -> Vec<u8> {
        let mut p = self.pius();
        assert_eq!(p.len(), 1, "expected exactly one inbound PIU, got {p:02x?}");
        p.remove(0)
    }

    /// The console events the controller has reported so far (the discards and
    /// repaints the machine's console side acts on).
    fn consoles(&self) -> Vec<solstice_bus::ConsoleEvent> {
        self.b
            .sink
            .events
            .iter()
            .filter_map(|e| match e {
                Event::Console(c) => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    /// The step of the last write the display took, as the console event names it.
    fn last_write_step(&self) -> u64 {
        self.consoles()
            .iter()
            .rev()
            .find_map(|c| match c {
                solstice_bus::ConsoleEvent::Write { step, .. } => Some(*step),
                _ => None,
            })
            .expect("a write")
    }

    /// The discards reported so far: `(reason, records)`.
    fn discards(&self) -> Vec<(String, usize)> {
        self.consoles()
            .into_iter()
            .filter_map(|c| match c {
                solstice_bus::ConsoleEvent::Discard { reason, records, .. } => Some((reason, records)),
                _ => None,
            })
            .collect()
    }

    /// The display's rejections reported so far: `(step, sense, why)`.
    fn rejections(&self) -> Vec<(u64, u32, String)> {
        self.consoles()
            .into_iter()
            .filter_map(|c| match c {
                solstice_bus::ConsoleEvent::Rejected { step, sense, why, .. } => Some((step, sense, why)),
                _ => None,
            })
            .collect()
    }

    /// How many writes have been handed to the console so far.
    fn writes(&self) -> usize {
        self.consoles().iter().filter(|c| matches!(c, solstice_bus::ConsoleEvent::Write { .. })).count()
    }

    /// How many repaints have been reported so far.
    fn repaints(&self) -> usize {
        self.consoles()
            .iter()
            .filter(|c| matches!(c, solstice_bus::ConsoleEvent::Repaint { .. }))
            .count()
    }

    /// Every trace line the controller has emitted so far (its `WS|` narration).
    fn traces(&self) -> Vec<String> {
        self.b
            .sink
            .events
            .iter()
            .filter_map(|e| match e {
                Event::Trace(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    /// One trace line containing `needle`, or a failure naming what there was.
    fn trace_with(&self, needle: &str) -> String {
        let all = self.traces();
        all.iter()
            .find(|t| t.contains(needle))
            .unwrap_or_else(|| panic!("no trace line contains {needle:?}; the lines were {all:#?}"))
            .clone()
    }

    /// A panel that arms an operator read, and the operator's answer queued
    /// against it -- the state every discard test starts from.
    fn armed_with_a_keystroke(&mut self) -> Inbound {
        self.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
        self.advance(50_000);
        self.pius();
        assert!(self.ws.borrow().stations()[0].read_armed, "the panel armed the read");
        let f12 = Inbound { row: 1, col: 1, aid: aid::function_key(12).unwrap(), fields: vec![] };
        assert_eq!(
            self.ws.borrow_mut().push_input(1, f12.clone()),
            InputOutcome::Accepted,
            "with the read armed the keyboard is unlocked"
        );
        assert_eq!(self.screen.borrow().input, Some(f12.clone()), "queued at the station");
        f12
    }

    /// Bring both sessions up on `conn`: ACTLU then BIND.
    fn session_up(&mut self, conn: u32) {
        assert_eq!(self.write_on(conn, &actlu(0x40)), STATUS_LD_WRITE.value());
        assert_eq!(self.write_on(conn, &bind(0xc0)), STATUS_LD_WRITE.value());
        self.pius();
    }
}

// --------------------------------------------------------- the wire, built

/// The 44-byte Activate block.
fn activate_block() -> Vec<u8> {
    let mut b = vec![0u8; 0x2c];
    b[0x00..0x02].copy_from_slice(&0x002cu16.to_be_bytes());
    b[0x02..0x04].copy_from_slice(&code::ACTIVATE.to_be_bytes());
    b[0x06..0x08].copy_from_slice(&0x0014u16.to_be_bytes());
    b[0x18..0x1c].copy_from_slice(&0xa170_0400u32.to_be_bytes());
    b[0x20..0x24].copy_from_slice(&0x0006_9800u32.to_be_bytes());
    b[0x24..0x28].copy_from_slice(&[0xc3, 0xd5, 0xe3, 0xd3]); // EBCDIC "CNTL"
    b
}

/// The 18-byte `0x0c0a`/`0x0c0b` block plus its 2-byte DATA-OUT.
fn station_block(cmd: u16, id: u32, port: u16) -> Vec<u8> {
    let mut b = vec![0u8; 0x12];
    b[0x00..0x02].copy_from_slice(&0x0012u16.to_be_bytes());
    b[0x02..0x04].copy_from_slice(&cmd.to_be_bytes());
    b[0x04..0x06].copy_from_slice(&0x0002u16.to_be_bytes());
    b[0x08..0x0c].copy_from_slice(&id.to_be_bytes());
    b[0x0c..0x10].copy_from_slice(&(port as u32).to_be_bytes());
    b
}

/// The 12-byte `0x0d10` REQUEST block.
fn ld_write_block(stnid: u32, data_out_len: u16) -> Vec<u8> {
    let mut b = vec![0u8; 0x0c];
    b[0x00..0x02].copy_from_slice(&0x000cu16.to_be_bytes());
    b[0x02..0x04].copy_from_slice(&code::LD_WRITE.to_be_bytes());
    b[0x04..0x06].copy_from_slice(&data_out_len.to_be_bytes());
    b[0x08..0x0c].copy_from_slice(&stnid.to_be_bytes());
    b
}

/// ACTLU: `3d 40 | 6b 80 00 | 0d 01 01`, in line.
fn actlu(lsid: u8) -> Vec<u8> {
    vec![0x3d, lsid, 0x6b, 0x80, 0x00, 0x0d, 0x01, 0x01]
}

/// The 31-byte BIND, 5 in line + a 26-byte RU.
fn bind(lsid: u8) -> Vec<u8> {
    let mut v = vec![0x3d, lsid, 0x6b, 0x80, 0x00];
    v.extend_from_slice(&BIND_RU);
    v
}

const BIND_RU: [u8; 26] = [
    0x31, 0x00, 0x07, 0x07, 0xb0, 0xb0, 0x10, 0x81, 0x00, 0x00, 0x99, 0x99, 0x00, 0x00, 0x07, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00,
];

/// A normal-flow FMD write.  `rh1` is `0x80` for DR1 or `0x90` for DR1 + ERI
/// (every write that expects data back).
fn fmd(lsid: u8, rh1: u8, rh2: u8, datastream: &[u8]) -> Vec<u8> {
    let mut v = vec![0x3c, lsid, 0x03, rh1, rh2];
    v.extend_from_slice(datastream);
    v
}

/// A panel: Clear Unit, Write To Display, a couple of EBCDIC cells.
const PANEL: [u8; 8] = [0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0xc1, 0xc2];

fn panel_with(suffix: &[u8]) -> Vec<u8> {
    let mut v = PANEL.to_vec();
    v.extend_from_slice(suffix);
    v
}

fn last_command_record(b: &Bench) -> Vec<u8> {
    b.sink
        .events
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::Posted { kind, record, .. } if *kind == "command" => Some(record.clone()),
            _ => None,
        })
        .expect("no command op-end was posted")
}

// =========================================================== the exchanges, one by one

#[test]
fn row_1_actlu_is_answered_with_the_eight_byte_rsp_actlu_ru() {
    let mut k = Kit::new();
    assert_eq!(k.write(&actlu(0x40)), STATUS_LD_WRITE.value());
    assert_eq!(
        k.one_piu(),
        vec![0x3d, 0x40, 0xeb, 0x80, 0x00, 0x0d, 0x01, 0x01, 0x00, 0x84, 0x80, 0x00, 0x00],
        "+RSP(ACTLU): a 3-byte echo is REJECTED by the guest and varies the display off"
    );
    assert_eq!(k.ws.borrow().session(k.conn, 0x40), LuState::Activated);
}

#[test]
fn a_request_chaining_two_ld_writes_answers_each_block_in_order() {
    // The guest activates two logical units in ONE request: two 12-byte 0x0d10
    // blocks back to back, their 8-byte DATA-OUTs concatenated in block order.
    let mut k = Kit::new();
    let (a, b) = (actlu(0x47), actlu(0x40));
    let mut block = ld_write_block(k.stnid, a.len() as u16);
    block.extend(ld_write_block(k.stnid, b.len() as u16));
    let data: Vec<u8> = a.iter().chain(b.iter()).copied().collect();
    assert_eq!(k.b.ring(k.conn, &block, &data, &[]).completed(), STATUS_LD_WRITE.value());
    let lsids: Vec<u8> = k.pius().iter().map(|p| p[1]).collect();
    assert_eq!(lsids, vec![0x47, 0x40], "one +RSP(ACTLU) per block, in block order");
    assert_eq!(k.ws.borrow().session(k.conn, 0x47), LuState::Activated);
    assert_eq!(k.ws.borrow().session(k.conn, 0x40), LuState::Activated);
}
#[test]
fn a_chain_whose_counts_do_not_cover_the_data_out_still_halts() {
    let mut k = Kit::new();
    let a = actlu(0x40);
    let mut block = ld_write_block(k.stnid, a.len() as u16);
    block.extend(ld_write_block(k.stnid, a.len() as u16));
    let why = k.b.ring(k.conn, &block, &a, &[]).halted().to_string();
    assert!(why.contains("DATA-OUT"), "{why}");
}
#[test]
fn row_2_bind_is_answered_with_the_negotiable_image_echoed() {
    let mut k = Kit::new();
    k.write(&actlu(0x40));
    k.pius();
    assert_eq!(k.write(&bind(0xc0)), STATUS_LD_WRITE.value());
    let mut want = vec![0x3d, 0xc0, 0xeb, 0x80, 0x00];
    want.extend_from_slice(&BIND_RU);
    assert_eq!(k.one_piu(), want, "+RSP(BIND) is 31 bytes: the 26-byte RU echoed");
    assert_eq!(k.ws.borrow().session(k.conn, 0xc0), LuState::Bound);
}

#[test]
fn row_3_a_definite_response_write_is_answered_with_an_rsp_and_no_ru() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    assert_eq!(k.write(&fmd(0xc0, 0x80, 0x00, &PANEL)), STATUS_LD_WRITE.value());
    assert_eq!(k.one_piu(), vec![0x3c, 0xc0, 0x83, 0x80, 0x00]);
    // The datastream reaches the device unchanged.
    assert_eq!(k.screen.borrow().writes.last().unwrap(), &PANEL.to_vec());
}

#[test]
fn row_4_an_exception_response_write_produces_nothing() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &PANEL)), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert!(k.pius().is_empty(), "SNA ERI: there is no positive response to an RQE request");
    assert_eq!(k.screen.borrow().writes.last().unwrap(), &PANEL.to_vec(), "but the panel is painted");
}

#[test]
fn row_5_save_screen_comes_back_as_the_stations_own_data_request() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &[0x04, 0x02]));
    k.advance(200_000);
    let mut want = vec![0x3c, 0xc0, 0x03, 0x80, 0x20];
    want.extend_from_slice(&SAVE_IMAGE);
    assert_eq!(k.one_piu(), want, "no +RSP (RQE), then the Restore image as a data request");
}

/// An image the guest's Save buffer cannot hold is REFUSED, not sent and not
/// truncated (`display3477::SAVE_IMAGE_MAX`): past the 6,144-byte buffer the
/// guest saves into and restores from, the guest never writes to the console
/// again -- no SRC, no `-RSP`, no exception.  Silence is the worst failure mode
/// there is, so the controller says so instead.
#[test]
fn a_save_screen_image_too_big_for_the_guests_buffer_halts_by_name() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.screen.borrow_mut().save = vec![0x40; SAVE_IMAGE_MAX + 1];
    let why = k.write_halts(&fmd(0xc0, 0x90, 0x20, &[0x04, 0x02]));
    assert!(why.contains(&format!("{}", SAVE_IMAGE_MAX + 1)), "the halt names the size: {why}");
    assert!(why.contains("Save buffer"), "and what it did not fit: {why}");
    assert!(k.pius().is_empty(), "nothing went on the wire");

    // Every image the controller admits goes: one whose record fits the one page of the bus's
    // window an inbound buffer is written into (an image of at most 4,040 bytes) in line, a
    // longer one with its data out of line, up to the bound itself.
    for len in [4000, 4040, 4041, 4100, SAVE_IMAGE_MAX] {
        let mut k = Kit::new();
        k.session_up(k.conn);
        k.screen.borrow_mut().save = vec![0x40; len];
        k.write(&fmd(0xc0, 0x90, 0x20, &[0x04, 0x02]));
        k.advance(200_000);
        assert!(k.b.sink.halted().is_none(), "{len}: {:?}", k.b.sink.halted());
        assert_eq!(k.one_piu().len(), 5 + len, "{len}: the image, framed");
    }
}

/// A write ending in `04 62` Read Screen is answered from the DISPLAY, like a
/// Save Screen — the regeneration buffer as the RU of a data request, no header,
/// no length.  Forwarded as a plain write it would arm nothing and OS/400's F1
/// help would hang the console.
#[test]
fn row_15_read_screen_comes_back_as_the_displays_regeneration_buffer() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &[0x04, 0x62]));
    k.advance(200_000);
    let piu = k.one_piu();
    assert_eq!(&piu[..5], &[0x3c, 0xc0, 0x03, 0x80, 0x20], "framed as a data request");
    assert_eq!(&piu[5..], &screen_image_fixture()[..], "the RU IS the display's image");
    assert_eq!(piu.len(), 5 + SCREEN_IMAGE_LEN, "24×80 and a 5-byte TH+RH: 1,925 bytes");
    assert!(
        !k.ws.borrow().stations()[0].read_armed,
        "a Read Screen is answered by the controller; it does not arm the operator's read"
    );
}

#[test]
fn row_6_the_operators_record_answers_the_read_the_write_armed() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    // A write ending in `04 52 00 00` is a write that arms a read.
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    assert!(k.pius().is_empty(), "the RQE write itself is not answered");
    assert!(k.ws.borrow().stations()[0].read_armed);

    k.screen.borrow_mut().input =
        Some(Inbound { row: 5, col: 7, aid: aid::ENTER, fields: vec![0x11, 0x05, 0x07, 0xf2] });
    k.advance(50_000);
    assert_eq!(
        k.one_piu(),
        vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x05, 0x07, 0xf1, 0x11, 0x05, 0x07, 0xf2],
        "row/col/AID then the modified fields verbatim"
    );
    assert!(!k.ws.borrow().stations()[0].read_armed, "delivering the record disarms the read");
}

// ------------------------------------------- the looks at an armed display

impl Kit {
    /// The arming write's doorbell alone (`04 52 00 00` = Read MDT Fields), with
    /// no deadline ticked after it: the step it rang at.
    fn arm_read(&mut self) -> u64 {
        let piu = fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00]));
        let block = ld_write_block(self.stnid, piu.len() as u16);
        let at = self.b.doorbell(self.conn, &block, &piu, &[]);
        assert!(self.ws.borrow().stations()[0].read_armed, "the write armed the read");
        at
    }

    /// The controller's next deadline, as it asks the bus: work it owes the guest.
    fn deadline(&self) -> Option<u64> {
        use solstice_bus::ioa::Ioa;
        self.ws.borrow().next_deadline()
    }

    /// The controller's next look at an armed display, as it asks the bus: a poll.
    fn look(&self) -> Option<u64> {
        use solstice_bus::ioa::Ioa;
        self.ws.borrow().next_poll()
    }

    /// Tick the bus at `step` (the clock never goes back).
    fn tick_at(&mut self, step: u64) {
        assert!(step >= self.b.step);
        self.b.step = step;
        self.b.settle(step);
    }
}

#[test]
fn the_first_look_after_an_arming_write_is_input_poll_and_every_later_one_the_backstop() {
    let (poll, backstop) = (workstation::INPUT_POLL.value(), workstation::INPUT_BACKSTOP.value());
    assert!(backstop > 10 * poll, "the backstop is the rare look");
    let mut k = Kit::new();
    k.session_up(k.conn);
    let at = k.arm_read();
    assert_eq!(k.look(), Some(at + poll), "the first look");
    assert_eq!(k.deadline(), None, "a look is not work");
    // A tick before it -- another deadline of the bus's -- leaves the first look where it was.
    k.tick_at(at + poll / 4);
    assert_eq!(k.look(), Some(at + poll), "an earlier tick does not push the first look out");
    // The first look finds nothing: the next is the backstop's, and again after that.
    k.tick_at(at + poll);
    assert_eq!(k.look(), Some(at + poll + backstop));
    k.tick_at(at + poll + backstop);
    assert_eq!(k.look(), Some(at + poll + 2 * backstop));
    assert_eq!(k.deadline(), None);
    assert!(k.pius().is_empty());
}

/// OS/400 idles with a read armed at the console.  The looks at the display are polls: the
/// bus ticks the controller at them, but owes the guest nothing, so it is not busy and the
/// machine's idle throttle may nap between them.
#[test]
fn an_armed_read_is_ticked_at_but_leaves_the_bus_idle() {
    let (poll, backstop) = (workstation::INPUT_POLL.value(), workstation::INPUT_BACKSTOP.value());
    let mut k = Kit::new();
    k.session_up(k.conn);
    let at = k.arm_read();
    assert!(k.b.bus.busy(at, poll / 2), "the arming write's op-end is owed");
    // Tick through what the bus owes (the write's op-end) and the first look.
    let look = at + poll + backstop;
    while let Some(d) = k.b.bus.next_deadline().filter(|&d| d < look) {
        k.tick_at(d);
    }
    assert!(k.ws.borrow().stations()[0].read_armed, "nothing typed: the read stays armed");
    assert_eq!(k.b.bus.next_deadline(), Some(look), "the backstop is ticked at");
    let quiet = k.b.step + poll;
    assert!(!k.b.bus.busy(quiet, poll / 2), "a look owes the guest nothing");
    // An operator record is work again: composed, it is owed to the guest.
    let enter = Inbound { row: 5, col: 7, aid: aid::ENTER, fields: vec![0x11, 0x05, 0x07, 0xf2] };
    assert_eq!(k.ws.borrow_mut().push_input(1, enter), InputOutcome::Accepted);
    k.tick_at(quiet);
    assert!(k.b.bus.busy(quiet, poll / 2), "the record composed is owed");
}

#[test]
fn a_record_typed_ahead_of_the_arming_write_is_taken_at_the_first_look() {
    let poll = workstation::INPUT_POLL.value();
    let mut k = Kit::new();
    k.session_up(k.conn);
    let enter = Inbound { row: 5, col: 7, aid: aid::ENTER, fields: vec![0x11, 0x05, 0x07, 0xf2] };
    k.screen.borrow_mut().input = Some(enter);
    let at = k.arm_read();
    k.tick_at(at + poll);
    assert!(!k.ws.borrow().stations()[0].read_armed, "the first look took the record");
    assert_eq!(k.deadline(), Some(at + poll + workstation::INPUT_DELAY.value()), "posted after INPUT_DELAY");
    assert_eq!(k.look(), None, "no further look");
    k.tick_at(at + poll + workstation::INPUT_DELAY.value());
    assert_eq!(k.one_piu(), vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x05, 0x07, 0xf1, 0x11, 0x05, 0x07, 0xf2]);
}

/// The handover: the machine gives an arrived record to the display and then ticks the bus,
/// and the bus ticks EVERY controller on it, due or not -- so the record is taken on that
/// tick, never left in the display until the backstop's look.
#[test]
fn a_record_arriving_between_backstop_looks_is_taken_at_the_next_bus_tick() {
    let (poll, backstop) = (workstation::INPUT_POLL.value(), workstation::INPUT_BACKSTOP.value());
    let mut k = Kit::new();
    k.session_up(k.conn);
    let at = k.arm_read();
    k.tick_at(at + poll);
    assert_eq!(k.look(), Some(at + poll + backstop), "waiting on the backstop");
    assert_eq!(k.deadline(), None);
    let f3 = Inbound { row: 1, col: 1, aid: aid::function_key(3).unwrap(), fields: vec![] };
    assert_eq!(k.ws.borrow_mut().push_input(1, f3), InputOutcome::Accepted);
    let arrived = at + poll + 1_000;
    k.tick_at(arrived);
    assert!(!k.ws.borrow().stations()[0].read_armed, "taken on the tick after it arrived");
    assert_eq!(k.deadline(), Some(arrived + workstation::INPUT_DELAY.value()));
    k.tick_at(arrived + workstation::INPUT_DELAY.value());
    assert_eq!(k.pius().len(), 1, "posted INPUT_DELAY later, long before the backstop");
}

/// Re-activation: the workstation connection is CYCLED — a phase-3 IPL closes
/// it after Sign On and opens a fresh one that re-ACTLUs and re-BINDs the SAME
/// LSID.  If the closed connection's `Bound 0xc0` were left in the session
/// table, two `Bound` rows would coexist, `bound_lsid` would go ambiguous, and
/// every operator record on the new connection would be dropped.  The close
/// must purge the old connection's sessions.
#[test]
fn connection_cycle_purges_the_old_session_so_input_still_composes() {
    let mut k = Kit::new();
    // First connection: sessions up, its 0xc0 left BOUND (no UNBIND before the
    // close — the phase-3 shape, a close on a live LU-LU).
    k.session_up(k.conn);
    assert_eq!(k.ws.borrow().session(k.conn, 0xc0), LuState::Bound);
    let first = k.conn;
    k.b.close(first);
    assert_eq!(
        k.ws.borrow().session(first, 0xc0),
        LuState::None,
        "the closed connection's session is purged, not left BOUND"
    );

    // A fresh connection re-activates and re-binds the same LSID.
    let second = k.b.open(ServiceSelector::WORKSTATION, 0x0001_c00a);
    k.session_up(second);
    k.conn = second;

    // A read-arming write, then the operator answers it — this must compose,
    // not be swallowed by a stale second BOUND row.
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    assert!(k.pius().is_empty(), "the RQE write itself is not answered");
    assert!(k.ws.borrow().stations()[0].read_armed);
    k.screen.borrow_mut().input =
        Some(Inbound { row: 5, col: 7, aid: aid::ENTER, fields: vec![0x11, 0x05, 0x07, 0xf2] });
    k.advance(50_000);
    assert_eq!(
        k.one_piu(),
        vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x05, 0x07, 0xf1, 0x11, 0x05, 0x07, 0xf2],
        "the operator's record composes on the new connection"
    );
}

#[test]
fn row_7_the_wsf_query_is_answered_by_the_device_itself() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &[0x04, 0xf3, 0x00, 0x05, 0xd9, 0x70, 0x00]));
    k.advance(200_000);
    let mut want = vec![0x3c, 0xc0, 0x03, 0x80, 0x20];
    want.extend_from_slice(&QUERY_REPLY);
    assert_eq!(k.one_piu(), want);
    assert!(!k.ws.borrow().stations()[0].read_armed, "a Query arms no operator read");
}

#[test]
fn row_8_a_retract_gets_its_rsp_and_then_the_no_input_record() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();
    assert!(k.ws.borrow().stations()[0].read_armed);

    let retract = vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x01, 0x00, 0x00];
    assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert_eq!(
        k.pius(),
        vec![
            // Without this the guest marks the station and refuses the next
            // retract: DST waits for it forever.
            vec![0x3d, 0xc0, 0xcb, 0x80, 0x00],
            vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x01, 0x01, 0x00],
        ]
    );
    assert!(!k.ws.borrow().stations()[0].read_armed, "the retract takes the read back");
}

/// After a retract, the host may send `3c c0 | 03 90 20` with NO RU -- an RH-only FMD,
/// RQE1 + CD -- before the station's no-input record has gone out.  It must not halt, it
/// repaints nothing, and with the retract's record already queued it adds nothing.
#[test]
fn row_15_an_rh_only_fmd_after_a_retract_adds_nothing_to_the_queued_record() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();
    let retract = vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x01, 0x00, 0x00];
    assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
    // the host's turn hand-over, before the no-input record is due
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &[])), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert_eq!(
        k.pius(),
        vec![
            vec![0x3d, 0xc0, 0xcb, 0x80, 0x00],
            vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x01, 0x01, 0x00],
        ],
        "the retract's +RSP and its one no-input record, nothing for the RH-only FMD"
    );
}

/// A second retract with no read outstanding must get its +RSP and NO second no-input
/// record -- two input records for one read is CPF5423 in QWSPUT.
#[test]
fn row_8c_a_retract_with_no_read_outstanding_gets_only_its_rsp() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();
    let retract = vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x01, 0x00, 0x00];
    assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &[])), STATUS_LD_WRITE.value());
    assert_eq!(k.write(&retract), STATUS_LD_WRITE.value(), "the second retract, nothing armed");
    k.advance(200_000);
    assert_eq!(
        k.pius(),
        vec![
            vec![0x3d, 0xc0, 0xcb, 0x80, 0x00],
            vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x01, 0x01, 0x00],
            vec![0x3d, 0xc0, 0xcb, 0x80, 0x00],
        ],
        "one no-input record for the one read; the second retract gets +RSP alone"
    );
}

/// A write that hands the station the direction (CD) and arms no read -- a Restore Screen, a
/// plain Write To Display -- leaves the station holding the direction (HDX-FF, SC30-3112 ch. 5).
/// The retract that follows is the host asking for it back: +RSP, then the RH-only CD request,
/// and never a no-input record, which would answer a read nobody armed.  Under either retract
/// answer that hands a direction back.
#[test]
fn row_8d_a_retract_after_a_write_with_cd_and_no_read_returns_the_direction() {
    for answer in [RetractAnswer::Record, RetractAnswer::Null] {
        let mut k = Kit::with_policy(|ioa| ioa.with_retract_answer(answer));
        k.session_up(k.conn);
        // Restore Screen + the image's datastream, no read command; RQE1 + CD
        let mut restore = vec![0x04, 0x12];
        restore.extend_from_slice(&PANEL);
        assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &restore)), STATUS_LD_WRITE.value());
        k.advance(50_000);
        assert!(k.pius().is_empty(), "{answer:?}: nothing goes back for the write itself");
        assert!(!k.ws.borrow().stations()[0].read_armed, "{answer:?}: no read is armed");
        assert!(k.ws.borrow().stations()[0].holds_direction, "{answer:?}: the station holds the direction");
        let retract = vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x01, 0x00, 0x00];
        assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
        k.advance(200_000);
        assert_eq!(
            k.pius(),
            vec![vec![0x3d, 0xc0, 0xcb, 0x80, 0x00], vec![0x3c, 0xc0, 0x03, 0x90, 0x20]],
            "{answer:?}: the retract's +RSP, then the direction back with no RU"
        );
        assert!(!k.ws.borrow().stations()[0].holds_direction);
        // a second retract finds the direction already returned: its +RSP alone
        assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
        k.advance(200_000);
        assert_eq!(k.pius(), vec![vec![0x3d, 0xc0, 0xcb, 0x80, 0x00]], "{answer:?}: the second retract");
    }
}

/// A write with no CD keeps the direction at the host: a retract after it is answered with its
/// +RSP alone.  And the retract answer `none` hands nothing back, direction held or not.
#[test]
fn row_8d_a_retract_after_a_write_without_cd_or_under_policy_none_gets_only_its_rsp() {
    let retract = vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x01, 0x00, 0x00];
    let mut k = Kit::with_policy(|ioa| ioa.with_retract_answer(RetractAnswer::Null));
    k.session_up(k.conn);
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x00, &PANEL)), STATUS_LD_WRITE.value());
    assert!(!k.ws.borrow().stations()[0].holds_direction);
    assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert_eq!(k.pius(), vec![vec![0x3d, 0xc0, 0xcb, 0x80, 0x00]]);

    let mut k = Kit::with_policy(|ioa| ioa.with_retract_answer(RetractAnswer::None));
    k.session_up(k.conn);
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &PANEL)), STATUS_LD_WRITE.value());
    assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert_eq!(k.pius(), vec![vec![0x3d, 0xc0, 0xcb, 0x80, 0x00]]);
}

/// The held direction is controller state: it survives a save and a load, and a state written
/// without it loads with the direction not held.
#[test]
fn the_held_direction_survives_the_state_file() {
    use solstice_bus::Ioa;
    use solstice_formats::state::{Reader, Writer};
    let real = || {
        Kit::with_display(
            |ioa| ioa.with_retract_answer(RetractAnswer::Null),
            Box::new(Display5250::default()),
            Rc::new(RefCell::new(Screen::default())),
        )
    };
    let mut k = real();
    k.session_up(k.conn);
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &PANEL)), STATUS_LD_WRITE.value());
    assert!(k.ws.borrow().stations()[0].holds_direction);
    let mut w = Writer::new();
    k.ws.borrow().save_state(&mut w).unwrap();
    let bytes = w.into_bytes();

    let back = real();
    let mut r = Reader::new(&bytes, "workstation");
    back.ws.borrow_mut().load_state(&mut r).unwrap();
    r.finish().unwrap();
    assert!(back.ws.borrow().stations()[0].holds_direction);

    // the same state with the appended flags cut off: an older state file
    let old = real();
    let mut flags = Writer::new();
    flags.put(&vec![true]);
    let cut = &bytes[..bytes.len() - flags.into_bytes().len()];
    let mut r = Reader::new(cut, "workstation");
    old.ws.borrow_mut().load_state(&mut r).unwrap();
    r.finish().unwrap();
    assert!(!old.ws.borrow().stations()[0].holds_direction);
}

/// An RH-only CD request with nothing queued and no read armed gets the direction back with
/// the no-input record; a definite-response one gets +RSP too.
#[test]
fn row_15_an_rh_only_fmd_with_nothing_queued_returns_the_direction() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &[])), STATUS_LD_WRITE.value());
    k.advance(50_000);
    assert_eq!(k.pius(), vec![vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x01, 0x01, 0x00]]);
    // definite response, no CD: a +RSP and nothing else
    assert_eq!(k.write(&fmd(0xc0, 0x80, 0x00, &[])), STATUS_LD_WRITE.value());
    k.advance(50_000);
    assert_eq!(k.pius(), vec![vec![0x3c, 0xc0, 0x83, 0x80, 0x00]]);
}

/// The retract answer `null`: after the +RSP to a retract of an armed read, the station
/// yields the direction with an RH-only normal-flow request with CD and no RU -- the mirror
/// of the host's own turn hand-over -- instead of the inferred no-input record.
#[test]
fn row_8_policy_null_yields_the_direction_with_an_rh_only_cd_request() {
    let mut k = Kit::with_policy(|ioa| ioa.with_retract_answer(RetractAnswer::Null));
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();
    let retract = vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x01, 0x00, 0x00];
    assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert_eq!(
        k.pius(),
        vec![vec![0x3d, 0xc0, 0xcb, 0x80, 0x00], vec![0x3c, 0xc0, 0x03, 0x90, 0x20]],
        "the retract's +RSP, then the null-RU CD request"
    );
    assert!(!k.ws.borrow().stations()[0].read_armed, "the retract takes the read back");
}

/// The retract answer `none`: the +RSP alone, nothing follows, the read is still taken back.
#[test]
fn row_8_policy_none_sends_only_the_rsp() {
    let mut k = Kit::with_policy(|ioa| ioa.with_retract_answer(RetractAnswer::None));
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();
    let retract = vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x01, 0x00, 0x00];
    assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert_eq!(k.pius(), vec![vec![0x3d, 0xc0, 0xcb, 0x80, 0x00]]);
    assert!(!k.ws.borrow().stations()[0].read_armed);
}

/// `rh_only_arms`: an RH-only CD request is the host's invite.  It arms the read and sends
/// nothing; an operator record then answers it, and a retract of it gets the retract answer
/// -- by default `null`, the RH-only CD request `3c c0 03 90 20`.  This test pins the PAIR as
/// it ships, because the pair is what works: the invite arming the read is what gives a
/// second retract something to answer for, and `null` is what the installer's cancel-invite
/// accepts where the record raises an MI exception.
#[test]
fn row_15_policy_rh_only_cd_arms_the_read() {
    let mut k = Kit::with_policy(|ioa| ioa.with_rh_only_arms(true));
    k.session_up(k.conn);
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &[])), STATUS_LD_WRITE.value());
    k.advance(50_000);
    assert!(k.pius().is_empty(), "nothing goes back for the invite itself");
    assert!(k.ws.borrow().stations()[0].read_armed, "the invite armed the read");
    // the operator answers it
    k.screen.borrow_mut().input = Some(Inbound { row: 1, col: 1, aid: aid::ENTER, fields: Vec::new() });
    k.advance(50_000);
    assert_eq!(k.pius(), vec![vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x01, 0x01, 0xf1]]);
    assert!(!k.ws.borrow().stations()[0].read_armed);
    // a second invite, retracted before any key: the retract answer follows the +RSP
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &[])), STATUS_LD_WRITE.value());
    let retract = vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x01, 0x00, 0x00];
    assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert_eq!(
        k.pius(),
        vec![
            vec![0x3d, 0xc0, 0xcb, 0x80, 0x00],          // the +RSP
            vec![0x3c, 0xc0, 0x03, 0x90, 0x20],          // then the direction, with no record
        ],
        "the shipped default: +RSP then the null-RU CD request, not the inferred 01 01 00"
    );
}

#[test]
fn row_9_unbind_is_answered_with_the_one_byte_request_code() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    assert_eq!(k.write(&[0x3d, 0xc0, 0x6b, 0x80, 0x00, 0x32, 0x01]), STATUS_LD_WRITE.value());
    assert_eq!(k.one_piu(), vec![0x3d, 0xc0, 0xeb, 0x80, 0x00, 0x32]);
    assert_eq!(k.ws.borrow().session(k.conn, 0xc0), LuState::None);
}

#[test]
fn row_10_dactlu_is_answered_and_marks_the_session_down() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    assert_eq!(k.write(&[0x3d, 0x40, 0x6b, 0x80, 0x00, 0x0e]), STATUS_LD_WRITE.value());
    assert_eq!(k.one_piu(), vec![0x3d, 0x40, 0xeb, 0x80, 0x00, 0x0e]);
    assert_eq!(k.ws.borrow().session(k.conn, 0x40), LuState::None);
}

#[test]
fn row_8b_the_message_waiting_indicator_gets_a_bare_rsp_and_arms_nothing() {
    // Past Sign On, OS/400 sends `3d c0 4b 80 00 c9 00 00 00 05`, the
    // message-waiting indicator; the bare `3d c0 cb 80 00` is the whole answer.
    let mut k = Kit::new();
    k.session_up(k.conn);
    let mwi = vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x00, 0x00, 0x05];
    assert_eq!(k.write(&mwi), STATUS_LD_WRITE.value());
    let pius = k.pius();
    assert_eq!(pius, vec![vec![0x3d, 0xc0, 0xcb, 0x80, 0x00]], "the bare +RSP and nothing else");
    assert!(!k.ws.borrow().stations()[0].read_armed, "an indicator arms no read");
}

#[test]
fn row_9b_the_type_b_station_down_is_a_12_byte_block_naming_the_id() {
    // OS/400's console takeover on a type-B re-IPL sends `00 0c 0c 0b
    // 00000000 <station id>` -- no [station+0x298] word.  The controller
    // resolves the station by its id.
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&[0x3d, 0xc0, 0x6b, 0x80, 0x00, 0x32, 0x01]);
    k.write(&[0x3d, 0x40, 0x6b, 0x80, 0x00, 0x0e]);
    let mut down = vec![0u8; 12];
    down[0x00..0x02].copy_from_slice(&0x000cu16.to_be_bytes());
    down[0x02..0x04].copy_from_slice(&code::STATION_DOWN.to_be_bytes());
    down[0x08..0x0c].copy_from_slice(&k.stnid.to_be_bytes());
    let a = k.b.ring(k.conn, &down, &[], &[]);
    assert_eq!(a.completed(), STATUS_STATION_DOWN.value());
}

#[test]
fn row_11_a_new_connection_gets_a_fresh_session_table_and_the_same_bytes() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    // OS/400's vary-on of QCONSOLE: connection 9, key 0x1c00a.  UNBIND and
    // DACTLU tear the first session down, two 0x0c0b follow, and the new
    // connection starts from NONE with no LUCB anywhere.
    k.write(&[0x3d, 0xc0, 0x6b, 0x80, 0x00, 0x32, 0x01]);
    k.write(&[0x3d, 0x40, 0x6b, 0x80, 0x00, 0x0e]);
    let down = station_block(code::STATION_DOWN, k.stnid, 1);
    let a = k.b.ring(k.conn, &down, &[0, 0], &[]);
    assert_eq!(a.completed(), STATUS_STATION_DOWN.value());
    k.pius();

    let conn2 = k.b.open(ServiceSelector::WORKSTATION, 0x0001_c00a);
    assert_ne!(conn2, k.conn);
    let up = station_block(code::STATION_UP, 0xffff_ffff, 1);
    k.b.ring(conn2, &up, &[0, 0], &[]);
    assert_eq!(k.ws.borrow().session(conn2, 0x40), LuState::None, "a fresh table");

    k.write_on(conn2, &actlu(0x40));
    k.write_on(conn2, &bind(0xc0));
    let mut want_bind = vec![0x3d, 0xc0, 0xeb, 0x80, 0x00];
    want_bind.extend_from_slice(&BIND_RU);
    assert_eq!(
        k.pius(),
        vec![
            vec![0x3d, 0x40, 0xeb, 0x80, 0x00, 0x0d, 0x01, 0x01, 0x00, 0x84, 0x80, 0x00, 0x00],
            want_bind,
        ]
    );
    assert_eq!(k.ws.borrow().session(conn2, 0xc0), LuState::Bound);
    // The first connection's table is untouched and still down.
    assert_eq!(k.ws.borrow().session(k.conn, 0xc0), LuState::None);
}

// ============================================== the rules around the table

#[test]
fn the_state_machine_refuses_a_bind_before_an_actlu() {
    let mut k = Kit::new();
    let why = k.write_halts(&bind(0xc0));
    assert!(why.contains("before its SSCP-LU sibling"), "{why}");
    assert!(why.contains("0x40"), "{why}");
    assert_eq!(k.ws.borrow().session(k.conn, 0xc0), LuState::None);
    assert!(k.pius().is_empty(), "nothing is answered");
}

#[test]
fn a_record_is_not_delivered_while_no_read_is_armed() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    // A definite-response status screen: the install paints ~10 a second and
    // none of them arms a read.
    k.write(&fmd(0xc0, 0x80, 0x00, &PANEL));
    k.advance(50_000);
    k.pius();
    assert!(!k.ws.borrow().stations()[0].read_armed);

    k.screen.borrow_mut().input = Some(Inbound { row: 1, col: 1, aid: aid::ENTER, fields: vec![] });
    k.advance(200_000);
    assert!(
        k.pius().is_empty(),
        "a record delivered with no read outstanding is dropped silently by the guest, so we never \
         send one"
    );
    assert!(k.screen.borrow().input.is_some(), "and the record is still waiting");
}

#[test]
fn the_th_is_echoed_rather_than_declared() {
    // The request's own LSID is echoed: a telnet-attached display's ACTLU
    // arrives on LSID 0x41 and its +RSP must carry 0x41; a declared TH would
    // have answered 0x40.
    let mut k = Kit::new();
    assert_eq!(k.write(&actlu(0x41)), STATUS_LD_WRITE.value());
    let rsp = k.one_piu();
    assert_eq!(rsp[1], 0x41, "the response carries the request's LSID, not a declared one");
    assert_eq!(
        rsp,
        vec![0x3d, 0x41, 0xeb, 0x80, 0x00, 0x0d, 0x01, 0x01, 0x00, 0x84, 0xa0, 0x00, 0x00],
        "no device is attached at LU 1: the LU is reported unable to process RUs"
    );
    assert_eq!(k.ws.borrow().session(k.conn, 0x41), LuState::Activated);
    // And the LU-LU sibling of LU 1 is 0xc1, not 0xc0.
    let why = k.write_halts(&bind(0xc0));
    assert!(why.contains("sibling 0x40"), "{why}");
}

#[test]
fn a_piu_that_matches_no_row_halts_with_its_bytes() {
    // Never answer what is not decoded.
    let mut k = Kit::new();
    k.session_up(k.conn);
    // ACTPU: accepted by the guest's ACTLU arm, never seen, not built.
    let why = k.write_halts(&[0x3d, 0x40, 0x6b, 0x80, 0x00, 0x11]);
    assert!(why.contains("ACTPU"), "{why}");
    // An expedited c9 RU that is neither the retract (c9 00 01 00 00) nor the
    // message-waiting indicator (c9 00 00 00 xx): it halts with its bytes.
    let why = k.write_halts(&[0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x02, 0x00, 0x00]);
    assert!(why.contains("neither the retract"), "{why}");
    assert!(why.contains("c9 00 02 00 00"), "the halt names the bytes: {why}");
}

#[test]
fn the_controller_composes_the_piu_and_the_bus_addresses_it() {
    // The controller leaves both addressing words zero because neither is its
    // business, and the BUS fills them -- the token from its own IOMMU window
    // (the guest's I/O address pool is that same TCE table, eyecatcher "TCE
    // TABLE START 0/15"), the router key from its own connection table.
    let mut k = Kit::new();
    k.write(&actlu(0x40));

    let rec = k
        .b
        .sink
        .events
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::Posted { kind, record, .. } if *kind == "inbound" => Some(record.clone()),
            _ => None,
        })
        .expect("no inbound record was posted");
    assert_eq!(rec[0x09], 0xc0, "the BTM message class");
    assert_eq!(rec[0x0f], 0x81, "the server-opstart message type");
    let mlen = u16::from_be_bytes([rec[0x0d], rec[0x0e]]) as usize;
    assert_eq!(mlen, workstation::buffer_len(13), "the buffer length the walk ends on");

    // The bus supplied both addressing words.
    let token = u32::from_be_bytes([rec[0x10], rec[0x11], rec[0x12], rec[0x13]]);
    assert_ne!(token, 0, "the bus names a page of its own window");
    assert_eq!(token & 0xfff, 0, "the token is an entry index shifted by 12, offset 0 in the page");
    let key = u32::from_be_bytes([rec[0x14], rec[0x15], rec[0x16], rec[0x17]]);
    assert_eq!(key, 0x0001_c003, "the router key is the connection's LOCAL token from its open block");

    // ...and the controller still composed the buffer whole, knowing nothing of
    // either.
    let bufs = k.ws.borrow_mut().take_buffers();
    assert_eq!(bufs.len(), 1);
    let b = &bufs[0].bytes;
    assert_eq!(b.len(), mlen);
    assert_eq!(&b[0x00..0x02], &[0x10, 0x00], "the buffer's own declared total length");
    assert_eq!(&b[0x1e..0x20], &[0x4d, 0x10], "the command halfword the guest's receive dispatches on");
    assert_eq!(&b[0x26..0x28], &[0x00, 0x01], "the port index");
}

#[test]
fn every_declaration_carries_a_non_empty_source() {
    let d = workstation::declarations();
    assert!(d.len() >= 19, "{} declarations", d.len());
    for (name, value, source) in &d {
        assert!(!source.is_empty(), "{name} = {value} has no source");
        assert!(source.len() > 20, "{name}'s source does not say where the value comes from: {source}");
    }
    // The two the report must show with their caveat: the error arm the other status takes
    // (and what it logs), an id adopted.
    let up = d.iter().find(|(n, _, _)| *n == "WS_STATUS_STATION_UP").unwrap();
    assert!(up.2.contains("error arm") && up.2.contains("B600FDC0"), "{}", up.2);
    let id = d.iter().find(|(n, _, _)| *n == "WS_STATION_ID").unwrap();
    assert!(id.2.contains("adopts"), "{}", id.2);
}

#[test]
fn a_status_screen_repainted_mid_read_does_not_take_the_read_away() {
    // The guest's read-pending bit is STICKY: a write-read sets it and only the
    // read's response or a retract clears it.  An install paints a
    // definite-response status screen about ten times a second while a read is
    // outstanding, and none of them may lose it — so the outstanding-read state
    // is the CONTROLLER's, not `Display::read_armed()`, which reports only what
    // the LAST WRITE asked for.
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();
    assert!(k.ws.borrow().stations()[0].read_armed);

    for _ in 0..10 {
        k.write(&fmd(0xc0, 0x80, 0x00, &PANEL));
    }
    k.advance(200_000);
    assert_eq!(k.pius().len(), 10, "each status screen gets its own +RSP");
    // The device now reports nothing pending — the last write asked for
    // nothing — and the controller still holds the read.
    assert_eq!(k.screen.borrow().pending, None);
    assert!(
        k.ws.borrow().stations()[0].read_armed,
        "ten status repaints must not take the outstanding read away"
    );

    k.screen.borrow_mut().input = Some(Inbound { row: 1, col: 1, aid: aid::ENTER, fields: vec![] });
    k.advance(200_000);
    assert_eq!(k.one_piu(), vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x01, 0x01, 0xf1]);
}

#[test]
fn the_activate_command_is_not_this_controllers_and_halts_by_name() {
    // 0x0aa3 arrives on connection 1, selector 0x0005/0x0005, twice, before
    // the workstation connection opens.
    let mut k = Kit::new();
    let why = k.b.ring(k.conn, &activate_block(), &[], &[]).halted().to_string();
    assert!(why.contains("IOP_CONTROL"), "{why}");
    assert!(why.contains("0x0aa3"), "{why}");
}

#[test]
fn the_controller_serves_the_measured_workstation_selector_alone() {
    use solstice_bus::ioa::Ioa;
    let ws = WorkstationIoa::new().with_station(1);
    assert!(ws.accepts(ServiceSelector::WORKSTATION));
    assert!(!ws.accepts(ServiceSelector::STORAGE_DISK));
    assert!(
        !ws.accepts(ServiceSelector::IOP_CONTROL),
        "0x0aa3's connection belongs to whatever serves IOP_CONTROL, not to the 2746"
    );
    assert!(ws.name().contains("2746"));
}

#[test]
fn the_service_tools_connection_to_the_console_activation_is_the_workstation_controllers() {
    // The service tools (an IPL type C) open their twinax connection with the IOP's own
    // 0x0005/0x0005 pair, naming activation 0 -- the console's, answered with no id -- where
    // the IOP's own connection names 0xffffffff; then they send the station up on it.
    use solstice_iop::declarations::{Resource, Topology};
    use solstice_iop::IopControlIoa;
    let control = IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_0000, "6756", "", "")]));
    let mut b = Bench::new(Box::new(control));
    let (shared, _ws) = Shared::new(WorkstationIoa::new().with_station(1));
    b.bus.units[0].ioas.push(Box::new(shared));
    let iop = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
    let tools = b.open_to(ServiceSelector::IOP_CONTROL, 0, 0x0001_c004);
    assert_ne!(iop, tools);
    let a = b.ring(tools, &station_block(code::STATION_UP, 0xffff_ffff, 1), &[0, 0], &[]);
    assert_eq!(a.completed(), STATUS_STATION_UP.value());
    // The IOP's own connection is still the IOP control's: a station up there is not decoded.
    let why = b.ring(iop, &station_block(code::STATION_UP, 0xffff_ffff, 1), &[0, 0], &[]).halted().to_string();
    assert!(why.contains("IOP control"), "{why}");
}

#[test]
fn an_open_to_the_console_activation_does_not_start_the_iop_over_and_a_short_open_block_names_none() {
    use solstice_iop::declarations::{Resource, Topology};
    use solstice_iop::IopControlIoa;
    let control = IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_0000, "6756", "", "")]));
    let mut b = Bench::new(Box::new(control));
    let (shared, _ws) = Shared::new(WorkstationIoa::new().with_station(1));
    b.bus.units[0].ioas.push(Box::new(shared));
    b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
    assert_eq!(b.bus.units[0].control_opens, 1);
    // The service tools' open to the console's activation is not the IOP's own opened again:
    // the controllers keep what the commands before it set up.
    let tools = b.open_to(ServiceSelector::IOP_CONTROL, 0, 0x0001_c004);
    assert_eq!(b.bus.units[0].control_opens, 1);
    assert_eq!(b.ring(tools, &station_block(code::STATION_UP, 0xffff_ffff, 1), &[0, 0], &[]).completed(), STATUS_STATION_UP.value());
    let again = b.open_to(ServiceSelector::IOP_CONTROL, 0, 0x0001_c005);
    assert_eq!(b.bus.units[0].control_opens, 1, "a second open to the activation starts nothing over");
    assert!(b.bus.units[0].conns.by_local(0x0001_c004).is_some(), "the first connection is kept");
    assert_ne!(again, tools);
    // A block too short to name an activation names none: it is the IOP's own open, counted,
    // and its connection is the IOP control's.
    let mut blk = vec![0u8; 0x0e];
    blk[0x00..0x02].copy_from_slice(&0x000eu16.to_be_bytes());
    blk[0x02..0x04].copy_from_slice(&0x0100u16.to_be_bytes());
    blk[0x04..0x08].copy_from_slice(&0x0001_c006u32.to_be_bytes());
    blk[0x08..0x0a].copy_from_slice(&ServiceSelector::IOP_CONTROL.service.to_be_bytes());
    blk[0x0a..0x0c].copy_from_slice(&ServiceSelector::IOP_CONTROL.qualifier.to_be_bytes());
    b.ring(0xffff_ffff, &blk, &[], &[]);
    assert_eq!(b.bus.units[0].control_opens, 2, "the IOP's own connection opened again");
    let short = b.bus.units[0].conns.by_local(0x0001_c006).expect("the short open opened a connection").id;
    let why = b.ring(short, &station_block(code::STATION_UP, 0xffff_ffff, 1), &[0, 0], &[]).halted().to_string();
    assert!(why.contains("IOP control"), "{why}");
}

// ================================================== the held keystroke
//
// A record is bound to the read that armed it; it outlives neither that read,
// nor the station, nor the session.  Held past a retract, an operator's key
// would ride a station-down and an UNBIND/BIND and answer the next session's
// first read (SIGN ON) -- "Function key not allowed" on the operator's
// screen.

#[test]
fn a_retract_discards_the_record_queued_against_the_read_it_takes_back() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.armed_with_a_keystroke();

    let retract = vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x01, 0x00, 0x00];
    assert_eq!(k.write(&retract), STATUS_LD_WRITE.value());
    assert_eq!(
        k.screen.borrow().input,
        None,
        "the retract took the read back, so the record that answered it is GONE -- held, it is \
         delivered to whatever read comes next, possibly across an UNBIND/BIND"
    );
    // ...and it is said out loud, twice: once in the controller's own voice
    // with the bytes, once as the structured line the console side reads.
    let said = k.trace_with("DISCARDED");
    assert!(said.contains("01 01 3c"), "the record's bytes are named: {said}");
    assert!(said.contains("the read was retracted"), "with the reason: {said}");
    let structured = k.discards();
    assert_eq!(structured, vec![("the read was retracted".to_string(), 1)], "{structured:?}");

    // The wire is unchanged: +RSP and the one no-input record.
    k.advance(200_000);
    assert_eq!(
        k.pius(),
        vec![
            vec![0x3d, 0xc0, 0xcb, 0x80, 0x00],
            vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x01, 0x01, 0x00],
        ],
        "the discard changes nothing the host sees for the retract itself"
    );

    // And the next panel's read is answered by the next keystroke, not by the
    // one the retract killed -- the whole point.
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(200_000);
    assert!(k.pius().is_empty(), "no stale record rides the new read");
}

#[test]
fn a_keystroke_with_no_read_queued_is_kept_pending_and_a_later_read_services_it() {
    // SA21-9247-06 2-119: an aid key pressed with the keyboard unlocked LOCKS IT
    // and the aid "is kept pending until the controller receives a Read command".
    let mut k = Kit::new();
    k.session_up(k.conn);
    // A definite-response status screen: the install paints ~10 a second and none of them arms
    // a read.  `PANEL` is Clear Unit + a Write To Display whose CC2 is 0x18 -- an UNLOCK.
    k.write(&fmd(0xc0, 0x80, 0x00, &PANEL));
    k.advance(50_000);
    k.pius();
    assert!(!k.ws.borrow().stations()[0].read_armed);

    let f12 = Inbound { row: 1, col: 1, aid: aid::function_key(12).unwrap(), fields: vec![] };
    assert_eq!(
        k.ws.borrow_mut().push_input(1, f12.clone()),
        InputOutcome::HeldPendingAid,
        "no read is queued, so the aid is kept pending at the station (2-119)"
    );
    assert_eq!(k.screen.borrow().input, None, "and it is NOT queued at the display yet");

    // A BARE read -- no Clear Unit, no unlocking write -- services it, and the aid reaches the
    // host "in the normal FM LU-LU flow".  (The narration reaches the trace at the controller's
    // next callout: a keystroke arrives out of band, between them.)
    k.write(&fmd(0xc0, 0x90, 0x20, &[0x04, 0x52, 0x00, 0x00]));
    k.advance(200_000);
    assert!(k.trace_with("KEPT PENDING").contains("01 01 3c"), "the held record's bytes are named");
    assert!(k.trace_with("SERVICED by this read").contains("01 01 3c"));
    //  and it reaches the host as an ordinary inbound data request: the controller handed it to
    //  the station, the station's take_input gave it back, and the data-request framing
    //  carries it.
    let _ = f12;
    assert_eq!(
        k.pius(),
        vec![vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x01, 0x01, 0x3c]],
        "the pending aid goes to the host in the normal FM LU-LU flow (2-119)"
    );
}

#[test]
fn a_repaint_clears_a_pending_aid_before_its_read_could_service_it() {
    // SA21-9247-06 2-36 (Clear Unit: "Any Aid request, not already serviced, is cleared") and
    // 2-40 note 2e (a CC2 0x08 unlock "Clears all unserviced aid requests").  `panel_with`
    // carries BOTH and then a read, in that order -- so the aid is gone before the read arms,
    // and no stale record rides a new read.
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x80, 0x00, &PANEL));
    k.advance(50_000);
    k.pius();
    let f12 = Inbound { row: 1, col: 1, aid: aid::function_key(12).unwrap(), fields: vec![] };
    assert_eq!(k.ws.borrow_mut().push_input(1, f12), InputOutcome::HeldPendingAid);

    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(200_000);
    assert_eq!(k.screen.borrow().input, None, "the pending aid was cleared, not delivered");
    assert!(k.trace_with("CLEARED by").contains("Clear Unit"));
    assert!(k.pius().is_empty(), "no stale record rides the new read");
}

#[test]
fn a_second_aid_while_one_is_pending_is_refused_because_the_keyboard_is_locked() {
    // 2-119: "These keys are not operational when the keyboard is locked" -- and pressing the
    // first one is what locked it.  One pending aid at a time.
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x80, 0x00, &PANEL));
    k.advance(50_000);
    k.pius();
    let f12 = Inbound { row: 1, col: 1, aid: aid::function_key(12).unwrap(), fields: vec![] };
    assert_eq!(k.ws.borrow_mut().push_input(1, f12.clone()), InputOutcome::HeldPendingAid);
    assert_eq!(
        k.ws.borrow_mut().push_input(1, f12),
        InputOutcome::KeyboardLocked,
        "the first aid locked the keyboard; the second is not operational"
    );
    //  drain the controller's notes through its next callout
    k.write(&fmd(0xc0, 0x90, 0x20, &[0x04, 0x52, 0x00, 0x00]));
    k.advance(200_000);
    assert!(k.trace_with("an aid is already pending").contains("01 01 3c"));
}

#[test]
fn a_station_down_discards_what_is_pending_at_the_station() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.armed_with_a_keystroke();

    // A station-down after a sense-`1001` failure reaches the controller as the
    // 12-byte `0x0c0b`.
    let a = k.b.ring(k.conn, &station_block(code::STATION_DOWN, k.stnid, 1), &[0, 0], &[]);
    assert_eq!(a.completed(), STATUS_STATION_DOWN.value());
    assert_eq!(k.screen.borrow().input, None, "a station that goes down keeps nothing pending");
    assert!(!k.ws.borrow().stations()[0].up);
    let said = k.trace_with("DISCARDED");
    assert!(said.contains("the station went down"), "{said}");
    assert_eq!(k.discards().first().map(|d| d.1), Some(1), "{:?}", k.discards());
}

#[test]
fn an_unbind_discards_what_the_old_session_was_holding() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.armed_with_a_keystroke();

    // UNBIND on the LU-LU session.  A re-BIND is a NEW session, not a
    // continuation.
    let unbind = vec![0x3d, 0xc0, 0x6b, 0x80, 0x00, 0x32];
    assert_eq!(k.write(&unbind), STATUS_LD_WRITE.value());
    assert_eq!(k.ws.borrow().session(k.conn, 0xc0), LuState::None);
    assert_eq!(k.screen.borrow().input, None, "the record does not survive the session");
    assert!(!k.ws.borrow().stations()[0].read_armed, "nor does the read");
    let said = k.trace_with("DISCARDED");
    assert!(said.contains("the session was UNBOUND"), "{said}");

    // Re-BIND and paint SIGN ON's read: it must go unanswered by the old
    // session's key.
    assert_eq!(k.write(&bind(0xc0)), STATUS_LD_WRITE.value());
    k.pius();
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(200_000);
    assert!(
        k.pius().is_empty(),
        "the new session's first read is NOT answered by a key pressed at the old one"
    );
}

#[test]
fn the_keyboard_lock_is_modelled_from_the_control_bytes_and_from_the_aid_key() {
    // SA21-9247-06: 2-119 "these keys are not operational when the keyboard is locked", and
    // an operational one LOCKS it; 2-40 note 2, only CC2 bit 4 (0x08) unlocks; 2-39, CC1
    // bits 0-2 lock for every value but 000.
    //
    // Observed by default: `kbd_lock_enforce` decides whether a record that arrives locked
    // is refused, and the count is what says whether enforcing is safe.
    let mut k = Kit::new();
    k.session_up(k.conn);

    // PANEL's write is `04 11 00 18` -- CC1 000 (no lock), CC2 0x08 (unlock).
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();
    assert!(!k.ws.borrow().stations()[0].kbd_locked, "the write unlocked it");

    // The aid key locks it (2-119), and the record is still delivered.
    let f12 = Inbound { row: 1, col: 1, aid: aid::function_key(12).unwrap(), fields: vec![] };
    assert_eq!(k.ws.borrow_mut().push_input(1, f12.clone()), InputOutcome::Accepted);
    assert!(k.ws.borrow().stations()[0].kbd_locked, "pressing an operational aid key locks it");

    // A second record arrives while locked: COUNTED, and still delivered with the switch off.
    assert_eq!(k.ws.borrow_mut().push_input(1, f12.clone()), InputOutcome::Accepted);
    assert_eq!(k.ws.borrow().kbd_lock_state().1, 1, "counted, not refused (the lock not enforced)");

    // An unlocking write puts it back (2-40 note 2), and the transition is narrated.
    k.write(&fmd(0xc0, 0x80, 0x00, &PANEL));
    k.advance(50_000);
    k.pius();
    assert!(!k.ws.borrow().stations()[0].kbd_locked, "CC2 0x08 unlocks (2-40 note 2)");
    assert!(k.trace_with("the keyboard is now UNLOCKED").contains("2-39/2-40"));

    // And a write whose CC1 asks for a lock locks it with no keystroke at all (2-39).
    k.write(&fmd(0xc0, 0x80, 0x00, &[0x04, 0x40, 0x04, 0x11, 0x20, 0x00, 0xc1]));
    k.advance(50_000);
    k.pius();
    assert!(k.ws.borrow().stations()[0].kbd_locked, "CC1 0x20 locks (2-39)");
    assert!(k.trace_with("the keyboard is now LOCKED").contains("2-39/2-40"));
}

#[test]
fn the_keyboard_lock_never_overrides_an_armed_read() {
    // The enforcing arm must not refuse a legitimate keystroke into an ARMED read: OS/400
    // arms reads without the unlock bit -- the "Delete Licensed Programs" panel is
    // `04 40 | 04 11 00 00`, Clear Unit then a Write To Display whose CC2 is ZERO, and it
    // ends in a read.  A read being armed is the host asking for input, whatever the
    // control bytes last said, so the lock may never override one.
    let mut k = Kit::with_policy(|ioa| {
        ioa.with_retract_answer(RetractAnswer::Record).with_rh_only_arms(false).with_kbd_lock(true)
    });
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();

    let f12 = Inbound { row: 1, col: 1, aid: aid::function_key(12).unwrap(), fields: vec![] };
    assert_eq!(k.ws.borrow_mut().push_input(1, f12.clone()), InputOutcome::Accepted, "unlocked");
    assert!(k.ws.borrow().stations()[0].kbd_locked, "and pressing it locked the keyboard");
    k.advance(200_000);        // let that record go to the host, which takes the read away
    k.pius();

    // An OS/400 panel: Clear Unit + a WTD with CC2 = 0x00 (no unlock), ending in a read.
    k.write(&fmd(0xc0, 0x90, 0x20, &[0x04, 0x40, 0x04, 0x11, 0x00, 0x00, 0xc1, 0x04, 0x52, 0x00, 0x00]));
    k.advance(50_000);
    k.pius();
    assert!(k.ws.borrow().stations()[0].kbd_locked, "nothing unlocked it -- the model still says locked");
    assert!(k.ws.borrow().stations()[0].read_armed, "but the host armed a read: it wants input");
    assert_eq!(
        k.ws.borrow_mut().push_input(1, f12),
        InputOutcome::Accepted,
        "an armed read is the host's invitation and the lock never overrides it (the refusal \
         this asserts against is the one that hit the operator's LPP install)"
    );
    assert_eq!(k.ws.borrow().kbd_lock_state().1, 1, "still COUNTED, so the model stays measurable");
}

#[test]
fn with_the_lock_enforced_a_locked_keyboard_refuses_when_nothing_is_armed() {
    let mut k = Kit::with_policy(|ioa| {
        ioa.with_retract_answer(RetractAnswer::Record).with_rh_only_arms(false).with_kbd_lock(true)
    });
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();
    let f12 = Inbound { row: 1, col: 1, aid: aid::function_key(12).unwrap(), fields: vec![] };
    assert_eq!(k.ws.borrow_mut().push_input(1, f12.clone()), InputOutcome::Accepted, "unlocked");

    // A status screen with no read: nothing armed, and the keyboard still locked from the aid.
    k.write(&fmd(0xc0, 0x80, 0x00, &[0x04, 0x11, 0x00, 0x00, 0xc1]));
    k.advance(50_000);
    k.pius();
    assert_eq!(
        k.ws.borrow_mut().push_input(1, f12),
        InputOutcome::KeyboardLocked,
        "2-119, and with nothing armed there is no invitation to override it"
    );
    k.write(&fmd(0xc0, 0x90, 0x20, &[0x04, 0x52, 0x00, 0x00]));
    k.advance(200_000);
    assert!(k.trace_with("lock enforced").contains("LOCKED since step"));
}

// ============================================ Attn and Sys Req (SA21-9247-06)

/// A key comes from the transport with no command of its own, so it is due at the
/// controller's LAST step + `INPUT_DELAY` -- and `Bench::ring` settles 100,000 steps
/// past the bench's clock.  Advance beyond both.
const KEY_SETTLE: u64 = 300_000;

/// The Attn key's Signal, byte for byte: SA21-9247-06 2-33 (`c9` + `00010001`,
/// "Request to send (Attn key pressed on the display station)") on the LU-LU
/// EXPEDITED flow, RH `4b 80 00` -- DR1, the RH the host's own Signal arrives with.
/// 1-25: "the keyboard can either be locked or unlocked", so it goes with no read
/// armed and nothing typed.
#[test]
fn attn_sends_the_request_to_send_signal_on_the_lu_lu_expedited_flow() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    assert!(!k.ws.borrow().stations()[0].read_armed, "no read armed: the keyboard-locked case");
    assert_eq!(k.ws.borrow_mut().push_key(1, HostKey::Attn), KeyOutcome::SignalQueued);
    k.advance(KEY_SETTLE);
    assert_eq!(k.one_piu(), vec![0x3d, 0xc0, 0x4b, 0x80, 0x00, 0xc9, 0x00, 0x01, 0x00, 0x01]);
    // The host's +RSP to it is consumed, narrated, and answered with nothing.
    assert_eq!(k.write(&[0x3d, 0xc0, 0xcb, 0x80, 0x00]), STATUS_LD_WRITE.value());
    assert!(k.pius().is_empty());
    k.trace_with("host response consumed on LSID 0xc0");
}

#[test]
fn attn_before_a_bind_is_not_operational_and_sends_nothing() {
    let mut k = Kit::new();
    assert_eq!(k.write(&actlu(0x40)), STATUS_LD_WRITE.value());
    k.pius();
    let got = k.ws.borrow_mut().push_key(1, HostKey::Attn);
    assert!(matches!(got, KeyOutcome::Refused(_)), "{got:?}");
    k.advance(KEY_SETTLE);
    assert!(k.pius().is_empty());
    k.trace_with("NOT operational");
}

/// Sys Req then Enter: the station opens its error line (a repaint the transport
/// sends the client), and Enter sends the keyed text on the SS-LU flow --
/// SA21-9247-06 Figure 1-13, FMD, unformatted, RQD, no CD: `3c 40 | 03 80 00 |
/// <text>` -- with no cursor address and no aid (2-127).  The line then closes.
#[test]
fn sys_req_then_enter_sends_the_keyed_message_on_the_ss_lu_flow() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    assert_eq!(k.ws.borrow_mut().push_key(1, HostKey::SysReq), KeyOutcome::SystemRequestLine);
    assert!(k.screen.borrow().sysreq, "the display is in the state");
    assert!(k.ws.borrow().stations()[0].in_system_request());
    k.advance(10);
    assert_eq!(k.repaints(), 1);
    assert_eq!(
        k.ws.borrow_mut().push_key(1, HostKey::SysReq),
        KeyOutcome::Refused("the station is already in the system request state".into())
    );
    // The client's Read MDT answer: cursor, Enter, the line's field at (24, 2) with "6".
    let enter = Inbound { row: 24, col: 3, aid: aid::ENTER, fields: vec![0x11, 24, 2, 0xf6, 0x00, 0x00] };
    assert_eq!(k.ws.borrow_mut().push_input(1, enter), InputOutcome::SystemRequestSent);
    assert!(!k.screen.borrow().sysreq, "the error line is restored");
    assert!(k.screen.borrow().input.is_none(), "the message is not an operator record");
    k.advance(KEY_SETTLE);
    assert_eq!(k.one_piu(), vec![0x3c, 0x40, 0x03, 0x80, 0x00, 0xf6], "trailing nulls stripped");
    assert!(!k.ws.borrow().stations()[0].in_system_request());
}

#[test]
fn sys_req_with_nothing_keyed_sends_an_empty_message() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.ws.borrow_mut().push_key(1, HostKey::SysReq);
    let enter = Inbound { row: 24, col: 2, aid: aid::ENTER, fields: vec![] };
    assert_eq!(k.ws.borrow_mut().push_input(1, enter), InputOutcome::SystemRequestSent);
    k.advance(KEY_SETTLE);
    assert_eq!(k.one_piu(), vec![0x3c, 0x40, 0x03, 0x80, 0x00]);
}

#[test]
fn another_key_in_the_system_request_state_ends_it_and_sends_nothing() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.ws.borrow_mut().push_key(1, HostKey::SysReq);
    let f3 = Inbound { row: 24, col: 2, aid: aid::function_key(3).unwrap(), fields: vec![] };
    assert_eq!(k.ws.borrow_mut().push_input(1, f3), InputOutcome::SystemRequestCancelled);
    assert!(!k.screen.borrow().sysreq);
    k.advance(KEY_SETTLE);
    assert!(k.pius().is_empty());
}

#[test]
fn sys_req_needs_an_activated_ss_lu_session() {
    let k = Kit::new();
    let got = k.ws.borrow_mut().push_key(1, HostKey::SysReq);
    assert!(matches!(got, KeyOutcome::Refused(ref w) if w.contains("SS-LU")), "{got:?}");
    assert!(!k.screen.borrow().sysreq, "the display never entered the state");
}

/// A host write in the state: the manual rejects a Write To Display there (2-13)
/// and this model ends the state instead, says so, applies the write and repaints.
#[test]
fn a_host_write_in_the_system_request_state_ends_it_says_so_and_repaints() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.ws.borrow_mut().push_key(1, HostKey::SysReq);
    k.write(&fmd(0xc0, 0x80, 0x00, &[0x04, 0x11, 0x00, 0x00, 0xc1]));
    assert!(!k.ws.borrow().stations()[0].in_system_request());
    assert!(!k.screen.borrow().sysreq);
    assert_eq!(k.screen.borrow().writes.last().unwrap(), &vec![0x04, 0x11, 0x00, 0x00, 0xc1]);
    k.trace_with("NOT modelled");
    assert_eq!(k.repaints(), 2, "one when the line opened, one after the write that closed it");
    // A Clear Unit is the manual's own rule.
    k.ws.borrow_mut().push_key(1, HostKey::SysReq);
    k.write(&fmd(0xc0, 0x80, 0x00, &[0x04, 0x40, 0x04, 0x11, 0x00, 0x00]));
    k.trace_with("which clears the state (SA21-9247-06 2-9");
}

/// SA21-9247-06 2-127: "Any replies sent on the SS-LU (FMD) session are posted
/// on the error line".  +RSP, posted, repainted -- never a halt.
#[test]
fn a_host_message_on_the_ss_lu_flow_is_answered_and_posted_on_the_error_line() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    let msg = vec![0x3c, 0x40, 0x03, 0x80, 0x00, 0xc8, 0xc9];
    assert_eq!(k.write(&msg), STATUS_LD_WRITE.value());
    assert_eq!(k.pius(), vec![vec![0x3c, 0x40, 0x83, 0x80, 0x00]], "the +RSP, TH echoed");
    assert_eq!(k.screen.borrow().posted, vec![vec![0xc8, 0xc9]]);
    k.trace_with("a host message on the SS-LU flow");
    assert_eq!(k.repaints(), 1);
}

/// A 24 × 80 station REJECTS Clear Unit Alternate (SA21-9247-06 2-10, sense
/// `10030101`), and the controller carries that to the host as the negative
/// response: the system learns its write was not applied.  The station is a real
/// `Display5250`, so the rejection is the driver's own.
#[test]
fn a_clear_unit_alternate_to_a_24_by_80_station_is_answered_with_a_negative_response() {
    let station = Display5250::declared("3179", "002").unwrap();
    let mut k = Kit::with_display(
        |ioa| ioa.with_retract_answer(RetractAnswer::Record).with_rh_only_arms(false),
        Box::new(station),
        Rc::new(RefCell::new(Screen::default())),
    );
    k.session_up(k.conn);
    // The control: an ordinary panel is applied, and the RQE write is answered with nothing.
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &PANEL)), STATUS_LD_WRITE.value());
    k.advance(50_000);
    assert!(k.pius().is_empty());
    assert_eq!(
        k.write(&fmd(0xc0, 0x90, 0x20, &[0x04, 0x20, 0x00, 0x04, 0x11, 0x00, 0x18, 0xc1])),
        STATUS_LD_WRITE.value()
    );
    k.advance(200_000);
    assert_eq!(
        k.one_piu(),
        vec![0x3c, 0xc0, 0x87, 0x90, 0x00, 0x10, 0x03, 0x01, 0x01, 0x04, 0x20, 0x00],
        "the -RSP: sense 10030101, then the RU's first three bytes"
    );
    let why = k.trace_with("the display REJECTED this write");
    assert!(why.contains("3179-2"), "the trace names the station's type and model: {why}");
    assert!(why.contains("04 20"), "the command: {why}");
    let rejected = k.rejections();
    assert_eq!(rejected.len(), 1, "{rejected:?}");
    assert_eq!(rejected[0].1, 0x1003_0101);
    let screen = k.ws.borrow().display_render(1, 0).unwrap().rows;
    assert_eq!((screen.len(), screen[0].chars().count()), (24, 80), "the station is still 24 x 80");
    assert_eq!(&screen[0][..2], "AB", "and still shows the panel before the rejected write");

    // A 27 x 132 station takes the same write.
    let mut k = Kit::with_display(
        |ioa| ioa.with_retract_answer(RetractAnswer::Record).with_rh_only_arms(false),
        Box::new(Display5250::default()),
        Rc::new(RefCell::new(Screen::default())),
    );
    k.session_up(k.conn);
    assert_eq!(
        k.write(&fmd(0xc0, 0x90, 0x20, &[0x04, 0x20, 0x00, 0x04, 0x11, 0x00, 0x18, 0xc1])),
        STATUS_LD_WRITE.value()
    );
    let screen = k.ws.borrow().display_render(1, 0).unwrap().rows;
    assert_eq!((screen.len(), screen[0].chars().count()), (27, 132), "the 3477-FC is wide now");
}

/// Every transition that can change whether the host can write the station is one typed
/// `ConsoleEvent::Availability`, in order, narrated, carrying the station's "system available"
/// state after it: up, with an LU-LU session bound.  The console side reads it to know when to
/// show a client "System not available".
#[test]
fn each_availability_transition_is_one_typed_event_carrying_the_state() {
    // The bench keeps one command's events at a time: gather them after each.
    fn seen(k: &Kit, into: &mut Vec<(u16, bool, String)>) {
        into.extend(k.consoles().into_iter().filter_map(|c| match c {
            solstice_bus::ConsoleEvent::Availability { port, system_available, what, .. } => {
                Some((port, system_available, what))
            }
            _ => None,
        }));
    }
    let mut got = Vec::new();
    let mut k = Kit::new(); // station up (0x0c0a)
    seen(&k, &mut got);
    for piu in [actlu(0x40), bind(0xc0), fmd(0xc0, 0x90, 0x20, &PANEL)] {
        k.write(&piu);
        seen(&k, &mut got);
    }
    k.write(&[0x3d, 0xc0, 0x6b, 0x80, 0x00, 0x32, 0x01]); // UNBIND
    seen(&k, &mut got);
    let unbind = k.trace_with("UNBIND on LSID 0xc0 -- no LU-LU session is bound: system NOT available");
    assert!(unbind.starts_with("WS| step "), "narrated: {unbind}");
    k.write(&[0x3d, 0x40, 0x6b, 0x80, 0x00, 0x0e]); // DACTLU
    seen(&k, &mut got);
    let mut down = vec![0u8; 12];
    down[0x00..0x02].copy_from_slice(&0x000cu16.to_be_bytes());
    down[0x02..0x04].copy_from_slice(&code::STATION_DOWN.to_be_bytes());
    down[0x08..0x0c].copy_from_slice(&k.stnid.to_be_bytes());
    assert_eq!(k.b.ring(k.conn, &down, &[], &[]).completed(), STATUS_STATION_DOWN.value());
    seen(&k, &mut got);
    let want: Vec<(u16, bool, String)> = [
        (false, "station up (0x0c0a)"),
        (false, "ACTLU on LSID 0x40"),
        (true, "BIND on LSID 0xc0"),
        (false, "UNBIND on LSID 0xc0"),
        (false, "DACTLU on LSID 0x40"),
        (false, "station down (0x0c0b)"),
    ]
    .iter()
    .map(|&(a, w)| (1, a, w.to_string()))
    .collect();
    assert_eq!(got, want);
    assert_eq!(k.screen.borrow().writes, vec![PANEL.to_vec()], "the display saw the panel and nothing else");
}

/// The station's "system available" state is the DISPLAY's, set by the controller, and the
/// cursor the station draws follows it: the upper-right corner while no LU-LU session is bound,
/// the display's own cursor while one is.  Across a BIND, an UNBIND, a DACTLU -- which ends the
/// LU-LU session with the SS-LU one (SA21-9247-06 2-31), so a re-ACTLU alone does not make the
/// system available again, and the next BIND is a new session -- and a station down.
#[test]
fn the_display_keeps_the_system_available_state_and_draws_its_cursor_by_it() {
    let mut k = Kit::with_display(
        |ioa| ioa.with_retract_answer(RetractAnswer::Record).with_rh_only_arms(false),
        Box::new(Display5250::declared("3179", "002").unwrap()),
        Rc::new(RefCell::new(Screen::default())),
    );
    let state = |k: &Kit| {
        let r = k.ws.borrow().display_render(1, 0).unwrap();
        (r.system_available, r.cursor)
    };
    assert_eq!(state(&k), (false, (1, 80)), "station up: contacted by no LU-LU session yet");
    k.write(&actlu(0x40));
    assert_eq!(state(&k), (false, (1, 80)), "an SS-LU session alone");
    k.write(&bind(0xc0));
    assert_eq!(state(&k), (true, (1, 1)), "bound: the display's own cursor");
    let mut panel = PANEL.to_vec();
    panel.extend_from_slice(&[0x13, 0x05, 0x07]); // Insert Cursor 5,7
    k.write(&fmd(0xc0, 0x90, 0x20, &panel));
    assert_eq!(state(&k), (true, (5, 7)), "where the system put it");
    k.write(&[0x3d, 0xc0, 0x6b, 0x80, 0x00, 0x32, 0x01]); // UNBIND
    assert_eq!(state(&k), (false, (1, 80)), "varied off: the upper-right corner");
    k.write(&bind(0xc0));
    // the UNBIND cleared the station, as IBM's controller code clears it (MEASURED with the 2661 twinax controller's own code
    // under V1R1): the cursor is the cleared screen's, not the one the system left
    assert_eq!(state(&k), (true, (1, 1)), "bound again: the cleared screen's cursor");
    assert!(k.ws.borrow().display_render(1, 0).unwrap().rows.iter().all(|r| r.trim().is_empty()), "the screen blank");
    k.write(&[0x3d, 0x40, 0x6b, 0x80, 0x00, 0x0e]); // DACTLU
    assert_eq!(state(&k), (false, (1, 80)), "deactivated");
    assert_eq!(k.ws.borrow().session(k.conn, 0xc0), LuState::None, "the DACTLU ended the LU-LU session");
    k.trace_with("DACTLU on LSID 0x40 ends the LU-LU session on LSID 0xc0");
    k.write(&actlu(0x40));
    assert_eq!(state(&k), (false, (1, 80)), "a re-ACTLU does not bring the LU-LU session back");
    assert_eq!(k.write(&bind(0xc0)), STATUS_LD_WRITE.value(), "the next BIND is a new session");
    assert_eq!(state(&k), (true, (1, 1)));
    let mut down = vec![0u8; 12];
    down[0x00..0x02].copy_from_slice(&0x000cu16.to_be_bytes());
    down[0x02..0x04].copy_from_slice(&code::STATION_DOWN.to_be_bytes());
    down[0x08..0x0c].copy_from_slice(&k.stnid.to_be_bytes());
    assert_eq!(k.b.ring(k.conn, &down, &[], &[]).completed(), STATUS_STATION_DOWN.value());
    assert_eq!(state(&k), (false, (1, 80)), "station down");
}

// ================================================= a write too big for one PIU: an SNA chain

/// A `0x0d10` block of one 12-byte entry per chain element.
fn ld_write_entries(stnid: u32, lens: &[usize]) -> Vec<u8> {
    lens.iter().flat_map(|&n| ld_write_block(stnid, n as u16)).collect()
}

/// A normal-flow FMD chain element: `rh0` is `0x02` first, `0x00` middle, `0x01` last.
fn element(rh0: u8, rh1: u8, rh2: u8, ru: &[u8]) -> Vec<u8> {
    let mut v = vec![0x3c, 0xc0, rh0, rh1, rh2];
    v.extend_from_slice(ru);
    v
}

#[test]
fn a_two_element_chain_in_one_request_reaches_the_display_as_one_datastream() {
    // OfficeVision/400's Calendar panel, in its measured shape: a 24-byte block
    // of two entries declaring 0x1205 and 0x28c, the elements out of line, the
    // first `02 90 00` (first in chain, RQE1), the second `01 80 00` (last in
    // chain, DR1), the datastream breaking mid-order between them.
    let mut k = Kit::new();
    k.session_up(k.conn);
    let mut ds = panel_with(&[]);
    ds.resize(0x1200 + 0x287, 0x40);
    let first = element(0x02, 0x90, 0x00, &ds[..0x1200]);
    let last = element(0x01, 0x80, 0x00, &ds[0x1200..]);
    assert_eq!((first.len(), last.len()), (0x1205, 0x28c));
    let block = ld_write_entries(k.stnid, &[first.len(), last.len()]);
    let a = k.b.ring_ool(k.conn, &block, &[(IN[0].0, first), (IN[1].0, last)]);
    assert_eq!(a.completed(), STATUS_LD_WRITE.value());
    assert_eq!(k.screen.borrow().writes, vec![ds], "ONE write, the RUs concatenated");
    assert_eq!(k.one_piu(), vec![0x3c, 0xc0, 0x83, 0x80, 0x00], "the last element's DR1: one +RSP for the chain");
    k.trace_with("chain ends on connection");
}

#[test]
fn a_chain_may_span_requests_and_answers_by_its_last_element() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    let ds = panel_with(&[0xc3, 0xc4, 0xc5, 0xc6]);
    assert_eq!(k.write(&element(0x02, 0x90, 0x00, &ds[..4])), STATUS_LD_WRITE.value());
    assert_eq!(k.write(&element(0x00, 0x90, 0x00, &ds[4..8])), STATUS_LD_WRITE.value());
    assert!(k.screen.borrow().writes.is_empty(), "nothing reaches the display mid-chain");
    assert_eq!(k.write(&element(0x01, 0x90, 0x20, &ds[8..])), STATUS_LD_WRITE.value());
    assert_eq!(k.screen.borrow().writes, vec![ds]);
    k.advance(200_000);
    assert!(k.pius().is_empty(), "the last element is RQE: nothing is owed for the chain");
}

#[test]
fn a_chain_element_out_of_order_halts_by_name() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    let why = k.write_halts(&element(0x01, 0x80, 0x00, &PANEL));
    assert!(why.contains("last-in-chain while no chain is open"), "{why}");

    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&element(0x02, 0x90, 0x00, &PANEL));
    let why = k.write_halts(&fmd(0xc0, 0x80, 0x00, &PANEL));
    assert!(why.contains("only-in-chain while a chain of 1 element(s)"), "{why}");
}

#[test]
fn entries_whose_lengths_disagree_with_the_gather_halt_naming_each() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    let first = element(0x02, 0x90, 0x00, &PANEL);
    let last = element(0x01, 0x80, 0x00, &PANEL);
    let mut data = first.clone();
    data.extend_from_slice(&last);
    let block = ld_write_entries(k.stnid, &[first.len(), last.len() + 1]);
    let why = k.b.ring(k.conn, &block, &data, &[]).halted().to_string();
    assert!(why.contains("declares 0x1b DATA-OUT byte(s) (2 entries: 0xd + 0xe) and 0x1a were gathered"), "{why}");
}

#[test]
fn an_unbind_discards_an_unfinished_chain_and_says_so() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&element(0x02, 0x90, 0x00, &PANEL));
    k.write(&[0x3d, 0xc0, 0x6b, 0x80, 0x00, 0x32, 0x01]); // UNBIND
    assert!(
        k.ws.borrow().unexplained().iter().any(|u| u.contains("DISCARDED unfinished: the session was UNBOUND")),
        "{:#?}",
        k.ws.borrow().unexplained()
    );
    k.write(&bind(0xc0));
    k.pius();
    assert_eq!(k.write(&fmd(0xc0, 0x80, 0x00, &PANEL)), STATUS_LD_WRITE.value(), "the new session starts clean");
    assert_eq!(k.screen.borrow().writes, vec![PANEL.to_vec()]);
}

#[test]
fn a_dactlu_discards_an_unfinished_chain_and_the_reactivated_session_starts_clean() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&element(0x02, 0x90, 0x00, &PANEL));
    k.write(&[0x3d, 0x40, 0x6b, 0x80, 0x00, 0x0e]); // DACTLU
    assert!(
        k.ws.borrow().unexplained().iter().any(|u| u.contains("DISCARDED unfinished: the LU was deactivated")),
        "{:#?}",
        k.ws.borrow().unexplained()
    );
    k.session_up(k.conn);
    assert_eq!(k.write(&fmd(0xc0, 0x80, 0x00, &PANEL)), STATUS_LD_WRITE.value());
    assert_eq!(k.screen.borrow().writes, vec![PANEL.to_vec()]);
}

#[test]
fn a_station_down_discards_an_unfinished_chain() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&element(0x02, 0x90, 0x00, &PANEL));
    let a = k.b.ring(k.conn, &station_block(code::STATION_DOWN, k.stnid, 1), &[0, 0], &[]);
    assert_eq!(a.completed(), STATUS_STATION_DOWN.value());
    assert!(
        k.ws.borrow().unexplained().iter().any(|u| u.contains("DISCARDED unfinished: the station went down")),
        "{:#?}",
        k.ws.borrow().unexplained()
    );
}

// ================================================= the terminal's rejection, carried to the host

/// OfficeVision/400's editor asks for this structured field, with the direction
/// handed over (`03 90 20`), and a TN5250 client that does not know it answers
/// with the GDS ERR flag and sense `10050121`.  The kit's display takes it, so
/// these tests are the client's rejection; a real `Display5250` rejects it itself
/// (below).
const WP_SF: [u8; 10] = [0x04, 0xf3, 0x00, 0x08, 0xd9, 0x32, 0x00, 0x80, 0x00, 0x00];
const SENSE: [u8; 4] = [0x10, 0x05, 0x01, 0x21];

#[test]
fn the_terminals_rejection_goes_to_the_host_as_a_negative_response() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &WP_SF)), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert!(k.pius().is_empty(), "an RQE write owes nothing until it is rejected");
    let want = vec![0x3c, 0xc0, 0x87, 0x90, 0x00, 0x10, 0x05, 0x01, 0x21, 0x04, 0xf3, 0x00];
    assert_eq!(k.ws.borrow_mut().push_negative(1, SENSE, None), NegativeOutcome::Sent(want.clone()));
    k.advance(200_000);
    assert_eq!(
        k.one_piu(),
        want,
        "the TH echoed; RH 87 90 00 (RRI + SDI + only in chain, DR1 + RTI); the sense, then the RU's first three bytes"
    );
    k.trace_with("the terminal REJECTED the write of step");
}

#[test]
fn a_write_is_rejected_once_whatever_the_clients() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &WP_SF));
    assert!(matches!(k.ws.borrow_mut().push_negative(1, SENSE, None), NegativeOutcome::Sent(_)));
    let second = k.ws.borrow_mut().push_negative(1, SENSE, None);
    assert!(
        matches!(&second, NegativeOutcome::Refused(why) if why.contains("already been answered")),
        "{second:?}"
    );
    k.advance(200_000);
    assert_eq!(k.pius().len(), 1, "one -RSP for one write");
    // The next write can be rejected in its turn.
    k.write(&fmd(0xc0, 0x90, 0x20, &PANEL));
    assert!(matches!(k.ws.borrow_mut().push_negative(1, SENSE, None), NegativeOutcome::Sent(_)));
    assert_eq!(k.ws.borrow().rejections(), (0, 2), "two -RSPs sent; the refused one is not counted");
}

#[test]
fn a_definite_response_write_already_answered_is_not_answered_again() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x80, 0x00, &WP_SF));
    k.advance(200_000);
    assert_eq!(k.one_piu(), vec![0x3c, 0xc0, 0x83, 0x80, 0x00], "the +RSP the write asked for");
    let late = k.ws.borrow_mut().push_negative(1, SENSE, None);
    assert!(
        matches!(&late, NegativeOutcome::Refused(why) if why.contains("answered with a +RSP")),
        "{late:?}"
    );
    k.advance(200_000);
    assert!(k.pius().is_empty(), "no -RSP after the +RSP");
}

#[test]
fn a_rejection_answers_the_write_it_names_not_the_latest() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &WP_SF));
    let rejected = k.last_write_step();
    // The system writes again before the client's rejection arrives.
    k.write(&fmd(0xc0, 0x90, 0x00, &PANEL));
    let want = vec![0x3c, 0xc0, 0x87, 0x90, 0x00, 0x10, 0x05, 0x01, 0x21, 0x04, 0xf3, 0x00];
    assert_eq!(k.ws.borrow_mut().push_negative(1, SENSE, Some(rejected)), NegativeOutcome::Sent(want));
    k.advance(200_000);
    k.trace_with("1 later write(s) have followed it");
    let unknown = k.ws.borrow_mut().push_negative(1, SENSE, Some(rejected + 1));
    assert!(
        matches!(&unknown, NegativeOutcome::Refused(why) if why.contains("holds no write of step")),
        "{unknown:?}"
    );
}

#[test]
fn a_rebound_session_does_not_answer_the_old_sessions_writes() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &WP_SF));
    let old = k.last_write_step();
    k.write(&[0x3d, 0xc0, 0x6b, 0x80, 0x00, 0x32, 0x01]); // UNBIND
    k.write(&bind(0xc0));
    k.pius();
    let got = k.ws.borrow_mut().push_negative(1, SENSE, Some(old));
    assert!(matches!(&got, NegativeOutcome::Refused(why) if why.contains("holds no write")), "{got:?}");
    k.advance(200_000);
    assert!(k.pius().is_empty());
}

#[test]
fn a_rejection_with_nothing_to_answer_goes_nowhere() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    let early = k.ws.borrow_mut().push_negative(1, SENSE, None);
    assert!(matches!(&early, NegativeOutcome::Refused(why) if why.contains("holds no write")), "{early:?}");
    k.write(&fmd(0xc0, 0x90, 0x20, &WP_SF));
    k.write(&[0x3d, 0xc0, 0x6b, 0x80, 0x00, 0x32, 0x01]); // UNBIND
    k.pius();
    let late = k.ws.borrow_mut().push_negative(1, SENSE, None);
    assert!(matches!(&late, NegativeOutcome::Refused(why) if why.contains("holds no write")), "{late:?}");
    assert_eq!(k.ws.borrow_mut().push_negative(7, SENSE, None), NegativeOutcome::NoStation);
    k.advance(200_000);
    assert!(k.pius().is_empty());
}

// ============================================ the display's own rejection, carried to the host

fn a_real_display() -> Kit {
    let mut k = Kit::with_display(
        |ioa| ioa.with_retract_answer(RetractAnswer::Record).with_rh_only_arms(false),
        Box::new(Display5250::default()),
        Rc::new(RefCell::new(Screen::default())),
    );
    k.session_up(k.conn);
    k
}

/// OfficeVision/400's editor, measured: `d9 32` Read Text Screen on an RQE write
/// with the direction handed over.  The display rejects it itself, so the host is
/// told whatever the client is: the -RSP is the one Host On Demand's rejection
/// produced, byte for byte, and the client is repainted, not sent the write.
#[test]
fn the_display_rejects_a_text_structured_field_and_the_host_is_told() {
    let mut k = a_real_display();
    k.write(&fmd(0xc0, 0x90, 0x20, &PANEL));
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &WP_SF)), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert_eq!(k.writes(), 0, "the client is not sent a write the display rejected");
    let rejected = k.rejections();
    assert_eq!(k.one_piu(), vec![0x3c, 0xc0, 0x87, 0x90, 0x00, 0x10, 0x05, 0x01, 0x21, 0x04, 0xf3, 0x00]);
    assert_eq!(rejected.len(), 1, "{rejected:?}");
    assert_eq!(rejected[0].1, 0x1005_0121);
    assert!(rejected[0].2.contains("type 32 (Read Text Screen)"), "{rejected:?}");
    // A client's rejection of the same write (a second client, say) answers nothing more.
    let again = k.ws.borrow_mut().push_negative(1, SENSE, Some(rejected[0].0));
    assert!(matches!(&again, NegativeOutcome::Refused(why) if why.contains("already been answered")), "{again:?}");
    k.advance(200_000);
    assert!(k.pius().is_empty());
    assert_eq!(k.ws.borrow().rejections(), (1, 0), "counted for the run-end report: one, the display's");
}

// ======================================================== Text Assist: the client edits

fn a_text_assist_display() -> Kit {
    let mut d = Display5250::default();
    d.set_text_assist(true);
    let mut k = Kit::with_display(
        |ioa| ioa.with_retract_answer(RetractAnswer::Record).with_rh_only_arms(false),
        Box::new(d),
        Rc::new(RefCell::new(Screen::default())),
    );
    k.session_up(k.conn);
    k
}

/// A text screen (SC30-3533-04 Tables 15-57, 15-59): Clear Unit, then one Write Structured
/// Field holding a Define Text Screen Format and a Write Text Screen of one line on row 3 --
/// whose F2 `20` locks the keyboard -- and a second, empty Write Text Screen whose F3 `08`
/// unlocks it.
fn text_screen() -> Vec<u8> {
    let mut line = vec![0u8, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x01];
    line.extend_from_slice(&[0x20, 0xc1, 0x0c]);
    line[0] = line.len() as u8;
    let mut wts = vec![0x00, 0x00, 0xd9, 0x36, 0x00, 0x80, 0x20, 0x00, 0x00, 0x03, 0x00, 0x02];
    wts.extend(&line);
    let n = wts.len() as u16;
    wts[0..2].copy_from_slice(&n.to_be_bytes());
    let mut ds = vec![0x04, 0x40, 0x04, 0xf3, 0x00, 0x0d, 0xd9, 0x34, 0x00, 0x10, 0x89, 0x00, 0x0e, 0x01, 0x02, 0x00, 0x11];
    ds.extend(wts);
    ds.extend_from_slice(&[0x00, 0x0c, 0xd9, 0x36, 0x00, 0x80, 0x20, 0x18, 0x00, 0x03, 0x00, 0x02]);
    ds
}

/// With Text Assist the editor's Read Text Screen is an operator read: relayed to the client,
/// armed, and the client's answer -- cursor, aid, the `d9 32` response -- goes to the host as
/// it is.  The Write Text Screen's own control bytes lock and unlock the modelled keyboard.
#[test]
fn with_text_assist_read_text_screen_is_armed_and_the_clients_answer_goes_to_the_host() {
    let mut k = a_text_assist_display();
    k.write(&fmd(0xc0, 0x80, 0x00, &text_screen()));
    k.advance(200_000);
    assert_eq!(k.one_piu(), vec![0x3c, 0xc0, 0x83, 0x80, 0x00], "the +RSP");
    assert!(!k.ws.borrow().stations()[0].kbd_locked, "the last Write Text Screen's F3 08 unlocked it");
    assert_eq!(k.write(&fmd(0xc0, 0x90, 0x20, &WP_SF)), STATUS_LD_WRITE.value());
    k.advance(50_000);
    assert!(k.pius().is_empty());
    assert_eq!((k.writes(), k.rejections().len()), (1, 0), "the Read Text Screen went to the client, not rejected");
    assert!(k.ws.borrow().stations()[0].read_armed, "Read Text Screen arms the read");
    // The operator typed on row 3 and pressed Enter: the response carries the line.
    let mut resp = vec![0x00, 0x00, 0xd9, 0x32, 0x00, 0xc0, 0x00, 0x00, 0x00, 0x03, 0x00, 0x02];
    resp.extend_from_slice(&[0x11, 0x18, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x01, 0x20, 0xc2, 0x0c]);
    let n = resp.len() as u16;
    resp[0..2].copy_from_slice(&n.to_be_bytes());
    let rec = Inbound { row: 3, col: 3, aid: aid::ENTER, fields: resp.clone() };
    assert_eq!(k.ws.borrow_mut().push_input(1, rec), InputOutcome::Accepted);
    k.advance(200_000);
    let mut want = vec![0x3c, 0xc0, 0x03, 0x80, 0x20, 0x03, 0x03, 0xf1];
    want.extend(&resp);
    let got = k.pius();
    assert!(got.iter().any(|p| p[..2] == want[..2] && p[5..] == want[5..]), "{got:02x?}");
}

/// A rejected definite-response write: the -RSP goes IN PLACE of the +RSP, one
/// response to one request, which a client's rejection could never give once the
/// +RSP had gone.
#[test]
fn a_rejected_definite_response_write_gets_the_negative_response_and_no_positive_one() {
    let mut k = a_real_display();
    let ds = [0x04, 0x40, 0x04, 0xf3, 0x00, 0x08, 0xd9, 0x32, 0x00, 0x80, 0x00, 0x00];
    assert_eq!(k.write(&fmd(0xc0, 0x80, 0x00, &ds)), STATUS_LD_WRITE.value());
    k.advance(200_000);
    assert_eq!((k.writes(), k.rejections().len()), (0, 1));
    assert_eq!(
        k.pius(),
        vec![vec![0x3c, 0xc0, 0x87, 0x90, 0x00, 0x10, 0x05, 0x01, 0x21, 0x04, 0x40, 0x04]],
        "the -RSP alone: RH1 DR1 + RTI, the sense, the RU's first three bytes"
    );
    k.trace_with("in place of the +RSP");
}

/// The editor's definite-response writes that open with `d9 30` (its menu) and
/// `d9 34` are taken and answered with their +RSP: a -RSP for `d9 30` ends the
/// program in a function check (CPF24BC, measured).
#[test]
fn the_editors_other_text_fields_are_taken_and_answered() {
    for ds in [
        &[0x04, 0xf3, 0x01, 0xae, 0xd9, 0x30, 0x00, 0x0b][..],
        &[0x04, 0x40, 0x04, 0xf3, 0x00, 0x0d, 0xd9, 0x34, 0x00, 0x10, 0x89, 0x00, 0x0e, 0x01, 0x02][..],
    ] {
        let mut k = a_real_display();
        assert_eq!(k.write(&fmd(0xc0, 0x80, 0x00, ds)), STATUS_LD_WRITE.value());
        k.advance(200_000);
        assert_eq!((k.writes(), k.rejections().len()), (1, 0), "{ds:02x?}");
        assert_eq!(k.one_piu(), vec![0x3c, 0xc0, 0x83, 0x80, 0x00], "the +RSP");
    }
}

// What an operator typed never reaches the trace: a password field is one of the fields an
// Enter carries.  The host is still sent every byte.
#[test]
fn what_the_operator_typed_is_never_written_into_the_trace() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();
    // a password field's bytes: EBCDIC "SECRET" at row 7 column 53
    let typed = vec![0x11, 0x07, 0x35, 0xe2, 0xc5, 0xc3, 0xd9, 0xc5, 0xe3];
    let rec = Inbound { row: 7, col: 53, aid: aid::ENTER, fields: typed.clone() };
    assert_eq!(k.ws.borrow_mut().push_input(1, rec), InputOutcome::Accepted);
    k.advance(50_000);
    let piu = k.one_piu();
    assert!(piu.ends_with(&typed), "the host is sent every byte");
    let line = k.trace_with("the operator's record");
    assert!(!line.contains("e2c5c3d9c5e3"), "{line}");
    assert!(line.contains("+9 typed byte(s)"), "{line}");
}

// The record is flagged as it is queued, not found in the queue afterwards: a response the
// controller owes the host that falls due AFTER the record (queued before it, due later) is
// narrated whole, and the record is not.
#[test]
fn the_record_and_not_a_later_response_is_the_one_narrated_without_its_bytes() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    k.advance(50_000);
    k.pius();
    // A write that asks for a definite response: its +RSP is queued now and falls due after
    // an operator record queued next.
    k.write(&fmd(0xc0, 0x80, 0x00, &[0x04, 0x11, 0x00, 0x00]));
    let typed = vec![0x11, 0x07, 0x35, 0xe2, 0xc5, 0xc3, 0xd9, 0xc5, 0xe3];
    let rec = Inbound { row: 7, col: 53, aid: aid::ENTER, fields: typed };
    k.ws.borrow_mut().push_input(1, rec);
    k.advance(50_000);
    k.pius();
    let record = k.trace_with("the operator's record");
    assert!(!record.contains("e2c5c3d9c5e3"), "{record}");
    let rsp = k.trace_with("+RSP(FMD");
    assert!(!rsp.contains("typed byte(s)"), "a response carries nothing typed: {rsp}");
}

// ------------------------------------------ several devices on one station

/// The console (LU 0) and a second display, the device the system configures at
/// twinax port 1 switch 0 (LU 7), both on the one station the system brings up.
struct Pair {
    k: Kit,
    second: Rc<RefCell<Screen>>,
}

impl Pair {
    fn new() -> Pair {
        let second = Rc::new(RefCell::new(Screen::default()));
        let fake = Box::new(Fake(second.clone()));
        let k = Kit::with_policy(move |ioa| {
            ioa.with_retract_answer(RetractAnswer::Record).with_rh_only_arms(false).with_device(1, 7, fake)
        });
        Pair { k, second }
    }

    /// Both devices activated (in one chained request, as the system sends them) and bound.
    fn up(&mut self) {
        let (a, b) = (actlu(0x47), actlu(0x40));
        let mut block = ld_write_block(self.k.stnid, a.len() as u16);
        block.extend(ld_write_block(self.k.stnid, b.len() as u16));
        let data: Vec<u8> = a.iter().chain(b.iter()).copied().collect();
        assert_eq!(self.k.b.ring(self.k.conn, &block, &data, &[]).completed(), STATUS_LD_WRITE.value());
        assert_eq!(self.k.write(&bind(0xc0)), STATUS_LD_WRITE.value());
        assert_eq!(self.k.write(&bind(0xc7)), STATUS_LD_WRITE.value());
        self.k.pius();
    }
}

#[test]
fn every_device_rides_the_one_station_and_shares_its_id() {
    let p = Pair::new();
    let ws = p.k.ws.borrow();
    let ids: Vec<(u8, Option<u32>, bool)> = ws.stations().iter().map(|s| (s.lu, s.id, s.up)).collect();
    assert_eq!(ids, vec![(0, Some(p.k.stnid), true), (7, Some(p.k.stnid), true)]);
}

#[test]
fn a_write_reaches_the_device_its_lu_names_and_no_other() {
    let mut p = Pair::new();
    p.up();
    let before = p.k.screen.borrow().writes.len();
    p.k.write(&fmd(0xc7, 0x80, 0x00, &PANEL));
    assert_eq!(p.second.borrow().writes.last().unwrap(), &PANEL.to_vec(), "LU 7's display got it");
    assert_eq!(p.k.screen.borrow().writes.len(), before, "the console got nothing");
    let lus: Vec<u8> = p
        .k
        .consoles()
        .iter()
        .filter_map(|c| match c {
            solstice_bus::ConsoleEvent::Write { lu, .. } => Some(*lu),
            _ => None,
        })
        .collect();
    assert_eq!(lus, vec![7], "the console event names the device");
}

#[test]
fn each_device_is_available_on_its_own_bind() {
    let mut p = Pair::new();
    p.k.write(&actlu(0x40));
    p.k.write(&actlu(0x47));
    p.k.write(&bind(0xc7));
    // The bench keeps the events of the LAST exchange: each is one request's report.
    let avail = |p: &Pair| -> Vec<(u8, bool)> {
        p.k.consoles()
            .into_iter()
            .filter_map(|c| match c {
                solstice_bus::ConsoleEvent::Availability { lu, system_available, .. } => Some((lu, system_available)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(avail(&p), vec![(7, true)], "LU 7's BIND reports LU 7 alone");
    p.k.write(&bind(0xc0));
    assert_eq!(avail(&p), vec![(0, true)]);
    p.k.write(&[0x3d, 0xc7, 0x6b, 0x80, 0x00, 0x32, 0x01]); // UNBIND LU 7
    assert_eq!(avail(&p), vec![(7, false)], "LU 7's UNBIND is LU 7's alone");
    let armed: Vec<(u8, bool)> = p.k.ws.borrow().stations().iter().map(|s| (s.lu, s.up)).collect();
    assert_eq!(armed, vec![(0, true), (7, true)]);
}

#[test]
fn an_operator_record_is_framed_on_its_own_devices_session() {
    let mut p = Pair::new();
    p.up();
    // Both devices armed; only LU 7's operator answers.
    p.k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    p.k.write(&fmd(0xc7, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    p.k.advance(50_000);
    p.k.pius();
    let enter = Inbound { row: 6, col: 53, aid: aid::ENTER, fields: vec![] };
    assert_eq!(p.k.ws.borrow_mut().push_input_to(1, 7, enter.clone()), InputOutcome::Accepted);
    assert_eq!(p.k.screen.borrow().input, None, "nothing queued at the console");
    p.k.advance(50_000);
    let pius = p.k.pius();
    assert_eq!(pius.len(), 1, "{pius:02x?}");
    assert_eq!(&pius[0][..5], &[0x3c, 0xc7, 0x03, 0x80, 0x20], "on LU 7's LU-LU session");
    assert!(p.k.ws.borrow().stations()[0].read_armed, "the console's read is still armed");
}

#[test]
fn an_unbind_disarms_only_its_own_device() {
    let mut p = Pair::new();
    p.up();
    p.k.write(&fmd(0xc0, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    p.k.write(&fmd(0xc7, 0x90, 0x20, &panel_with(&[0x04, 0x52, 0x00, 0x00])));
    p.k.write(&[0x3d, 0xc7, 0x6b, 0x80, 0x00, 0x32, 0x01]); // UNBIND LU 7
    let armed: Vec<(u8, bool)> = p.k.ws.borrow().stations().iter().map(|s| (s.lu, s.read_armed)).collect();
    assert_eq!(armed, vec![(0, true), (7, false)]);
}

#[test]
fn a_write_for_an_lu_with_no_device_is_answered_and_shown_nowhere() {
    let mut p = Pair::new();
    p.up();
    // LU 42: port 6 switch 0, a device the system remembers and no display is attached at.
    p.k.write(&actlu(0x6a));
    p.k.write(&bind(0xea));
    p.k.pius();
    let before = (p.k.screen.borrow().writes.len(), p.second.borrow().writes.len());
    assert_eq!(p.k.write(&fmd(0xea, 0x80, 0x00, &PANEL)), STATUS_LD_WRITE.value());
    assert_eq!(p.k.one_piu(), vec![0x3c, 0xea, 0x83, 0x80, 0x00], "the +RSP the write asked for");
    assert_eq!((p.k.screen.borrow().writes.len(), p.second.borrow().writes.len()), before);
    p.k.trace_with("LU 42: a write (RH 03 80 00, 8 RU byte(s)");
    p.k.trace_with("on LSID 0xea for a device that is not attached");
}

// SA21-9247-06 2-23: the ACTLU response's byte 5 says whether the LU can process RUs.  An LU
// with a display attached can (0x80: RUs allowed on the SS flow, a display station); an LU no
// device is attached at cannot (0xa0), which is how a powered-off display answers.
#[test]
fn an_actlu_for_an_lu_with_no_device_says_the_lu_is_unable() {
    let mut p = Pair::new();
    p.up();
    p.k.write(&actlu(0x6a));
    let rsp = p.k.one_piu();
    assert_eq!(rsp[1], 0x6a);
    assert_eq!(&rsp[5..], &[0x0d, 0x01, 0x01, 0x00, 0x84, 0xa0, 0x00, 0x00]);
    p.k.trace_with("answered with the LU UNABLE to process RUs");
    p.k.write(&actlu(0x47));
    assert_eq!(&p.k.one_piu()[5..], &[0x0d, 0x01, 0x01, 0x00, 0x84, 0x80, 0x00, 0x00], "LU 7 has a display");
}

// An expedited request for an LU with no device is answered as that LU's normal-flow writes
// are -- whatever its RU, not only a retract's or an indicator's.
#[test]
fn an_expedited_request_for_an_lu_with_no_device_is_answered_whatever_its_ru() {
    let mut p = Pair::new();
    p.up();
    p.k.write(&actlu(0x6a));
    p.k.write(&bind(0xea));
    p.k.pius();
    // an expedited FMD request (RH0 0x4b: expedited, FMD, only in chain) with DR1, whose RU is
    // neither a retract nor an indicator
    let req = vec![0x3d, 0xea, 0x4b, 0x80, 0x00, 0x05, 0x00, 0x01];
    assert_eq!(p.k.write(&req), STATUS_LD_WRITE.value(), "answered, not halted");
    let rsp = p.k.one_piu();
    assert_eq!(&rsp[..2], &[0x3d, 0xea], "the +RSP on the LU's own LSID: {rsp:02x?}");
    p.k.trace_with("LU 42: an expedited request on LSID 0xea for a device that is not attached");
}

// ------------------------------------------------------------------ a printer

/// The console and a printer at twinax port 3 (LU 21), activated and bound.
fn with_printer() -> Kit {
    let mut k = Kit::with_policy(|ioa| {
        ioa.with_retract_answer(RetractAnswer::Record).with_rh_only_arms(false).with_printer(1, 21)
    });
    k.session_up(k.conn);
    assert_eq!(k.write(&actlu(0x55)), STATUS_LD_WRITE.value());
    assert_eq!(k.write(&bind(0xd5)), STATUS_LD_WRITE.value());
    k.pius();
    k
}

// SA21-9247-06 2-23: a printer's ACTLU response says RUs are not allowed on its SS flow (byte 5
// bits 0-1 00), where a display's says they are (10).
#[test]
fn a_printers_actlu_response_says_it_is_a_printer() {
    let mut k = Kit::with_policy(|ioa| ioa.with_printer(1, 21));
    k.session_up(k.conn);
    k.write(&actlu(0x55));
    assert_eq!(&k.one_piu()[5..], &[0x0d, 0x01, 0x01, 0x00, 0x84, 0x00, 0x00, 0x00]);
}

#[test]
fn a_paced_print_write_is_answered_with_the_pacing_response_on_its_rsp() {
    let mut k = with_printer();
    // RH 03 81 00: a whole chain, definite response, the pacing indicator
    let scs = [0x34, 0xc4, 0x01, 0xc1, 0x15, 0x0c];
    assert_eq!(k.write(&[&[0x3c, 0xd5, 0x03, 0x81, 0x00][..], &scs[..]].concat()), STATUS_LD_WRITE.value());
    assert_eq!(k.one_piu(), vec![0x3c, 0xd5, 0x83, 0x81, 0x00], "+RSP with the pacing indicator");
}

#[test]
fn a_paced_exception_response_write_gets_the_isolated_pacing_response() {
    let mut k = with_printer();
    // RH 02 91 00: first in chain, exception response only, the pacing indicator
    assert_eq!(k.write(&[0x3c, 0xd5, 0x02, 0x91, 0x00, 0xc1, 0xc2]), STATUS_LD_WRITE.value());
    assert_eq!(k.one_piu(), vec![0x3c, 0xd5, 0x83, 0x01, 0x00], "the isolated pacing response");
}

#[test]
fn a_display_write_without_pacing_is_answered_as_before() {
    let mut k = Kit::new();
    k.session_up(k.conn);
    k.write(&fmd(0xc0, 0x80, 0x00, &PANEL));
    assert_eq!(k.one_piu(), vec![0x3c, 0xc0, 0x83, 0x80, 0x00], "no pacing indicator asked, none given");
}

#[test]
fn print_data_is_handed_over_whole_and_drawn_nowhere() {
    let mut k = with_printer();
    let before = k.screen.borrow().writes.len();
    let piu = [0x3c, 0xd5, 0x02, 0x91, 0x00, 0x2b, 0xd2, 0x03, 0x45, 0xff, 0xc1];
    k.write(&piu);
    let prints: Vec<(u8, solstice_bus::ioa::WriteKind, Vec<u8>)> = k
        .consoles()
        .into_iter()
        .filter_map(|c| match c {
            solstice_bus::ConsoleEvent::Write { lu, kind, frame, .. } => Some((lu, kind, frame)),
            _ => None,
        })
        .collect();
    assert_eq!(prints, vec![(21, solstice_bus::ioa::WriteKind::Print, piu.to_vec())], "TH, RH and the SCS, as sent");
    assert_eq!(k.screen.borrow().writes.len(), before, "the console's display got nothing");
    let ws = k.ws.borrow();
    let p = ws.stations().iter().find(|s| s.lu == 21).unwrap();
    assert!(p.printer && !p.read_armed);
}

#[test]
fn a_print_chain_goes_on_element_by_element_each_paced_as_it_asks() {
    // a display's chain is held until it ends; a printer's elements each go to the machine
    let mut k = with_printer();
    k.write(&[0x3c, 0xd5, 0x02, 0x91, 0x00, 0xc1]); // first in chain, paced
    assert_eq!(k.one_piu(), vec![0x3c, 0xd5, 0x83, 0x01, 0x00], "the pacing response at once");
    k.write(&[0x3c, 0xd5, 0x00, 0x90, 0x00, 0xc2]); // middle
    k.write(&[0x3c, 0xd5, 0x01, 0x90, 0x40, 0xc3]); // last in chain, end bracket
    let rh0: Vec<u8> = k
        .consoles()
        .into_iter()
        .filter_map(|c| match c {
            solstice_bus::ConsoleEvent::Write { lu: 21, frame, .. } => Some(frame[2]),
            _ => None,
        })
        .collect();
    assert_eq!(rh0, vec![0x01], "the bench keeps the last exchange's events: the last element, as sent");
    assert!(k.ws.borrow().unexplained().iter().all(|u| !u.contains("chain")), "no chain held or dropped");
}

// ================================================= a chain and a rejection on a device of their own

#[test]
fn a_chain_on_a_devices_lu_reaches_that_device_alone() {
    let mut p = Pair::new();
    p.up();
    let ds = panel_with(&[0xc3, 0xc4, 0xc5, 0xc6]);
    let before = p.k.screen.borrow().writes.len();
    let first = [0x3c, 0xc7, 0x02, 0x90, 0x00].iter().chain(&ds[..4]).copied().collect::<Vec<u8>>();
    let last = [0x3c, 0xc7, 0x01, 0x80, 0x00].iter().chain(&ds[4..]).copied().collect::<Vec<u8>>();
    assert_eq!(p.k.write(&first), STATUS_LD_WRITE.value());
    assert_eq!(p.k.write(&last), STATUS_LD_WRITE.value());
    assert_eq!(p.second.borrow().writes.last().unwrap(), &ds, "LU 7's display got the chain as one write");
    assert_eq!(p.k.screen.borrow().writes.len(), before, "the console got nothing");
    assert_eq!(p.k.one_piu(), vec![0x3c, 0xc7, 0x83, 0x80, 0x00], "one +RSP, on LU 7's session");
}

#[test]
fn a_rejection_is_answered_on_the_session_of_the_device_it_came_from() {
    let mut p = Pair::new();
    p.up();
    p.k.write(&fmd(0xc0, 0x90, 0x20, &WP_SF));
    p.k.write(&fmd(0xc7, 0x90, 0x20, &WP_SF));
    p.k.advance(200_000);
    p.k.pius();
    let want = vec![0x3c, 0xc7, 0x87, 0x90, 0x00, 0x10, 0x05, 0x01, 0x21, 0x04, 0xf3, 0x00];
    assert_eq!(p.k.ws.borrow_mut().push_negative_to(1, 7, SENSE, None), NegativeOutcome::Sent(want.clone()));
    p.k.advance(200_000);
    assert_eq!(p.k.one_piu(), want, "LU 7's write is the one rejected, on LU 7's session");
    // the console's write is its own, and still rejectable once
    assert!(matches!(p.k.ws.borrow_mut().push_negative(1, SENSE, None), NegativeOutcome::Sent(v) if v[1] == 0xc0));
}

#[test]
fn a_station_down_discards_every_devices_chain_and_writes() {
    let mut p = Pair::new();
    p.up();
    p.k.write(&fmd(0xc0, 0x90, 0x20, &WP_SF));
    p.k.write(&[0x3c, 0xc7, 0x02, 0x90, 0x00, 0x04, 0x11]);
    let a = p.k.b.ring(p.k.conn, &station_block(code::STATION_DOWN, p.k.stnid, 1), &[0, 0], &[]);
    assert_eq!(a.completed(), STATUS_STATION_DOWN.value());
    let u = p.k.ws.borrow().unexplained().to_vec();
    assert!(u.iter().any(|u| u.contains("LSID 0xc7 was DISCARDED unfinished: the station went down")), "{u:#?}");
    assert!(p.k.ws.borrow().stations().iter().all(|s| !s.up));
    assert!(matches!(p.k.ws.borrow_mut().push_negative(1, SENSE, None), NegativeOutcome::Refused(_)),
            "the console's writes went down with the station");
}
