//! The 2617's link stations (SNA over LLC type 2), on the RISC bus: the records, the station
//! machines and the LLC type 2 procedures are the RISC port's ([`crate::lan::stations`],
//! [`crate::lan::llc2`]); these drive them through the 2617's port and card, the system's
//! commands rung on the LLC's data connection, the remote a scripted peer on the wire, the
//! system's answers to the port's requests taken back through the card.

use super::tests::*;
use super::*;
use crate::lan::llc2;
use crate::lan::stations::*;
use crate::testing::{Bench, IN};
use solstice_bus::ring::{OFF_REPLY_BLOB, OFF_REPLY_GATE, REPLY_GATE_VAL};
use solstice_bus::sink::{Event, Outbox};

const PEER: [u8; 6] = [0x02, 0x04, 0xac, 0x05, 0x43, 0x21];
const BLOB: usize = 16;

/// The card's line up, SAP 04 open for LLC type 2 as the system opens it (entry
/// `04 03 0140 00000001`): the bench, the wire, the LLC's data connection, the card.
fn port() -> (Bench, solstice_devices::FakePort, u32, std::rc::Rc<std::cell::RefCell<Lan2617Ioa>>) {
    let (mut b, wire, lan, llc) = line_up();
    assert_eq!(open_saps(&mut b, llc, &[(0x04, 0x03, 0x0140)]), 0);
    (b, wire, llc, lan)
}

fn params() -> Vec<u8> {
    let mut p = vec![0u8; 0x40];
    p[llc2::param_off::REMOTE_MAC..llc2::param_off::REMOTE_MAC + 6].copy_from_slice(&PEER);
    p[llc2::param_off::REMOTE_SAP] = 0x04;
    for (o, v) in [(0x18, 100u8), (0x19, 10), (0x1a, 1), (0x1b, 10), (0x1c, 1), (0x1d, 2), (0x1f, 1), (0x20, 70), (0x21, 10)] {
        p[o] = v;
    }
    p
}

fn blob_of(rec: &[u8]) -> [u8; BLOB] {
    assert_eq!(rec[OFF_REPLY_GATE], REPLY_GATE_VAL, "the reply blob's gate");
    rec[OFF_REPLY_BLOB..OFF_REPLY_BLOB + BLOB].try_into().unwrap()
}

fn open_block(kind: u16, handle: u32, corr: u32) -> Vec<u8> {
    let mut blk = vec![0u8; 0x10];
    blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
    blk[2..4].copy_from_slice(&OPEN_STATION.to_be_bytes());
    blk[4..6].copy_from_slice(&0x40u16.to_be_bytes());
    blk[6..8].copy_from_slice(&kind.to_be_bytes());
    blk[8..12].copy_from_slice(&handle.to_be_bytes());
    blk[12..16].copy_from_slice(&corr.to_be_bytes());
    blk
}

fn open_with(b: &mut Bench, llc: u32, p: &[u8]) -> u32 {
    let a = b.ring(llc, &open_block(4, 0xe2c1_d704, 0x7777), p, &[]);
    assert_eq!(a.completed(), 0);
    let blob = blob_of(a.record.as_ref().unwrap());
    assert_eq!(&blob[6..8], &[0xcc, 0x0a]);
    assert_eq!(&blob[12..16], &0x7777u32.to_be_bytes());
    u32::from_be_bytes(blob[8..12].try_into().unwrap())
}

fn open(b: &mut Bench, llc: u32) -> u32 {
    open_with(b, llc, &params())
}

/// A frame from the peer to the port carrying `llc`.
fn from_peer(llc: &[u8]) -> Vec<u8> {
    let mut f = MAC.to_vec();
    f.extend_from_slice(&PEER);
    f.extend_from_slice(&(llc.len() as u16).to_be_bytes());
    f.extend_from_slice(llc);
    f
}

/// The LLC PDU of the last frame the port sent.
fn last_sent(wire: &solstice_devices::FakePort) -> Vec<u8> {
    let f = wire.sent.borrow().last().cloned().expect("a frame was sent");
    assert_eq!(&f[0..6], &PEER);
    assert_eq!(&f[6..12], &MAC, "from the port's address");
    let n = u16::from_be_bytes([f[12], f[13]]) as usize;
    f[14..14 + n].to_vec()
}

