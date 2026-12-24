//! What a hostile or broken wire may send the 2617: nothing it sends halts, panics or hangs the
//! port, or grows what the port holds without bound.  Every case is fed to the port in each of
//! its states -- no SAP open, the vary-on's SAPs open, the IP assist on, an LLC type 2 station
//! connected -- and a seeded fuzz loop runs random frames through all four.  The port is the
//! one the CISC machine's 2617 runs too ([`AcmePort::receive`]); the card around it queues what
//! goes up as the RISC bus takes it.

use std::cell::RefCell;
use std::rc::Rc;

use super::tests::*;
use super::*;
use crate::lan::{llc2, stations, ArpEntry, IpFraming};
use crate::testing::Bench;
use solstice_devices::ethernet::MAX_FRAME;

/// The remote station the connected station talks to.
const PEER: [u8; 6] = [0x02, 0x00, 0x35, 0x26, 0x17, 0x0b];
/// Another station on the wire, not the port's peer.
const OTHER: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0x77];
const BCAST: [u8; 6] = [0xff; 6];
/// An IP multicast group, and an 802 group address no one joined.
const IP_MCAST: [u8; 6] = [0x01, 0x00, 0x5e, 0x00, 0x00, 0x01];
const GROUP: [u8; 6] = [0x03, 0x00, 0x00, 0x00, 0x00, 0x01];
/// The system's address once the IP assist is on.
const ME: [u8; 4] = [10, 99, 0, 2];

/// The port's states the wire's frames are fed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    NoSap,
    Saps,
    Assist,
    Station,
}

const STATES: [State; 4] = [State::NoSap, State::Saps, State::Assist, State::Station];

/// A frame from `src` to `dst` with type/length field `tl` and `body` after it.
fn eth(dst: [u8; 6], src: [u8; 6], tl: u16, body: &[u8]) -> Vec<u8> {
    let mut f = dst.to_vec();
    f.extend_from_slice(&src);
    f.extend_from_slice(&tl.to_be_bytes());
    f.extend_from_slice(body);
    f
}

/// An 802.3 frame carrying `llc`, its length field the LLC's own.
fn llc_frame(dst: [u8; 6], src: [u8; 6], llc: &[u8]) -> Vec<u8> {
    eth(dst, src, llc.len() as u16, llc)
}

/// A SNAP frame: `AA AA 03`, `oui`, `kind`, `body`.
fn snap(dst: [u8; 6], oui: [u8; 3], kind: u16, body: &[u8]) -> Vec<u8> {
    let mut llc = vec![0xaa, 0xaa, 0x03];
    llc.extend_from_slice(&oui);
    llc.extend_from_slice(&kind.to_be_bytes());
    llc.extend_from_slice(body);
    llc_frame(dst, PEER, &llc)
}

/// The parameters of a station opened to [`PEER`] SAP 04, FID2 segmenting.
fn station_params() -> Vec<u8> {
    let mut p = vec![0u8; 0x40];
    p[llc2::param_off::REMOTE_MAC..llc2::param_off::REMOTE_MAC + 6].copy_from_slice(&PEER);
    p[llc2::param_off::REMOTE_SAP] = 0x04;
    for (o, v) in [(0x18, 100u8), (0x19, 10), (0x1a, 1), (0x1b, 10), (0x1c, 1), (0x1d, 2), (0x1f, 1), (0x20, 70), (0x21, 10)] {
        p[o] = v;
    }
    p[llc2::param_off::SEGMENTING] = 1;
    p
}

fn cmd12(c: u16, handle: u32) -> Vec<u8> {
    let mut blk = vec![0u8; 0x0c];
    blk[0..2].copy_from_slice(&0x0cu16.to_be_bytes());
    blk[2..4].copy_from_slice(&c.to_be_bytes());
    blk[8..12].copy_from_slice(&handle.to_be_bytes());
    blk
}

/// A card in one of its states, with its wire, on the bench that brought it there.
struct Rig {
    state: State,
    card: Rc<RefCell<Lan2617Ioa>>,
    wire: solstice_devices::FakePort,
    _bench: Bench,
    step: u64,
}

impl Rig {
    fn new(state: State) -> Rig {
        let (mut b, wire, card, llc) = line_up();
        if state != State::NoSap {
            assert_eq!(open_saps(&mut b, llc, &VARY_ON_SAPS), 0);
        }
        if matches!(state, State::Saps | State::Assist) {
            assert_eq!(register_ip_saps(&mut b, llc, 0xa0), 0);
        }
        if state == State::Assist {
            assert_eq!(strtcp(&mut b, llc, ME), 0);
        }
        if state == State::Station {
            // Open the station, connect it: SABME out, the peer's UA in.
            let p = station_params();
            let mut blk = vec![0u8; 0x10];
            blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
            blk[2..4].copy_from_slice(&stations::OPEN_STATION.to_be_bytes());
            blk[4..6].copy_from_slice(&(p.len() as u16).to_be_bytes());
            blk[6..8].copy_from_slice(&4u16.to_be_bytes());
            blk[8..12].copy_from_slice(&0xe2c1_d704u32.to_be_bytes());
            blk[12..16].copy_from_slice(&0x0000_7777u32.to_be_bytes());
            assert_eq!(b.ring(llc, &blk, &p, &[]).completed(), 0);
            let ls = card.borrow().port.stations.list[0].handle;
            b.ring(llc, &cmd12(stations::CONNECT, ls), &[], &[]);
            wire.deliver(llc_frame(MAC, PEER, &[0x04, 0x05, 0x73]));
            run(&mut b, 200_000 + 2 * WIRE_LOOK.value());
            assert!(card.borrow().port.stations.list[0].state == llc2::State::Connected, "the station is connected");
        }
        wire.sent.borrow_mut().clear();
        let step = b.step + 1;
        Rig { state, card, wire, _bench: b, step }
    }

