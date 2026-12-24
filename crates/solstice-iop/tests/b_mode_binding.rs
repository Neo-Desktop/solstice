//! A connection is bound to its unit at its FIRST UNIT-SPECIFIC COMMAND, not by
//! the open block's selector.  On a type-B IPL the DISK's connection opens with
//! service `0x0008/0x0000`, the selector a D IPL uses for the optical, and its
//! first command is `0x1100` Read DASD Parameters.

use solstice_bus::ipcf::ServiceSelector;
use solstice_iop::testing::{block12, Bench, FakeDisk, FakeOptical, Shared, IN};
use solstice_iop::{storage::code, StorageIoa};

fn bench() -> (Bench, std::rc::Rc<std::cell::RefCell<FakeOptical>>) {
    let (disk, _dh) = Shared::new(FakeDisk::new(0x200));
    let (opt, oh) = Shared::new(FakeOptical::new(0x40));
    let (shared, _ioa) = Shared::new(
        StorageIoa::new().with_disk(Box::new(disk)).with_optical(Box::new(opt)),
    );
    (Bench::new(Box::new(shared)), oh)
}

#[test]
fn on_a_b_ipl_the_disk_opens_with_the_opticals_selector_and_binds_at_0x1100() {
    let (mut b, opt) = bench();
    opt.borrow_mut().place(0x10, &[0x5a; 16]);
    // The B IPL's first storage connection: service 0x0008/0x0000, and 0x1100
    // is its first command.  It is the DISK.
    let conn = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c003);
    let a = b.ring(conn, &block12(code::READ_DASD_PARMS, 0, 0), &[], &[(IN[0].0, 0x18)]);
    assert_eq!(a.completed(), 0, "answered as the 6607, not refused as an undecoded 6320 command");
    let parms = b.snapshot(0, 0x18);
    assert_eq!(&parms[0..4], &0x200u32.to_be_bytes(), "the disk's sector count came back");
    // A shared code on the same connection stays on the disk.
    let a = b.ring(conn, &block12(code::REPORT_STATUS, 0, 0), &[], &[(IN[0].0, 4)]);
    assert_eq!(a.completed(), 0);
    // The next connection, same selector, first command shared: the only unit
    // still unbound is the optical.
    let conn2 = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c007);
    let a = b.ring(conn2, &block12(code::READ, 1, 0x10), &[], &[(IN[0].0, 0x800)]);
    assert_eq!(a.completed(), 0);
    let blk = b.snapshot(0, 0x800);
    assert_eq!(&blk[..16], &[0x5a; 16], "the optical's block at LBA 0x10, not a disk sector");
}

#[test]
fn an_optical_only_code_binds_the_optical_whatever_the_selector_said() {
    let (mut b, _opt) = bench();
    let conn = b.open(ServiceSelector::STORAGE_DISK, 0x0001_c003);
    let a = b.ring(conn, &block12(code::READ_OPTICAL_PARMS, 0, 0), &[], &[(IN[0].0, 0x3e), (IN[1].0, 0xfc2)]);
    assert_eq!(a.completed(), 0);
}

#[test]
fn a_closed_connections_binding_does_not_count_when_the_next_one_binds() {
    // A type-B IPL closes a storage connection and opens another whose first
    // command is shared; a controller still counting both units as bound would
    // refuse it.
    let (mut b, _opt) = bench();
    let disk = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c003);
    assert_eq!(b.ring(disk, &block12(code::READ_DASD_PARMS, 0, 0), &[], &[(IN[0].0, 0x18)]).completed(), 0);
    let opt = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c004);
    assert_eq!(b.ring(opt, &block12(code::REPORT_STATUS, 0, 0), &[], &[(IN[0].0, 4)]).completed(), 0);
    // Close Complete on the optical's connection: block +4 = the target id.
    let mut close = vec![0u8; 12];
    close[0..2].copy_from_slice(&0x000cu16.to_be_bytes());
    close[2..4].copy_from_slice(&solstice_bus::ipcf::CLOSE_COMPLETE.to_be_bytes());
    close[4..8].copy_from_slice(&opt.to_be_bytes());
    b.ring(0xffff_ffff, &close, &[], &[]);
    // A new connection, shared first command: the optical is free again.
    let again = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c005);
    let a = b.ring(again, &block12(code::REPORT_STATUS, 0, 0), &[], &[(IN[0].0, 4)]);
    assert_eq!(a.completed(), 0, "{:?}", a.halt);
}