fn cmd12(code: u16, handle: u32) -> Vec<u8> {
    let mut blk = vec![0u8; 0x0c];
    blk[0..2].copy_from_slice(&0x0cu16.to_be_bytes());
    blk[2..4].copy_from_slice(&code.to_be_bytes());
    blk[8..12].copy_from_slice(&handle.to_be_bytes());
    blk
}

/// Let the card look at its wire and run its timers; what the bus did meanwhile.
fn later(b: &mut Bench) -> Outbox {
    b.sink.drain();
    b.step += 200_000 + 2 * WIRE_LOOK.value();
    let at = b.step;
    b.settle(at);
    b.step += 1;
    let at = b.step;
    b.settle(at);
    std::mem::replace(&mut b.sink, Outbox::new())
}

fn posted(sink: &Outbox, kind: &str) -> Vec<(u32, Vec<u8>)> {
    sink.events
        .iter()
        .filter_map(|e| match e {
            Event::Posted { kind: k, status, record, .. } if *k == kind => Some((*status, record.clone())),
            _ => None,
        })
        .collect()
}

/// The trace lines the bus took from the card.
fn lines(sink: &Outbox) -> Vec<String> {
    sink.events.iter().filter_map(|e| if let Event::Trace(t) = e { Some(t.clone()) } else { None }).collect()
}

/// A refused command's op-end: its status and blob.
fn refused(a: crate::testing::Answer) -> (u32, [u8; BLOB]) {
    let status = a.completed();
    assert_ne!(status, 0, "refused");
    (status, blob_of(a.record.as_ref().unwrap()))
}

/// A station opened and connected to the peer.
fn connected(b: &mut Bench, wire: &solstice_devices::FakePort, llc: u32) -> u32 {
    let ls = open(b, llc);
    b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
    wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
    assert_eq!(posted(&later(b), "command").len(), 1);
    ls
}

fn send_entry(ls: u32, n: u16) -> Vec<u8> {
    let mut e = vec![0u8; SEND_ENTRY_LEN];
    e[0..2].copy_from_slice(&(SEND_ENTRY_LEN as u16).to_be_bytes());
    e[2..4].copy_from_slice(&SEND.to_be_bytes());
    e[4..6].copy_from_slice(&n.to_be_bytes());
    e[8..12].copy_from_slice(&ls.to_be_bytes());
    e
}

#[test]
fn a_station_opens_on_an_llc2_sap_and_its_handle_and_correlator_come_back() {
    let (mut b, _wire, llc, card) = port();
    assert_eq!(open(&mut b, llc), 0xd3e2_0000);
    let c = card.borrow();
    let s = &c.port.stations.list[0];
    assert_eq!((s.params.t1, s.params.tw, s.params.max_i, s.correlator, s.sap), (10, 2, 0x5d8, 0x7777, 0x04));
}