    /// Deliver `frames` to the port one by one, then let the card run its timers and hand the
    /// bus what is due, the guest taking each record as it comes; what went up.
    fn feed(&mut self, frames: &[Vec<u8>]) -> Vec<InboundRecord> {
        let before = self.card.borrow().port.counts.frames_in;
        let mut up = Vec::new();
        for f in frames {
            self.step += 10;
            let mut c = self.card.borrow_mut();
            c.port.receive(f, self.step);
            up.extend(self.take(&mut c));
        }
        // A tick later: the timers the frames started run on.
        self.step += WIRE_LOOK.value();
        let mut c = self.card.borrow_mut();
        up.extend(self.take(&mut c));
        drop(c);
        self.wire.sent.borrow_mut().clear();
        assert_eq!(self.card.borrow().port.counts.frames_in, before + frames.len() as u64, "{:?}: every frame is counted", self.state);
        self.assert_bounded();
        up
    }

    /// One tick of the card at the rig's step, each record it hands the bus taken by the guest.
    fn take(&self, c: &mut Lan2617Ioa) -> Vec<InboundRecord> {
        let recs = c.tick(self.step);
        let wire = [0, 0, 0, 0x02, 0, 0, 0, 0, 0, 0, 0, 0];
        for r in &recs {
            c.inbound_taken(&Taken { conn: r.conn, step: self.step, wire: &wire, buffer: &r.buffer, ext: None, reply: &[] });
        }
        c.drain_notes();
        recs
    }

    /// Nothing the port holds for the wire's sake has grown past its bound.
    fn assert_bounded(&self) {
        let c = self.card.borrow();
        let p = &c.port;
        let held: usize = p.ip.waiting.iter().map(|w| w.held.len()).sum();
        assert!(held <= super::super::ip::ARP_HELD_MAX * p.ip.waiting.len().max(1), "{held} datagrams wait for ARP");
        assert!(p.ip.arp.len() <= crate::lan::ARP_CACHE_MAX.value(), "{} ARP entries", p.ip.arp.len());
        assert!(p.stations.list.len() <= stations::STATION_MAX.value(), "{} stations", p.stations.list.len());
        assert!(p.stations.held() <= 4, "{} held station commands", p.stations.held());
        assert!(p.up.is_empty() && p.tx.is_empty(), "the port's requests and frames are handed on");
        assert!(c.queued.len() <= 4, "{} records queued", c.queued.len());
        assert!(c.asked.len() <= 4, "{} records the guest never took", c.asked.len());
        assert!(!p.trace.running());
    }
}

/// Feed `frames` to a fresh card in each state, one at a time (the checks in [`Rig::feed`]);
/// what each state sent up.
fn in_every_state(frames: &[Vec<u8>]) -> Vec<(State, Vec<InboundRecord>, Rig)> {
    STATES
        .iter()
        .map(|&s| {
            let mut rig = Rig::new(s);
            let mut up = Vec::new();
            for f in frames {
                up.extend(rig.feed(std::slice::from_ref(f)));
            }
            (s, up, rig)
        })
        .collect()
}

/// Every frame in `frames`, to the port, to broadcast, to an IP multicast group, to an 802
/// group and to another station; and from our own address.
fn every_destination(frames: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for f in frames {
        for dst in [MAC, BCAST, IP_MCAST, GROUP, OTHER] {
            let mut g = f.clone();
            let n = g.len().min(6);
            g[..n].copy_from_slice(&dst[..n]);
            out.push(g.clone());
            if g.len() >= 12 {
                g[6..12].copy_from_slice(&MAC);
                out.push(g);
            }
        }
    }
    out
}

/// No record composed from a frame is longer than a page.
fn within_a_page(s: State, up: &[InboundRecord]) {
    assert!(up.iter().all(|r| r.buffer.len() <= solstice_bus::iommu::PAGE_LEN), "{s:?}");
}

#[test]
fn runts_are_dropped_and_counted_in_every_state() {
    let mut frames = Vec::new();
    for len in [0usize, 1, 6, 12, 13] {
        for tl in [0x0800u16, 0x0806, 0x88b5, 0x8137, 0x0000, 0x0003, 0x05dc, 0x05ff] {
            let mut f = eth(MAC, PEER, tl, &[0xaa, 0xaa, 0x03]);
            f.resize(len, 0);
            frames.push(f);
        }
    }
    let n = frames.len() as u64;
    for (s, up, rig) in in_every_state(&frames) {
        assert!(up.is_empty(), "{s:?}: nothing shorter than a whole header goes anywhere");
        let c = &rig.card.borrow().port.counts;
        assert_eq!((c.frames_dropped, c.rx_undelivered, c.frames_ignored), (n, n, 0), "{s:?}");
    }
}

