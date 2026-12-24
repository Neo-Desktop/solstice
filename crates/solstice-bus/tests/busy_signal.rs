//! **The bus's own busy signal.**
//!
//! The machine's guest-idle throttle reads `SpdBus::busy` to decide whether a
//! short lap means "the guest is blocked on I/O" or "the guest is idle, sleep".
//! The three clauses are pinned here.

use solstice_bus::declared::Declared;
use solstice_bus::mem::FlatMemory;
use solstice_bus::sink::Outbox;
use solstice_bus::wire::VioAddress;
use solstice_bus::{Iop, SpdBus};

#[test]
fn a_bus_with_no_unit_is_never_busy() {
    let bus = SpdBus::new(1);
    assert!(!bus.busy(0, 20_000));
    assert!(!bus.busy(1_000_000, 20_000));
    assert_eq!(bus.last_activity(), 0);
}

#[test]
fn a_register_write_makes_the_unit_busy_for_the_window_and_no_longer() {
    let iop = Iop::new(1, solstice_bus::BusUnit::new(1).unwrap(), Declared::new(0xf6f7_f5f6, "test"));
    let mut bus = SpdBus::new(1).with_unit(iop);
    let mut mem = FlatMemory::new();
    let mut sink = Outbox::new();

    // Step 0 is inside the window of the zero stamp, which is honest: a bus
    // that has just been armed has been touched.  Past the window it is idle.
    assert!(!bus.busy(1_000_000, 20_000), "an untouched unit, long after arming");

    // The interrupt-stack base register: a write the guest makes into this
    // unit's own window, and the whole of the bus's input.
    bus.store(VioAddress::compose(1, 0x03_0018), 0x2ba_6000, 500_000, &mut mem, &mut sink);
    assert_eq!(bus.last_activity(), 500_000);
    assert!(bus.busy(500_000, 20_000), "the step of the write");
    assert!(bus.busy(519_999, 20_000), "one step short of the window");
    assert!(!bus.busy(520_000, 20_000), "the window has run out and nothing is owed");
}