#[test]
fn xid_connect_data_and_disconnect_with_a_scripted_peer() {
    let (mut b, wire, llc, card) = port();
    let ls = open(&mut b, llc);

    // XID: held until the peer's response arrives, then answered with it.
    let mut blk = vec![0u8; 0x10];
    blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
    blk[2..4].copy_from_slice(&XID_TEST.to_be_bytes());
    blk[4..6].copy_from_slice(&3u16.to_be_bytes());
    blk[8..12].copy_from_slice(&ls.to_be_bytes());
    blk[12..16].copy_from_slice(&0x0000_0abcu32.to_be_bytes());
    let a = b.ring(llc, &blk, &[0x32, 0x40, 0x01], &[(IN[0].0, 0x100)]);
    assert!(a.status.is_none() && a.halt.is_none(), "held: {:?} {:?}", a.status, a.halt);
    assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0xbf, 0x32, 0x40, 0x01]);
    assert_eq!(b.bus.units[0].parked(), 1);
    wire.deliver(from_peer(&[0x04, 0x05, 0xbf, 0x32, 0x99]));
    let sink = later(&mut b);
    let ends = posted(&sink, "command");
    assert_eq!(ends.len(), 1, "{:?}", sink.events);
    assert_eq!(ends[0].0, 0);
    assert_eq!(&blob_of(&ends[0].1)[6..14], &[0xcc, 0x20, 0, 0, 0x0a, 0xbc, 0, 2]);
    assert!(sink.events.iter().any(|e| matches!(e, Event::Filled { code: XID_TEST, head, .. } if head[..2] == [0x32, 0x99])));

    // Connect: SABME out; UA completes it.
    let a = b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
    assert!(a.status.is_none() && a.halt.is_none());
    assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x7f]);
    wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
    let ends = posted(&later(&mut b), "command");
    assert_eq!(ends.len(), 1);
    assert_eq!(&blob_of(&ends[0].1)[6..12], &[0xcd, 0x00, 0, 0, 0x77, 0x77]);

    // Send two I-fields: held until the peer's N(R) covers both.
    let blk = [send_entry(ls, 4), send_entry(ls, 2)].concat();
    let a = b.ring(llc, &blk, b"PIU1PC", &[]);
    assert!(a.status.is_none() && a.halt.is_none());
    let sent: Vec<Vec<u8>> = wire.sent.borrow().iter().rev().take(2).rev().cloned().collect();
    assert_eq!(&sent[0][14..22], &[0x04, 0x04, 0x00, 0x00, b'P', b'I', b'U', b'1']);
    assert_eq!(&sent[1][14..20], &[0x04, 0x04, 0x02, 0x00, b'P', b'C']);
    wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x02])); // RR N(R)=1: one of two
    assert!(posted(&later(&mut b), "command").is_empty());
    wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x04])); // RR N(R)=2: both
    let ends = posted(&later(&mut b), "command");
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].0, 0);
    assert_eq!(&blob_of(&ends[0].1)[..0x10], &[0, 0, 0, 0, 0, 0, 0xcd, 0x10, 0, 0, 0x77, 0x77, 0, 2, 0, 0]);

    // An I-frame from the peer goes up as 0x4d10 under the station's correlator, and is
    // acknowledged (N3 = 1).
    wire.deliver(from_peer(&[0x04, 0x04, 0x00, 0x04, 0x2d, 0x00, 0x01]));
    let up = posted(&later(&mut b), "inbound");
    assert_eq!(up.len(), 1);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x01, 0x02]);
    assert_eq!(card.borrow().port.stations.list[0].sequence(), (2, 1, 2));

    // The peer disconnects: UA, and 0x4d01 up.
    wire.deliver(from_peer(&[0x04, 0x04, 0x53]));
    let sink = later(&mut b);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x73]);
    assert_eq!(posted(&sink, "inbound").len(), 1);
    assert_eq!(card.borrow().port.stations.list[0].state, llc2::State::Disconnected);
}

#[test]
fn an_xid_nobody_answers_ends_with_the_no_answer_status() {
    let (mut b, _wire, llc, _card) = port();
    let ls = open(&mut b, llc);
    let mut blk = vec![0u8; 0x10];
    blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
    blk[2..4].copy_from_slice(&XID_TEST.to_be_bytes());
    blk[8..12].copy_from_slice(&ls.to_be_bytes());
    // Too little room for the response: halts.
    let why = b.ring(llc, &blk, &[], &[(IN[0].0, 0x80)]).halted().to_string();
    assert!(why.contains("the host offers 0x80 bytes of DATA-IN"), "{why}");
    assert!(b.ring(llc, &blk, &[], &[(IN[0].0, 0x100)]).status.is_none());
    let mut last = None;
    for _ in 0..20 {
        b.step += 71 * llc2::TIMER_TICK.value();
        if let Some(e) = posted(&later(&mut b), "command").first() {
            last = Some(e.0);
            break;
        }
    }
    assert_eq!(last, Some(STATUS_XID_NO_ANSWER.value()));
}

/// The extended status the system sends: a null XID answer, and its XID3 answer to a remote
/// that called in.
const ANSWER_NULL: [u8; 16] = [0xd3, 0xe2, 0, 0, 0, 0, 0x8c, 0x20, 0, 0, 0, 0, 0, 0, 0, 0];
const ANSWER_XID3: [u8; 16] = [0xd3, 0xe2, 0, 0, 0, 0x44, 0x8c, 0x20, 0, 0, 0, 0, 0, 0, 0, 0];