#[test]
fn frames_longer_than_the_adapter_takes_are_dropped_in_every_state() {
    let mut frames = Vec::new();
    for len in [MAX_FRAME + 1, MAX_FRAME + 4, 9000, 65_536] {
        for tl in [0x0800u16, 0x0806, 0x88b5, 0x05dc, 0x0003] {
            let mut body = vec![0x45, 0, 0xff, 0xff, 0, 0, 0, 0, 64, 17, 0, 0, 10, 99, 0, 1, 10, 99, 0, 2];
            if tl < 0x0600 {
                body = [&[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x00][..], &body].concat();
            }
            let mut f = eth(MAC, PEER, tl, &body);
            f.resize(len, 0x5a);
            frames.push(f);
        }
    }
    let frames = every_destination(&frames);
    for (s, up, rig) in in_every_state(&frames) {
        assert!(up.is_empty(), "{s:?}: nothing longer than the adapter takes goes up");
        let c = &rig.card.borrow().port.counts;
        assert_eq!(c.frames_dropped, frames.len() as u64, "{s:?}");
        if s != State::Station {
            // (the connected station's own UA is the one frame its port counted in)
            assert_eq!(rig.card.borrow().port.mib.interface, Default::default(), "{s:?}: the interface counts none of them in");
        }
    }
}

#[test]
fn an_8023_length_that_disagrees_with_the_frame_is_not_read_past() {
    let mut frames = Vec::new();
    // UI to the station's SAP, SNAP IPv4 and SNAP ARP, and an LLC2 RR: the length field
    // from 0 to well past the frame, in a padded 60-byte frame and an unpadded one.
    let ip = [0x45u8, 0, 0, 28, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 0, 1, 10, 99, 0, 2, 8, 0, 0, 0, 0, 0, 0, 0];
    let snap_ip = [&[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x00][..], &ip].concat();
    let arp = arp_body(1, 0x0800, 6, 4, 1, PEER, [10, 99, 0, 1], ME);
    let snap_arp = [&[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x06][..], &arp].concat();
    for llc in [vec![0x04, 0x04, 0x03, 1, 2, 3], snap_ip, snap_arp, vec![0x04, 0x05, 0x01, 0x00]] {
        let n = llc.len() as i32;
        for delta in [-100, -n, -n + 1, -n + 2, -n + 3, -1, 1, 2, 40, 1000, 0x5dc] {
            let tl = (n + delta).clamp(0, 0x05ff) as u16;
            let f = eth(MAC, PEER, tl, &llc);
            frames.push(f.clone());
            let mut padded = f;
            padded.resize(60, 0);
            frames.push(padded);
        }
    }
    for (s, up, _) in in_every_state(&every_destination(&frames)) {
        within_a_page(s, &up);
    }
}

#[test]
fn a_length_or_type_in_the_gap_between_8023_and_ethernet_ii_is_dropped() {
    let mut frames = Vec::new();
    for tl in [0x05ddu16, 0x05de, 0x05f0, 0x05fe, 0x05ff] {
        for len in [60usize, 1500, MAX_FRAME] {
            for body in [&[0x04u8, 0x04, 0x03][..], &[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x00, 0x45], &[0x00, 0x00, 0xe3], &[0xff, 0x04, 0xaf, 0x81, 1, 2]] {
                let mut f = eth(MAC, PEER, tl, body);
                f.resize(len, 0x45);
                frames.push(f);
            }
        }
    }
    for (s, up, _) in in_every_state(&every_destination(&frames)) {
        assert!(up.is_empty(), "{s:?}: a length past what an 802.3 frame carries is no frame's");
    }
}

#[test]
fn an_llc_header_cut_short_is_dropped() {
    let mut frames = Vec::new();
    for dsap in [0x04u8, 0xaa, 0x00, 0xff, 0x12] {
        // After the DSAP; after the SSAP; with an I-frame's and an S-frame's control byte
        // missing its second byte -- each as the length field says and as the frame ends.
        for llc in [vec![dsap], vec![dsap, 0x04], vec![dsap, 0x04, 0x00], vec![dsap, 0x05, 0x01], vec![dsap, 0x04, 0x0a], vec![dsap, 0x05, 0x09]] {
            frames.push(llc_frame(MAC, PEER, &llc));
            let mut padded = llc_frame(MAC, PEER, &llc);
            padded.resize(60, 0);
            frames.push(padded);
        }
    }
    for (s, up, _) in in_every_state(&every_destination(&frames)) {
        assert!(up.is_empty(), "{s:?}: {} records", up.len());
    }
}

