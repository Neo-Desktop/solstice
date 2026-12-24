//! One record per external interrupt.
//!
//! The guest drains every occupied slot of the interrupt stack under the first
//! interrupt, so a second external raised for a record already drained finds a
//! free slot, and the guest declares the stack invalid (SRC `80D34320`).  A tick
//! that owes a SUOPC and an op-end together must therefore post one record,
//! raise one external, and ask to be ticked again.  These tests pin that rule.

use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::sink::Event;
use solstice_iop::testing::{block12, Bench, IN, RING};
use solstice_iop::StorageIoa;

fn posts_and_raises(events: &[Event]) -> (usize, usize) {
    let posted = events.iter().filter(|e| matches!(e, Event::Posted { .. })).count();
    let raised = events.iter().filter(|e| matches!(e, Event::RaiseExternal { .. })).count();
    (posted, raised)
}

/// Ring one doorbell without settling, so BOTH the flow-control completion
/// (due +2000) and the op-end (due +6000) are owed when the first tick lands.
fn ring_unsettled(b: &mut Bench) -> u64 {
    use solstice_bus::wire::{self, VioAddress};
    use solstice_iop::testing::{build_rrcb, RRCB_REAL, RRCB_TOKEN};
    for i in 0..64u64 {
        b.mem.place(RING + i * 0x40, &[solstice_bus::ring::FREE]);
    }
    for (_token, real) in IN {
        b.mem.place(real, &vec![0u8; 0x2000]);
    }
    let conn = b.open(ServiceSelector::STORAGE_DISK, 0x0001_c003);
    b.sink.drain();
    let step = b.step + 10_000;
    // A 0x0300 Continue: not unit-specific, answered completed by the storage
    // controller on any of its connections.
    let rrcb = build_rrcb(conn, 0x0001_a077, &block12(0x0300, 0, 0), &[], &[]);
    b.mem.place(RRCB_REAL, &rrcb);
    let mut wire12 = [0u8; 12];
    wire12[1..3].copy_from_slice(&(rrcb.len() as u16).to_be_bytes());
    wire12[3] = 0x01;
    wire12[4..8].copy_from_slice(&RRCB_TOKEN.to_be_bytes());
    wire12[8..12].copy_from_slice(&conn.to_be_bytes());
    let w0 = u64::from_be_bytes([0, 0, 0, 0, wire12[0], wire12[1], wire12[2], wire12[3]]);
    let w1 = u64::from_be_bytes([
        wire12[4], wire12[5], wire12[6], wire12[7], wire12[8], wire12[9], wire12[10], wire12[11],
    ]);
    let ea = VioAddress::compose(1, wire::reg::DOORBELL);
    b.bus.store(ea, w0, step, &mut b.mem, &mut b.sink);
    b.bus.store(ea + 8, w1, step, &mut b.mem, &mut b.sink);
    b.sink.drain();
    step
}

#[test]
fn a_live_unit_posts_one_record_per_tick_and_asks_to_be_ticked_again() {
    let mut b = Bench::new(Box::new(StorageIoa::new()));
    let step = ring_unsettled(&mut b);

    // Both deadlines have passed by now.  One tick: ONE record, ONE external,
    // and a deadline at the very next step for the other.
    let late = step + 100_000;
    b.bus.tick(late, &mut b.mem, &mut b.sink);
    let ev = b.sink.drain();
    assert_eq!(posts_and_raises(&ev), (1, 1), "{ev:?}");
    assert!(
        matches!(&ev[0], Event::Posted { kind: "suopc", .. }),
        "the flow-control completion goes first: {ev:?}"
    );
    assert_eq!(b.bus.next_deadline(), Some(late + 1), "the op-end is still owed");

    // The host consumed the slot (the guest frees it by storing 0xff) and the
    // external was delivered; the next tick posts the op-end.
    for i in 0..64u64 {
        b.mem.place(RING + i * 0x40, &[solstice_bus::ring::FREE]);
    }
    b.bus.tick(late + 1, &mut b.mem, &mut b.sink);
    let ev = b.sink.drain();
    assert_eq!(posts_and_raises(&ev), (1, 1), "{ev:?}");
    assert!(matches!(&ev[0], Event::Posted { kind: "command", .. }), "{ev:?}");
    assert_eq!(b.bus.next_deadline(), None, "nothing else is owed");
}