#[test]
fn a_remote_that_calls_in_gets_a_station_the_system_then_names() {
    let (mut b, wire, llc, card) = port();
    wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
    let sink = later(&mut b);
    assert_eq!(posted(&sink, "inbound").len(), 1, "{:?}", sink.events);
    let (handle, provisional) = {
        let c = card.borrow();
        (c.port.stations.list[0].handle, c.port.stations.list[0].provisional)
    };
    assert_eq!((handle, provisional), (0xd3e2_0000, true));
    let mut p = params();
    p[llc2::param_off::REMOTE_MAC..llc2::param_off::REMOTE_MAC + 6].fill(0);
    let a = b.ring(llc, &open_block(2, handle, 9), &p, &[]);
    assert_eq!(a.completed(), 0);
    assert_eq!(&blob_of(a.record.as_ref().unwrap())[6..16], &[0xcc, 0x0a, 0xd3, 0xe2, 0, 0, 0, 0, 0, 9]);
    let c = card.borrow();
    let s = &c.port.stations.list[0];
    assert!(!s.provisional);
    assert_eq!((s.params.remote_mac, s.params.t1, s.correlator), (PEER, 10, 9));
}

#[test]
fn the_systems_answer_to_an_xid_command_is_the_xid_response() {
    let (mut b, wire, _llc, card) = port();
    // A remote calls in with a null XID command (P=1), and retries it before the answer: one
    // 0x4c20 goes up asking for an answer; the retry is dropped.  The system answers with a
    // null XID: an XID response, F = P, no information field.
    b.answers.push_back((ANSWER_NULL, Vec::new()));
    wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
    wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
    let sink = later(&mut b);
    assert_eq!(posted(&sink, "inbound").len(), 1, "{:?}", sink.events);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0xbf]);
    assert!(b.answers.is_empty());
    // The remote's XID3 command: asked again, answered with the system's XID3 from the reply
    // area.
    let xid3: Vec<u8> = (0..0x44u8).collect();
    b.answers.push_back((ANSWER_XID3, xid3.clone()));
    wire.deliver(from_peer(&[0x04, 0x04, 0xbf, 0x32, 0x44]));
    assert_eq!(posted(&later(&mut b), "inbound").len(), 1);
    let mut want = vec![0x04, 0x05, 0xbf];
    want.extend_from_slice(&xid3);
    assert_eq!(last_sent(&wire), want);
    let c = card.borrow();
    assert_eq!((c.port.stations.xid_asked, c.port.stations.xid_answered), (2, 2));
    assert!(c.port.stations.list[0].provisional, "the station is the system's to name");
    assert!(c.asked.is_empty(), "every request up answered");
}

/// A connection closed with requests up on it still unanswered: the card forgets them with the
/// connection, as it forgets the ones still queued for it, and keeps another connection's.
#[test]
fn a_closed_connection_drops_the_requests_up_it_waits_on() {
    let (_b, _wire, _llc, card) = port();
    {
        let mut c = card.borrow_mut();
        c.asked.push((0x107, Up { kind: UpKind::Station(0x107), block: vec![1] }));
        c.asked.push((0x108, Up { kind: UpKind::Station(0x108), block: vec![2] }));
        c.connection_closed(0x107);
    }
    let left: Vec<u32> = card.borrow().asked.iter().map(|(c, _)| *c).collect();
    assert_eq!(left, [0x108], "the closed connection's request forgotten, the other's kept");
}

#[test]
fn an_answer_that_declines_sends_nothing_and_closes_a_station_the_port_made() {
    let (mut b, wire, _llc, card) = port();
    let mut decline = ANSWER_NULL;
    decline[8..12].copy_from_slice(&3u32.to_be_bytes());
    b.answers.push_back((decline, Vec::new()));
    let before = wire.sent.borrow().len();
    wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
    later(&mut b);
    assert_eq!(wire.sent.borrow().len(), before);
    assert!(card.borrow().port.stations.list.is_empty());
    // Action 4: the port's own XID (IEEE 802.2, class 3, the station's window).
    let mut own = ANSWER_NULL;
    own[8..12].copy_from_slice(&4u32.to_be_bytes());
    b.answers.push_back((own, Vec::new()));
    wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
    later(&mut b);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0xbf, 0x81, 0x03, 0x02]);
    assert_eq!(card.borrow().port.stations.list.len(), 1);
}