#[test]
fn group_null_and_global_saps_are_never_a_stations() {
    let mut frames = Vec::new();
    for dsap in [0x00u8, 0x01, 0x05, 0xab, 0xfe, 0xff] {
        for (ssap, control, info) in [
            (0x04u8, 0xe3u8, vec![]),
            (0x04, 0xf3, vec![1, 2, 3]),
            (0x05, 0xe3, vec![]),
            (0x04, 0xaf, vec![0x81, 0x01, 0x02]),
            (0x04, 0xbf, vec![0x81]),
            (0x04, 0xbf, vec![0x32, 0x40]),
            (0x04, 0x03, vec![9; 10]),
            (0x04, 0x7f, vec![]),
            (0x04, 0x43, vec![]),
            (0x04, 0x87, vec![1]),
            (0x04, 0x00, vec![]),
            (0x04, 0x01, vec![]),
            (0x00, 0xe3, vec![]),
            (0xff, 0xe3, vec![]),
        ] {
            let mut llc = vec![dsap, ssap, control];
            if control & 1 == 0 || control & 3 == 1 {
                llc.push(0x00);
            }
            llc.extend_from_slice(&info);
            frames.push(llc_frame(MAC, PEER, &llc));
        }
    }
    for (s, _, rig) in in_every_state(&every_destination(&frames)) {
        let c = rig.card.borrow();
        assert!(c.port.stations.list.iter().all(|st| st.sap == 0x04), "{s:?}: no station on a group, null or global SAP");
        if s != State::Station {
            assert!(c.port.stations.list.is_empty(), "{s:?}");
        }
    }
}

#[test]
fn snap_with_any_oui_an_unknown_type_or_cut_short_is_handled() {
    let ip = [0x45u8, 0, 0, 28, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 0, 1, 10, 99, 0, 2, 8, 0, 0, 0, 0, 0, 0, 0];
    let mut frames = Vec::new();
    for oui in [[0, 0, 0], [0x08, 0x00, 0x07], [0xff, 0xff, 0xff]] {
        for kind in [0x0800u16, 0x0806, 0x1234, 0x8137, 0x0000, 0x05dc] {
            frames.push(snap(MAC, oui, kind, &ip));
        }
    }
    // Cut after each byte of the SNAP header, by the length field and by the frame's end.
    let whole = snap(MAC, [0, 0, 0], 0x0800, &ip);
    for cut in 14..22 {
        let mut f = whole[..cut].to_vec();
        f[12..14].copy_from_slice(&((cut - 14) as u16).to_be_bytes());
        frames.push(f.clone());
        f.resize(60, 0);
        frames.push(f);
        let mut g = whole[..cut].to_vec();
        g[12..14].copy_from_slice(&((whole.len() - 14) as u16).to_be_bytes());
        frames.push(g);
    }
    for (s, up, _) in in_every_state(&every_destination(&frames)) {
        within_a_page(s, &up);
    }
}

/// An ARP packet: `hw`, `proto`, `hlen`, `plen`, `op`, sender and target.
// One argument per ARP field: each hostile case varies a different one.
#[allow(clippy::too_many_arguments)]
fn arp_body(hw: u16, proto: u16, hlen: u8, plen: u8, op: u16, smac: [u8; 6], sip: [u8; 4], tip: [u8; 4]) -> Vec<u8> {
    let mut a = hw.to_be_bytes().to_vec();
    a.extend_from_slice(&proto.to_be_bytes());
    a.extend_from_slice(&[hlen, plen]);
    a.extend_from_slice(&op.to_be_bytes());
    a.extend_from_slice(&smac);
    a.extend_from_slice(&sip);
    a.extend_from_slice(&[0; 6]);
    a.extend_from_slice(&tip);
    a
}

#[test]
fn arp_cut_short_misshapen_of_an_unknown_op_or_from_ourselves_is_not_learned() {
    let host = [10, 99, 0, 1];
    let mut bodies = Vec::new();
    let good = arp_body(1, 0x0800, 6, 4, 1, PEER, host, ME);
    for cut in [0usize, 1, 7, 8, 14, 18, 24, 27] {
        bodies.push(good[..cut].to_vec());
    }
    for (hlen, plen) in [(0u8, 0u8), (4, 6), (6, 16), (255, 255), (16, 4)] {
        bodies.push(arp_body(1, 0x0800, hlen, plen, 1, PEER, host, ME));
    }
    for (hw, proto) in [(0u16, 0x0800u16), (6, 0x86dd), (0xffff, 0x0800), (1, 0x86dd), (1, 0)] {
        bodies.push(arp_body(hw, proto, 6, 4, 1, PEER, host, ME));
    }
    for op in [0u16, 3, 8, 0xffff] {
        bodies.push(arp_body(1, 0x0800, 6, 4, op, PEER, host, ME));
    }
    // From ourselves; claiming our address from another station; a probe; a broadcast sender.
    bodies.push(arp_body(1, 0x0800, 6, 4, 1, MAC, ME, ME));
    bodies.push(arp_body(1, 0x0800, 6, 4, 2, MAC, ME, host));
    bodies.push(arp_body(1, 0x0800, 6, 4, 2, PEER, ME, ME));
    bodies.push(arp_body(1, 0x0800, 6, 4, 1, PEER, [0, 0, 0, 0], ME));
    bodies.push(arp_body(1, 0x0800, 6, 4, 2, BCAST, host, ME));
    bodies.push(arp_body(1, 0x0800, 6, 4, 2, IP_MCAST, [10, 99, 0, 255], ME));
    let mut frames = Vec::new();
    for b in &bodies {
        frames.push(eth(MAC, PEER, 0x0806, b));
        frames.push(snap(MAC, [0, 0, 0], 0x0806, b));
    }
    for (s, _, rig) in in_every_state(&every_destination(&frames)) {
        let c = rig.card.borrow();
        assert!(!c.port.ip.arp.contains_key(&ME), "{s:?}: the system's own address is never learned");
        for (ip, ArpEntry { mac, .. }) in &c.port.ip.arp {
            assert!(*mac != MAC && mac[0] & 1 == 0, "{s:?}: {ip:?} learned at {mac:?}");
        }
    }
}

#[test]
fn arp_cut_short_or_not_ethernet_ipv4_is_neither_learned_nor_answered() {
    let good = arp_body(1, 0x0800, 6, 4, 1, PEER, [10, 99, 0, 1], ME);
    let mut bodies: Vec<Vec<u8>> = [0usize, 1, 7, 8, 14, 18, 24, 27].iter().map(|&n| good[..n].to_vec()).collect();
    for (hw, proto, hlen, plen) in [(1u16, 0x0800u16, 4u8, 6u8), (1, 0x0800, 0, 0), (0, 0x0800, 6, 4), (1, 0x86dd, 6, 4)] {
        bodies.push(arp_body(hw, proto, hlen, plen, 1, PEER, [10, 99, 0, 1], ME));
    }
    let mut rig = Rig::new(State::Assist);
    let frames: Vec<Vec<u8>> = bodies.iter().map(|b| eth(MAC, PEER, 0x0806, b)).collect();
    let up = rig.feed(&frames);
    let c = rig.card.borrow();
    assert!(up.is_empty(), "ARP is the IP assist's while it runs, never unit data");
    assert_eq!(c.port.counts.frames_out, 0, "none answered");
    assert!(c.port.ip.arp.is_empty());
}

#[test]
fn ipv4_cut_short_misshapen_or_fragmented_is_handled() {
    let dgram = |ihl_ver: u8, total: u16, frag: u16, proto: u8, dst: [u8; 4], len: usize| {
        let mut d = vec![ihl_ver, 0];
        d.extend_from_slice(&total.to_be_bytes());
        d.extend_from_slice(&[0, 1]);
        d.extend_from_slice(&frag.to_be_bytes());
        d.extend_from_slice(&[64, proto, 0, 0, 10, 99, 0, 1]);
        d.extend_from_slice(&dst);
        d.resize(len, 0x11);
        d
    };
    let mut ds = Vec::new();
    for len in [0usize, 1, 3, 9, 19] {
        ds.push(dgram(0x45, 40, 0, 6, ME, len));
    }
    for ihl in [0x40u8, 0x41, 0x44, 0x4f, 0x65, 0x05, 0xf5] {
        ds.push(dgram(ihl, 40, 0, 6, ME, 40));
    }
    for total in [0u16, 1, 19, 20, 21, 41, 1500, 0xffff] {
        ds.push(dgram(0x45, total, 0, 17, ME, 40));
        ds.push(dgram(0x4f, total, 0, 6, ME, 60));
    }
    for frag in [0x2000u16, 0x0001, 0x2001, 0x1fff, 0x4000, 0xffff] {
        for proto in [6u8, 17, 1] {
            ds.push(dgram(0x45, 40, frag, proto, ME, 40));
            ds.push(dgram(0x45, 21, frag, proto, ME, 21));
        }
    }
    // A TCP header whose data offset runs past the datagram; UDP shorter than its header.
    let mut tcp = dgram(0x45, 33, 0, 6, ME, 33);
    tcp[32] = 0xf0;
    ds.push(tcp);
    ds.push(dgram(0x45, 22, 0, 17, ME, 22));
    for dst in [[255u8, 255, 255, 255], [10, 99, 0, 255], [224, 0, 0, 1], [10, 99, 0, 3]] {
        ds.push(dgram(0x45, 28, 0, 17, dst, 28));
    }
    let mut frames = Vec::new();
    for d in &ds {
        frames.push(eth(MAC, PEER, 0x0800, d));
        frames.push(snap(MAC, [0, 0, 0], 0x0800, d));
    }
    for (s, up, _) in in_every_state(&every_destination(&frames)) {
        within_a_page(s, &up);
        for r in &up {
            // a 0x4720 names no more of the datagram than it carries
            let at = crate::control::AUTOSEND_BLOCK_AT;
            if r.buffer.get(at + 2..at + 4) == Some(&[0x47, 0x20]) {
                let (total, headers) = (u16::from_be_bytes([r.buffer[at + 4], r.buffer[at + 5]]), u16::from_be_bytes([r.buffer[at + 6], r.buffer[at + 7]]));
                assert!(headers <= total && total >= 20, "{s:?}: {total} {headers}");
            }
        }
    }
}