#[test]
fn a_0x4c20_taken_with_no_answer_ends_the_request_and_a_retry_asks_again() {
    let (mut b, wire, _llc, card) = port();
    wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
    let sink = later(&mut b);
    assert!(lines(&sink).iter().any(|t| t.contains("! ") && t.contains("with no answer")), "{:?}", lines(&sink));
    wire.deliver(from_peer(&[0x04, 0x04, 0xbf]));
    assert_eq!(posted(&later(&mut b), "inbound").len(), 1);
    assert_eq!(card.borrow().port.stations.xid_asked, 2);
}

#[test]
fn a_sabme_for_a_station_not_connecting_asks_the_system() {
    let (mut b, wire, llc, card) = port();
    let _ls = open(&mut b, llc);
    // SABME and its retry before the answer: one 0x4d00, asking for an answer.
    wire.deliver(from_peer(&[0x04, 0x04, 0x7f]));
    wire.deliver(from_peer(&[0x04, 0x04, 0x7f]));
    let sink = later(&mut b);
    assert_eq!(posted(&sink, "inbound").len(), 1, "{:?}", sink.events);
    // The system takes it (d3e20000 0000 8d00 00000000): UA, F = P, and up.
    b.answers.push_back(([0xd3, 0xe2, 0, 0, 0, 0, 0x8d, 0x00, 0, 0, 0, 0, 0, 0, 0, 0], Vec::new()));
    wire.deliver(from_peer(&[0x04, 0x04, 0x7f]));
    assert_eq!(posted(&later(&mut b), "inbound").len(), 1);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x73]);
    assert_eq!(card.borrow().port.stations.list[0].state, llc2::State::Connected);
}

#[test]
fn a_segmented_send_goes_as_i_frames_and_completes_when_acknowledged() {
    let (mut b, wire, llc, _card) = port();
    let mut p = params();
    p[llc2::param_off::SEGMENTING] = 1;
    let ls = open_with(&mut b, llc, &p);
    b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
    wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
    later(&mut b);
    let mut blk = vec![0u8; 0x18];
    blk[0..4].copy_from_slice(&[0x00, 0x18, 0x0d, 0x12]);
    blk[4..8].copy_from_slice(&3u32.to_be_bytes());
    blk[8..12].copy_from_slice(&ls.to_be_bytes());
    blk[0x0c..0x15].copy_from_slice(&[0x2d, 0, 1, 0, 0, 0, 0x83, 1, 0]);
    let a = b.ring(llc, &blk, &[0x60, 0, 0], &[]);
    assert!(a.status.is_none() && a.halt.is_none(), "{:?}", a.halt);
    assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x00, 0x00, 0x2d, 0, 1, 0, 0, 0, 0x83, 1, 0, 0x60, 0, 0]);
    wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x02]));
    let ends = posted(&later(&mut b), "command");
    assert_eq!(ends.len(), 1);
    assert_eq!(&blob_of(&ends[0].1)[..0x10], &[0, 0, 0, 0, 0, 0, 0xcd, 0x12, 0, 0, 0, 0, 0, 1, 0, 0]);
    // and segments from the peer go up as one PIU
    wire.deliver(from_peer(&[0x04, 0x04, 0x00, 0x02, 0x28, 0, 1, 2, 0, 8, 0x03, 0x80, 0x00, 1, 2]));
    wire.deliver(from_peer(&[0x04, 0x04, 0x02, 0x02, 0x24, 0, 1, 2, 0, 8, 3, 4]));
    let up = posted(&later(&mut b), "inbound");
    assert_eq!(up.len(), 1, "first and last segment: one PIU up");
}

#[test]
fn test_and_ieee_xid_commands_are_answered_by_the_port() {
    let (mut b, wire, _llc, _card) = port();
    wire.deliver(from_peer(&[0x04, 0x04, 0xf3, 0x68, 0x69]));
    later(&mut b);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0xf3, 0x68, 0x69]);
    wire.deliver(from_peer(&[0x04, 0x04, 0xbf, 0x81, 0x01, 0x0e]));
    later(&mut b);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0xbf, 0x81, 0x03, 0x0e]);
    // TEST to the null SAP: echoed from it; responses to it are dropped.
    wire.deliver(from_peer(&[0x00, 0x04, 0xf3, 0x61]));
    later(&mut b);
    assert_eq!(last_sent(&wire), vec![0x04, 0x01, 0xf3, 0x61]);
    let n = wire.sent.borrow().len();
    wire.deliver(from_peer(&[0x00, 0x05, 0xf3]));
    later(&mut b);
    assert_eq!(wire.sent.borrow().len(), n);
}