#[test]
fn test_and_xid_of_any_length_and_xid3_cut_short_are_handled() {
    let mut frames = Vec::new();
    for dsap in [0x04u8, 0xaa, 0x00, 0xff, 0x08] {
        for src in [PEER, OTHER] {
            for n in [0usize, 1, 2, 3, 4, 5, 63, 64, 1000, MAX_FRAME - 17] {
                // TEST command and response, with and without P/F.
                for control in [0xe3u8, 0xf3] {
                    for ssap in [0x04u8, 0x05] {
                        let mut llc = vec![dsap, ssap, control];
                        llc.extend((0..n).map(|i| i as u8));
                        frames.push(llc_frame(MAC, src, &llc));
                    }
                }
            }
            // XID: IEEE with too little or too much, and an XID3 (format 3) cut at each length.
            let xid3: Vec<u8> = [0x32u8, 0x44, 0x05, 0x56, 0x00, 0x00, 0x00, 0x00].iter().copied().chain(0..0x40).collect();
            for n in 0..xid3.len() {
                for (ssap, control) in [(0x04u8, 0xbfu8), (0x05, 0xbf), (0x04, 0xaf)] {
                    let mut llc = vec![dsap, ssap, control];
                    llc.extend_from_slice(&xid3[..n]);
                    frames.push(llc_frame(MAC, src, &llc));
                }
            }
            for info in [&[0x81u8][..], &[0x81, 0x01], &[0x81, 0x01, 0x02, 0x03], &[0x81, 0xff, 0xff], &[0x82, 0, 0]] {
                let llc = [&[dsap, 0x04, 0xbf][..], info].concat();
                frames.push(llc_frame(MAC, src, &llc));
            }
        }
    }
    for (s, up, rig) in in_every_state(&every_destination(&frames)) {
        within_a_page(s, &up);
        assert!(rig.card.borrow().port.stations.list.len() <= stations::STATION_MAX.value(), "{s:?}");
    }
}

/// An I-frame `N(S)`, `N(R)` from `src` SAP 04 to SAP 04, with `info`.
fn i_frame(src: [u8; 6], ns: u8, nr: u8, poll: bool, info: &[u8]) -> Vec<u8> {
    let llc = [&[0x04, 0x04, ns << 1, nr << 1 | poll as u8][..], info].concat();
    llc_frame(MAC, src, &llc)
}

#[test]
fn i_frames_for_no_station_or_out_of_window_are_handled() {
    let mut frames = Vec::new();
    // No station is open to this remote, or to this SAP pair.
    for ns in [0u8, 1, 127] {
        frames.push(i_frame(OTHER, ns, 0, false, b"PIU"));
        let mut f = i_frame(PEER, ns, 0, true, b"PIU");
        f[15] = 0x08;
        frames.push(f);
    }
    // To the connected station: N(S) ahead, behind and at the wrap; N(R) acknowledging
    // frames never sent; S-frames with the same.
    for (ns, nr) in [(5u8, 0u8), (127, 0), (0, 5), (0, 127), (64, 64), (1, 1), (0, 0), (0, 0)] {
        frames.push(i_frame(PEER, ns, nr, nr & 1 == 1, &[0x2c, 0, 0, 0, 0, 0, 0x6b, 0x80, 0]));
    }
    for (s_ctl, nr) in [(0x01u8, 9u8), (0x05, 127), (0x09, 3), (0x0d, 0), (0x01, 0)] {
        frames.push(llc_frame(MAC, PEER, &[0x04, 0x05, s_ctl, nr << 1 | 1]));
        frames.push(llc_frame(MAC, PEER, &[0x04, 0x04, s_ctl, nr << 1, 0xde, 0xad]));
    }
    for (s, up, _) in in_every_state(&every_destination(&frames)) {
        within_a_page(s, &up);
    }
}

#[test]
fn an_frmr_whose_body_is_too_short_is_handled() {
    let mut frames = Vec::new();
    for n in 0..=6usize {
        for (ssap, control) in [(0x05u8, 0x87u8), (0x05, 0x97), (0x04, 0x87)] {
            let llc = [&[0x04, ssap, control][..], &[0x00, 0x02, 0x04, 0x06, 0x01, 0xff][..n]].concat();
            frames.push(llc_frame(MAC, PEER, &llc));
        }
    }
    // One at a time, to a fresh connected station each: the first may end the connection.
    for f in &frames {
        let mut rig = Rig::new(State::Station);
        rig.feed(std::slice::from_ref(f));
    }
    in_every_state(&every_destination(&frames));
}

/// A `0x0720` of one 28-byte ICMP datagram from [`ME`] to `hop`.
fn ip_send(c: &mut Lan2617Ioa, hop: [u8; 4], step: u64) {
    let mut d = vec![0x45, 0, 0, 28, 0, 1, 0, 0, 64, 1, 0, 0];
    d.extend_from_slice(&ME);
    d.extend_from_slice(&hop);
    d.extend_from_slice(&[8, 0, 0, 0, 0, 1, 0, 1]);
    let mut e = vec![0u8; 0x14];
    e[0..4].copy_from_slice(&[0x00, 0x14, 0x07, 0x20]);
    e[6..10].copy_from_slice(&[0, 20, 0, 8]);
    e[0x0c..0x10].copy_from_slice(&hop);
    e[0x10..0x14].copy_from_slice(&ME);
    let p = &mut c.port;
    let saps = p.saps.clone();
    p.ip.send(&e, &d, &saps, MAC, step).unwrap();
}

#[test]
fn a_hundred_thousand_junk_frames_hold_nothing_past_its_bound() {
    // Datagrams for many next hops wait on ARP; then 100k frames: ARP for unknown hosts and
    // from ourselves, IPv4 to us, station traffic from strangers, XIDs calling in.
    let mut rng = XorShift(0x005e_ed0f_2617);
    for state in STATES {
        let mut rig = Rig::new(state);
        if state == State::Assist {
            let mut c = rig.card.borrow_mut();
            for i in 0..64u64 {
                ip_send(&mut c, [10, 99, 0, 10 + (i % 200) as u8], i);
            }
        }
        let batch = 64;
        for _ in 0..((100_000usize + batch - 1) / batch) {
            let frames: Vec<Vec<u8>> = (0..batch).map(|_| junk(&mut rng)).collect();
            rig.feed(&frames);
        }
        assert!(rig.card.borrow().port.counts.frames_in >= 100_000);
    }
}

/// So many stations ask the system's address that a cache with no bound would hold them all:
/// the cache keeps its bound, and the next hops the system talks to stay answered.
#[test]
fn an_arp_flood_from_ever_new_senders_keeps_the_cache_bounded() {
    let mut rig = Rig::new(State::Assist);
    let mut frames = Vec::new();
    for i in 0..4_000u32 {
        let mut smac = [0x02, 0x10, 0, 0, 0, 0];
        smac[2..6].copy_from_slice(&i.to_be_bytes());
        let sip = [10, 99, (i >> 8) as u8, i as u8];
        frames.push(eth(MAC, smac, 0x0806, &arp_body(1, 0x0800, 6, 4, 1, smac, sip, ME)));
    }
    rig.feed(&frames);
    assert!(rig.card.borrow().port.ip.arp.len() <= crate::lan::ARP_CACHE_MAX.value());
}

/// A seeded xorshift64: the same frames every run.
struct XorShift(u64);
impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.below(of.len())]
    }
}

/// A random frame shaped enough like the port's traffic to reach every path: a destination
/// and source from those that matter, a type or length from the edges, then a header the
/// paths look into (LLC, SNAP, ARP, IPv4) with random bytes in it, at a random length.
fn junk(rng: &mut XorShift) -> Vec<u8> {
    let dst = rng.pick(&[MAC, MAC, MAC, BCAST, IP_MCAST, GROUP, OTHER]);
    let src = rng.pick(&[PEER, PEER, OTHER, MAC, BCAST]);
    let mut body: Vec<u8> = match rng.below(9) {
        // An I-frame early in the station's sequence, with a FID2 TH of any MPF.
        8 => {
            let ns = rng.below(3) as u8;
            vec![0x04, 0x04, ns << 1, 0, rng.pick(&[0x2c, 0x28, 0x24, 0x20, 0xc0, 0x00]), 0, rng.next() as u8, rng.next() as u8, 0, 1]
        }
        // LLC to the SAPs that matter, any control.
        0 | 1 => vec![rng.pick(&[0x04, 0x04, 0x00, 0xff, 0xaa, 0x05, 0x12, 0xc8]), rng.pick(&[0x04, 0x05, 0x00, 0xff]), rng.next() as u8, rng.next() as u8],
        // A well-formed LLC2 control to the connected station.
        2 => {
            let c = rng.pick(&[0x6f, 0x7f, 0x63, 0x73, 0x43, 0x53, 0x0f, 0x1f, 0x87, 0x97, 0xaf, 0xbf, 0xe3, 0xf3, 0x00, 0x01, 0x05, 0x09]);
            let mut b = vec![0x04, rng.pick(&[0x04, 0x05]), c];
            if c & 1 == 0 || c & 3 == 1 {
                b.push(rng.next() as u8);
            }
            b
        }
        // SNAP.
        3 => vec![0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, rng.pick(&[0x00, 0x06])],
        // ARP.
        4 => {
            let (hw, op, smac) = (rng.pick(&[1, 6, 0]), rng.pick(&[1, 2, 0, 3]), rng.pick(&[PEER, OTHER, MAC]));
            let any = [10, 99, 0, rng.next() as u8];
            let sip = rng.pick(&[[10, 99, 0, 1], ME, any]);
            arp_body(hw, 0x0800, 6, 4, op, smac, sip, rng.pick(&[ME, [10, 99, 0, 1]]))
        }
        // IPv4 to us or broadcast.
        5 => {
            let mut d = vec![rng.pick(&[0x45, 0x46, 0x44, 0x4f]), 0, 0, rng.next() as u8, 0, 0, rng.next() as u8 & 0x3f, rng.next() as u8, 64, rng.pick(&[1, 6, 17])];
            d.extend_from_slice(&[0, 0, 10, 99, 0, 1]);
            d.extend_from_slice(&rng.pick(&[ME, [255, 255, 255, 255], [10, 99, 0, 255], [224, 0, 0, 1]]));
            d
        }
        _ => Vec::new(),
    };
    let extra = match rng.below(16) {
        0 => rng.below(MAX_FRAME + 64),
        1 => 65_536,
        _ => rng.below(64),
    };
    for _ in 0..extra.min(200) {
        body.push(rng.next() as u8);
    }
    body.resize(body.len().max(extra), 0);
    // Flip a byte now and then.
    if !body.is_empty() && rng.below(4) == 0 {
        let at = rng.below(body.len());
        body[at] = rng.next() as u8;
    }
    let tl = match rng.below(6) {
        0 => rng.pick(&[0x0800, 0x0806, 0x88b5, 0x8137, 0x86dd]),
        1 => 0x05dd + rng.below(0x23) as u16,
        2 => rng.next() as u16,
        _ => (body.len() as i64 + rng.pick(&[0i64, 0, 0, -1, 1, -3, 40])).clamp(0, 0xffff) as u16,
    };
    let tl = match body.first() {
        Some(0x45 | 0x46 | 0x44 | 0x4f) if rng.below(2) == 0 => 0x0800,
        Some(0) if body.len() == 28 && rng.below(2) == 0 => 0x0806,
        _ => tl,
    };
    let mut f = eth(dst, src, tl, &body);
    // Cut it anywhere now and then.
    if rng.below(16) == 0 {
        f.truncate(rng.below(f.len() + 1));
    }
    f
}