#[test]
fn a_held_command_whose_connection_closes_is_dropped_with_its_station() {
    let (mut b, wire, llc, card) = port();
    let ls = open(&mut b, llc);
    let a = b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
    assert!(a.status.is_none());
    assert_eq!(b.bus.units[0].parked(), 1);
    b.close(llc);
    assert_eq!(b.bus.units[0].parked(), 0);
    assert!(card.borrow().port.stations.list.is_empty());
    // The UA that would have answered it finds no station: nothing is posted.
    wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
    assert!(posted(&later(&mut b), "command").is_empty());
}

/// With no station open to a remote, the SAP is in the disconnected mode: a response from it
/// (a UA after the station closed) is ignored, and its I or supervisory commands and DISC are
/// answered with DM, F = P.
#[test]
fn a_frame_no_station_is_open_to_is_the_disconnected_modes() {
    let (mut b, wire, llc, card) = port();
    let ls = open(&mut b, llc);
    let mut close = vec![0u8; 0x10];
    close[0..2].copy_from_slice(&0x10u16.to_be_bytes());
    close[2..4].copy_from_slice(&CLOSE_STATION.to_be_bytes());
    close[6..8].copy_from_slice(&2u16.to_be_bytes());
    close[8..12].copy_from_slice(&ls.to_be_bytes());
    close[12..16].copy_from_slice(&0xe2c1_d704u32.to_be_bytes());
    b.ring(llc, &close, &[], &[]).completed();
    assert!(card.borrow().port.stations.list.is_empty());
    let n = wire.sent.borrow().len();
    wire.deliver(from_peer(&[0x04, 0x05, 0x73])); // UA, F=1
    later(&mut b);
    assert_eq!(wire.sent.borrow().len(), n, "a response is ignored");
    wire.deliver(from_peer(&[0x04, 0x04, 0x53])); // DISC, P=1
    later(&mut b);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x1f], "DM, F=1");
    wire.deliver(from_peer(&[0x04, 0x04, 0x01, 0x00])); // RR, P=0
    later(&mut b);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x0f], "DM, F=0");
    wire.deliver(from_peer(&[0x04, 0x04, 0x00, 0x01, 0xaa])); // I, P=1
    later(&mut b);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x1f]);
    assert_eq!(wire.sent.borrow().len(), n + 3);
}

#[test]
fn local_busy_sends_rnr_and_rr_and_completes_with_the_correlator() {
    let (mut b, wire, llc, card) = port();
    let ls = connected(&mut b, &wire, llc);
    let busy = |ls: u32, on: u8| {
        let mut blk = vec![0u8; LOCAL_BUSY_BLOCK_LEN];
        blk[0..2].copy_from_slice(&(LOCAL_BUSY_BLOCK_LEN as u16).to_be_bytes());
        blk[2..4].copy_from_slice(&LOCAL_BUSY.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        blk[12] = on;
        blk
    };
    let a = b.ring(llc, &busy(ls, 1), &[], &[]);
    assert_eq!(a.completed(), 0);
    assert_eq!(&blob_of(a.record.as_ref().unwrap())[6..12], &[0xcd, 0x50, 0, 0, 0x77, 0x77]);
    assert_eq!(last_sent(&wire), vec![0x04, 0x05, 0x05, 0x00], "RNR, a response, F=0, N(R) 0");
    // An I-frame meanwhile is not taken: nothing goes up.
    wire.deliver(from_peer(&[0x04, 0x04, 0x00, 0x00, 0x2d, 0, 1]));
    assert!(posted(&later(&mut b), "inbound").is_empty());
    assert!(card.borrow().port.stations.list[0].local_busy());
    // Cleared: RR as a command with P=1.
    assert_eq!(b.ring(llc, &busy(ls, 0), &[], &[]).completed(), 0);
    assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x01, 0x01]);
    // A handle of no station: refused.
    let (status, _) = refused(b.ring(llc, &busy(ls + 1, 1), &[], &[]));
    assert_eq!(status, 0x3300_2a4d);
}

#[test]
fn the_remotes_busy_state_goes_up_as_0x4d50() {
    let (mut b, wire, llc, _card) = port();
    connected(&mut b, &wire, llc);
    wire.deliver(from_peer(&[0x04, 0x05, 0x05, 0x00])); // RNR
    assert_eq!(posted(&later(&mut b), "inbound").len(), 1, "0x4d50, busy");
    wire.deliver(from_peer(&[0x04, 0x05, 0x05, 0x00]));
    assert!(posted(&later(&mut b), "inbound").is_empty(), "no change, nothing up");
    wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x00])); // RR
    assert_eq!(posted(&later(&mut b), "inbound").len(), 1, "0x4d50, not busy");
}

#[test]
fn a_refused_open_station_ends_with_its_status_and_blob() {
    let (mut b, _wire, llc, card) = port();
    open(&mut b, llc);
    let nothing = [0xcc, 0x0a, 0, 0, 0, 0, 0, 0, 0, 0];
    // A second station to the same remote and SAPs: the blob names the one open already.
    let (status, blob) = refused(b.ring(llc, &open_block(4, 0xe2c1_d704, 0x8888), &params(), &[]));
    assert_eq!((status, &blob[6..16]), (0x3300_2005, &[0xcc, 0x0a, 0xd3, 0xe2, 0, 0, 0, 0, 0x77, 0x77][..]));
    // A SAP handle of no open SAP.
    let (status, blob) = refused(b.ring(llc, &open_block(4, 0xe2c1_d712, 0x8888), &params(), &[]));
    assert_eq!((status, &blob[6..16]), (0x3300_2aa9, &nothing[..]));
    // A SAP the vary-on opened for LLC type 1 only.
    open_saps(&mut b, llc, &[(0x12, 0x01, 0)]);
    let (status, _) = refused(b.ring(llc, &open_block(4, 0xe2c1_d712, 0x8888), &params(), &[]));
    assert_eq!(status, 0x3300_2a59);
    assert_eq!(card.borrow().port.stations.list.len(), 1);
}

#[test]
fn a_refused_connect_disconnect_or_send_ends_with_its_status() {
    let (mut b, wire, llc, _card) = port();
    let ls = open(&mut b, llc);
    let (status, blob) = refused(b.ring(llc, &cmd12(CONNECT, 0xd3e2_0009), &[], &[]));
    assert_eq!((status, &blob[6..12]), (0x3300_2a4d, &[0xcd, 0x00, 0, 0, 0, 0][..]));
    let (status, _) = refused(b.ring(llc, &send_entry(ls, 2), b"PC", &[]));
    assert_eq!(status, 0x3300_2a5e, "not connected");
    b.ring(llc, &cmd12(CONNECT, ls), &[], &[]);
    wire.deliver(from_peer(&[0x04, 0x05, 0x73]));
    later(&mut b);
    let (status, _) = refused(b.ring(llc, &cmd12(CONNECT, ls), &[], &[]));
    assert_eq!(status, 0x4300_2a7c, "connected already");
    let big = vec![0u8; 0x5d9];
    let (status, _) = refused(b.ring(llc, &send_entry(ls, big.len() as u16), &big, &[]));
    assert_eq!(status, 0x3300_2a5d, "an I-field longer than the station's largest");
    assert_eq!(b.bus.units[0].parked(), 0);
}

/// A frame lost on the wire: the reply timer runs out, the station polls, and the peer's
/// answer brings the frame again.
#[test]
fn a_lost_frame_is_recovered_by_the_reply_timer_and_a_poll() {
    let (mut b, wire, llc, _card) = port();
    let ls = connected(&mut b, &wire, llc);
    let a = b.ring(llc, &send_entry(ls, 3), b"one", &[]);
    assert!(a.status.is_none());
    assert_eq!(&last_sent(&wire)[4..], b"one");
    // nothing answers: T1 (one second) on, a poll, RR P=1
    b.step += 11 * llc2::TIMER_TICK.value();
    later(&mut b);
    assert_eq!(last_sent(&wire), vec![0x04, 0x04, 0x01, 0x01]);
    // the peer has received nothing: RR F=1 N(R)=0; the frame goes again
    wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x01]));
    later(&mut b);
    assert_eq!(last_sent(&wire), [&[0x04, 0x04, 0x00, 0x00][..], b"one"].concat());
    wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x02]));
    let ends = posted(&later(&mut b), "command");
    assert_eq!((ends.len(), ends[0].0), (1, 0));
}