#[test]
fn two_hundred_thousand_random_frames_neither_panic_the_port_nor_grow_it() {
    let mut rng = XorShift(0x2617_0000_0150_0001);
    let mut up = 0usize;
    for state in STATES {
        let mut rig = Rig::new(state);
        for _ in 0..(50_000 / 16) {
            // The junk soon ends the station's connection: a fresh one keeps the connected
            // paths under fire.
            if state == State::Station && !rig.card.borrow().port.stations.list.iter().any(|s| s.state == llc2::State::Connected) {
                rig = Rig::new(state);
            }
            let frames: Vec<Vec<u8>> = (0..16).map(|_| junk(&mut rng)).collect();
            let recs = rig.feed(&frames);
            within_a_page(state, &recs);
            up += recs.len();
        }
    }
    assert!(up > 0, "some of it is well-formed enough to go up");
}

#[test]
fn first_segments_for_ever_new_addresses_hold_a_bounded_number_of_assemblies() {
    // A connected segmenting station's peer sends first segments (MPF 10) for one new
    // DAF'/OAF' pair after another, never a last.  The station holds each until it is
    // flushed: a frame too short for a TH flushes them all, so how many go up then is how many
    // were held.
    let mut rig = Rig::new(State::Station);
    let n = 2000usize;
    let mut ns = 0u8;
    for k in 0..n {
        let mut piu = vec![0x28, 0x00, (k >> 8) as u8, k as u8, 0x00, 0x01, 0x6b, 0x80, 0x00];
        piu.extend_from_slice(&[0x5a; 256]);
        rig.feed(&[i_frame(PEER, ns, 0, false, &piu)]);
        ns = (ns + 1) % 128;
    }
    let up = rig.feed(&[i_frame(PEER, ns, 0, false, &[0x2c, 0x00])]);
    assert!(up.len() <= 0x40, "{} PIUs were being held at once", up.len() - 1);
}

/// The card's state saved after junk in each of its states, loaded into a card built fresh,
/// and saved again: the same bytes -- the ARP cache, held datagrams, SAPs, a connected
/// station's sequence numbers and timers, the counters, the records queued.  And the two cards
/// then take the same frames alike.
#[test]
fn the_cards_state_round_trips_byte_identically_in_every_state() {
    use solstice_formats::state::{Reader, Writer};
    let save = |c: &Lan2617Ioa| {
        let mut w = Writer::new();
        c.save_state(&mut w).unwrap();
        w.into_bytes()
    };
    let mut rng = XorShift(0x5a7e_0f1a_2617);
    for state in STATES {
        let mut rig = Rig::new(state);
        if state == State::Assist {
            let mut c = rig.card.borrow_mut();
            for i in 0..8u64 {
                ip_send(&mut c, [10, 99, 0, 10 + i as u8], i);
            }
            c.port.ip.arp.insert([10, 99, 0, 1], ArpEntry::new(PEER, IpFraming::EthernetII, 0));
        }
        for _ in 0..20 {
            let frames: Vec<Vec<u8>> = (0..32).map(|_| junk(&mut rng)).collect();
            rig.feed(&frames);
        }
        let a = save(&rig.card.borrow());
        let mut fresh = Rig::new(State::NoSap);
        {
            let mut c = fresh.card.borrow_mut();
            let mut r = Reader::new(&a, "the 2617");
            c.load_state(&mut r).unwrap();
            r.finish().unwrap();
        }
        assert_eq!(save(&fresh.card.borrow()), a, "{state:?}");
        let frames: Vec<Vec<u8>> = (0..32).map(|_| junk(&mut rng)).collect();
        fresh.step = rig.step;
        rig.feed(&frames);
        fresh.feed(&frames);
        assert_eq!(save(&fresh.card.borrow()), save(&rig.card.borrow()), "{state:?}: after the same frames");
    }
}