/// Polls nobody answers take the link down after N2 of them: the station is disconnected and
/// the system is told.
#[test]
fn unanswered_polls_take_the_link_down_after_n2() {
    let (mut b, wire, llc, card) = port();
    let ls = connected(&mut b, &wire, llc);
    b.ring(llc, &send_entry(ls, 1), b"x", &[]);
    let mut up = 0;
    for _ in 0..40 {
        b.step += 11 * llc2::TIMER_TICK.value();
        up += posted(&later(&mut b), "inbound").len();
        if card.borrow().port.stations.list[0].state == llc2::State::Disconnected {
            break;
        }
    }
    assert_eq!(card.borrow().port.stations.list[0].state, llc2::State::Disconnected);
    assert!(up >= 1, "the system is told the station went down");
}

/// A SABME nobody answers fails the connect after its retries.
#[test]
fn a_sabme_nobody_answers_fails_after_the_connect_retries() {
    let (mut b, wire, llc, _card) = port();
    let ls = open(&mut b, llc);
    let before = wire.sent.borrow().len();
    assert!(b.ring(llc, &cmd12(CONNECT, ls), &[], &[]).status.is_none());
    let mut end = None;
    for _ in 0..40 {
        b.step += 71 * llc2::TIMER_TICK.value();
        if let Some(e) = posted(&later(&mut b), "command").first() {
            end = Some(e.0);
            break;
        }
    }
    assert!(end.is_some_and(|s| s != 0), "the connect failed: {end:?}");
    let sabmes = wire.sent.borrow()[before..].iter().filter(|f| f[14..17] == [0x04, 0x04, 0x7f]).count();
    assert_eq!(sabmes, 1 + 10, "one SABME and N_connect retries");
}

/// The peer's FRMR ends the sends held, tells the system, and disconnects the station.
#[test]
fn a_frmr_received_ends_the_sends_tells_the_system_and_disconnects() {
    let (mut b, wire, llc, card) = port();
    let ls = connected(&mut b, &wire, llc);
    assert!(b.ring(llc, &send_entry(ls, 2), b"PC", &[]).status.is_none());
    wire.deliver(from_peer(&[0x04, 0x05, 0x87, 0x00, 0x02, 0x00, 0x01]));
    let sink = later(&mut b);
    let ends = posted(&sink, "command");
    assert_eq!(ends.len(), 1, "the held send ended");
    assert_ne!(ends[0].0, 0);
    assert!(!posted(&sink, "inbound").is_empty(), "the system is told");
    assert_ne!(card.borrow().port.stations.list[0].state, llc2::State::Connected);
}

/// A station idle past its inactivity timer polls, once an interval.
#[test]
fn an_idle_station_sends_one_poll_per_inactivity_interval() {
    let (mut b, wire, llc, _card) = port();
    connected(&mut b, &wire, llc);
    let n = wire.sent.borrow().len();
    b.step += 101 * llc2::TIMER_TICK.value();
    later(&mut b);
    let polls = wire.sent.borrow()[n..].iter().filter(|f| f[14..18] == [0x04, 0x04, 0x01, 0x01]).count();
    assert_eq!(polls, 1);
    wire.deliver(from_peer(&[0x04, 0x05, 0x01, 0x01]));
    later(&mut b);
    assert_eq!(wire.sent.borrow().len(), n + 1, "an answered poll sends nothing more until the next interval");
}

/// The communications trace records the frames the stations take and what the port answers.
#[test]
fn the_communications_trace_records_what_stations_take_and_what_the_port_answers() {
    let (mut b, wire, llc, card) = port();
    let start = crate::testing::block_of("00180101001800000000000000000300102c010005ea0000");
    assert_eq!(b.ring(llc, &start, &[0; 24], &[]).completed(), 0);
    connected(&mut b, &wire, llc);
    let before = card.borrow().port.trace.records;
    // An I-frame from the peer (up, and the RR the port answers): two records.
    wire.deliver(from_peer(&[0x04, 0x04, 0x00, 0x00, 0x2d, 0, 1]));
    later(&mut b);
    assert_eq!(card.borrow().port.trace.records, before + 2);
    // A TEST the port answers itself: received and sent.
    wire.deliver(from_peer(&[0x04, 0x04, 0xf3, 0x61]));
    later(&mut b);
    assert_eq!(card.borrow().port.trace.records, before + 4);
}
