//! Every storage command, driven through the REAL bus — a doorbell, a TCE
//! window, an RRCB and its descriptors — with fake units behind the controller.
//!
//! The harness lives in `solstice_iop::testing`; see its note on why a
//! controller test cannot build a `DataIn` of its own.

use solstice_bus::ipcf::ServiceSelector;
use solstice_iop::storage::{code, GuestMedia};
use solstice_iop::testing::{block12, Bench, FakeDisk, FakeOptical, Shared, IN};
use solstice_iop::StorageIoa;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

struct Kit {
    b: Bench,
    disk_conn: u32,
    opt_conn: u32,
    ioa: Rc<RefCell<StorageIoa>>,
    disk: Rc<RefCell<FakeDisk>>,
    opt: Rc<RefCell<FakeOptical>>,
}

fn disk_and_optical() -> Kit {
    let (disk, dh) = Shared::new(FakeDisk::new(0x200));
    let (opt, oh) = Shared::new(FakeOptical::new(0x40));
    let (shared, ioa) = Shared::new(
        StorageIoa::new().with_disk(Box::new(disk)).with_optical(Box::new(opt)),
    );
    let mut b = Bench::new(Box::new(shared));
    let disk_conn = b.open(ServiceSelector::STORAGE_DISK, 0x0001_c003);
    let opt_conn = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c004);
    Kit { b, disk_conn, opt_conn, ioa, disk: dh, opt: oh }
}

// ------------------------------------------------------------------- tests

#[test]
fn the_harness_opens_one_connection_per_service_and_routes_both_to_the_storage_ioa() {
    let (b, disk, opt) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.opt_conn) };
    assert_ne!(disk, opt, "two services, two connection ids");
    for id in [disk, opt] {
        assert!(b.bus.units[0].conns.get(id).unwrap().ioa.is_some(), "connection {id} has no controller");
    }
}

#[test]
fn read_dasd_parameters_answers_the_geometry_at_the_two_offsets_the_driver_reads() {
    let (mut b, disk) = { let k = disk_and_optical(); (k.b, k.disk_conn) };
    let a = b.ring(disk, &block12(code::READ_DASD_PARMS, 0, 0), &[], &[(IN[0].0, 0x18)]);
    assert_eq!(a.completed(), 0, "0x01000000 sends the driver into its error path");
    let r = b.snapshot(0, 0x18);
    // +0x00 s32 sector count, +0x10 s16 sector size (the driver accepts
    // 0x208/0x20a).
    assert_eq!(&r[0x00..0x04], &0x200u32.to_be_bytes());
    assert_eq!(&r[0x10..0x12], &[0x02, 0x08]);
    assert!(r[0x04..0x10].iter().all(|x| *x == 0) && r[0x12..0x18].iter().all(|x| *x == 0));
}

#[test]
fn a_disk_read_puts_the_headers_in_the_first_buffer_list_and_the_data_in_the_second() {
    // The read's shape: 0x1081, 8 sectors from 0x50, DATA-IN 0x40 (8 x 8
    // header bytes) then 0x1000 (8 x 512).
    let (mut b, disk, dh) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.disk) };
    let header_of = |s: u64| [s as u8, 1, 2, 3, 4, 5, 6, 7];
    for s in 0x50..0x58u64 {
        dh.borrow_mut().place(s, header_of(s), &[0xda, 0x5d, s as u8]);
    }
    let a = b.ring(
        disk,
        &block12(code::READ_SECTORS_MOD, 8, 0x50),
        &[],
        &[(IN[0].0, 0x40), (IN[1].0, 0x1000)],
    );
    assert_eq!(a.completed(), 0);
    let headers = b.snapshot(0, 0x40);
    assert_eq!(&headers[0..8], &header_of(0x50), "sector 0x50's header");
    assert_eq!(&headers[0x38..0x40], &header_of(0x57), "sector 0x57's header");
    let data = b.snapshot(1, 0x1000);
    assert_eq!(&data[0..3], &[0xda, 0x5d, 0x50], "the signature lands at DATA offset 0");
    assert_eq!(&data[0x200..0x203], &[0xda, 0x5d, 0x51], "the next sector, 512 bytes on");
}

#[test]
fn a_read_whose_buffers_cannot_hold_the_sectors_declines_instead_of_answering_short() {
    let (mut b, disk) = { let k = disk_and_optical(); (k.b, k.disk_conn) };
    let a = b.ring(disk, &block12(code::READ, 8, 0x58), &[], &[(IN[0].0, 0x40)]);
    assert!(a.declined().contains("0x1040"), "{}", a.declined());
}

#[test]
fn a_write_commits_the_headers_and_data_the_guest_sent() {
    let (mut b, disk, dh) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.disk) };
    let mut out = vec![0u8; 520];
    out[0..8].copy_from_slice(&[0xaa; 8]); // the header list: 1 x 8
    out[8..16].copy_from_slice(&0xda5d_da5d_da5d_da5du64.to_be_bytes()); // the UID page
    let a = b.ring(disk, &block12(code::WRITE_SECTORS, 1, 0x58), &out, &[]);
    assert_eq!(a.completed(), 0);
    let d = dh.borrow();
    assert_eq!(d.writes, vec![(0x58, 1)]);
    // The image convention: the 8-byte header FIRST in each 520-byte sector.
    assert_eq!(&d.sector(0x58)[0..8], &[0xaa; 8]);
    assert_eq!(&d.sector(0x58)[8..16], &0xda5d_da5d_da5d_da5du64.to_be_bytes());
}

#[test]
fn a_write_whose_data_out_is_not_count_times_520_halts_rather_than_committing_a_guess() {
    let (mut b, disk, dh) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.disk) };
    let a = b.ring(disk, &block12(code::WRITE_SECTORS, 2, 0x58), &vec![0u8; 520], &[]);
    assert!(a.halted().contains("0x208 bytes and 2 sector(s) need exactly 0x410"), "{}", a.halted());
    assert!(dh.borrow().writes.is_empty(), "nothing was committed");
}

#[test]
fn the_same_opcode_reaches_a_different_record_on_the_disk_and_on_the_optical() {
    // The collision: 0x0200 and 0x1001 mean different things per unit, and the
    // connection's unit binding is what tells them apart.
    let (mut b, disk, opt, dh, oh) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.opt_conn, k.disk, k.opt) };
    dh.borrow_mut().status = [0x00, 0x80, 0x00, 0x00]; // byte1 0x80 = operational
    oh.borrow_mut().status = [0x01, 0x00, 0x00, 0x00]; // byte0 0x01 = media present
    oh.borrow_mut().place(0x10, b"\x01CD0301");

    assert_eq!(b.ring(disk, &block12(code::REPORT_STATUS, 0, 0), &[], &[(IN[0].0, 4)]).completed(), 0);
    assert_eq!(b.snapshot(0, 4), vec![0x00, 0x80, 0x00, 0x00]);
    assert_eq!(b.ring(opt, &block12(code::REPORT_STATUS, 0, 0), &[], &[(IN[0].0, 4)]).completed(), 0);
    assert_eq!(b.snapshot(0, 4), vec![0x01, 0x00, 0x00, 0x00]);

    // 0x1001: on the disk it is 8 sectors of 520 in two lists; on the optical
    // it is one 2048-byte block at an LBA.
    dh.borrow_mut().place(0x10, [9; 8], &[0xbe, 0xef]);
    assert_eq!(
        b.ring(disk, &block12(code::READ, 1, 0x10), &[], &[(IN[0].0, 8), (IN[1].0, 0x200)])
            .completed(),
        0
    );
    assert_eq!(b.snapshot(0, 8), vec![9; 8], "the disk's 8 header bytes");
    assert_eq!(&b.snapshot(1, 2), &[0xbe, 0xef]);

    assert_eq!(
        b.ring(opt, &block12(code::READ, 1, 0x10), &[], &[(IN[0].0, 0x800)]).completed(),
        0
    );
    assert_eq!(&b.snapshot(0, 7), b"\x01CD0301", "the optical's ISO bytes, no header list");
}

#[test]
fn read_optical_parameters_fills_the_first_buffer_and_leaves_the_second_alone() {
    let (mut b, opt, oh) = { let k = disk_and_optical(); (k.b, k.opt_conn, k.opt) };
    oh.borrow_mut().place(0, &[0xff; 16]);
    let a = b.ring(opt, &block12(code::READ_OPTICAL_PARMS, 0, 0), &[], &[(IN[0].0, 0x3e), (IN[1].0, 0xfc2)]);
    assert_eq!(a.completed(), 0);
    let r = b.snapshot(0, 0x3e);
    // +0x2 blocks, +0xa block size, +0xe type bits.
    assert_eq!(&r[0x02..0x06], &0x40u32.to_be_bytes());
    assert_eq!(&r[0x0a..0x0c], &2048u16.to_be_bytes());
    assert_eq!(r[0x0e], 0x20, "the drive reports CD media, not the Indigo-only class");
    assert_eq!(b.snapshot(1, 16), vec![0u8; 16], "the 0xfc2-byte buffer is not written");
}

#[test]
fn an_undecoded_command_halts_rather_than_being_answered() {
    let (mut b, disk) = { let k = disk_and_optical(); (k.b, k.disk_conn) };
    let a = b.ring(disk, &block12(0x0441, 0, 0), &[], &[]);
    let why = a.halted();
    assert!(why.contains("0x0441"), "{why}");
    assert!(why.contains("000c0441"), "the halt carries the block bytes: {why}");
    assert!(a.status.is_none(), "a halt must not also answer");
}

#[test]
fn a_command_the_other_unit_owns_halts_on_the_connection_it_arrived_on() {
    // 0x5c00 is the optical's; on a connection BOUND to the disk it is undecoded.
    // (The binding is the first unit-specific command, not the selector: a B IPL
    // opens the disk with the optical's selector -- b_mode_binding.rs.)
    let (mut b, disk) = { let k = disk_and_optical(); (k.b, k.disk_conn) };
    assert_eq!(b.ring(disk, &block12(code::READ_DASD_PARMS, 0, 0), &[], &[(IN[0].0, 0x18)]).completed(), 0);
    assert!(b
        .ring(disk, &block12(code::READ_OPTICAL_PARMS, 0, 0), &[], &[(IN[0].0, 0x3e)])
        .halted()
        .contains("not a decoded DASD command"));
}

#[test]
fn initialize_holds_its_op_end_and_the_progress_poll_reports_a_percentage() {
    let (mut b, disk, ioa) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.ioa) };
    let mut init = vec![0u8; 14];
    init[0x00..0x02].copy_from_slice(&0x000eu16.to_be_bytes());
    init[0x02..0x04].copy_from_slice(&0x0f00u16.to_be_bytes());
    init[0x0c] = 0x40; // 000e 0f00 00000000 00000000 40 00
    let a = b.ring(disk, &init, &[], &[]);
    assert!(a.halt.is_none() && a.declines.is_empty());
    assert!(a.status.is_none(), "the op-end is HELD for ~1.5 M steps");
    assert!(ioa.borrow().initialize_in_flight(0).is_some());

    // Meanwhile the poll overtakes it and paints a percentage.
    let q = b.ring(disk, &block12(code::QUERY_CMD_STATUS, 0, 0), &[], &[(IN[0].0, 0x4c)]);
    assert_eq!(q.completed(), 0);
    let rec = b.snapshot(0, 0x4c);
    assert_eq!(rec[0x03], 2, "two entries, one per IoCmdInProgress code");
    assert_eq!(&rec[0x08..0x0c], &[0x00, 0x0f, 0x02, 0x00], "0x0f, state 2 in progress, 0 %");
    assert_eq!(&rec[0x20..0x23], &[0x00, 0x21, 0x02]);

    // And the held op-end lands when its steps are up.
    let done = b.settle(b.step + 2_000_000);
    assert_eq!(done.status, Some(0));
}

#[test]
fn an_idle_progress_poll_reports_nothing_in_progress() {
    let (mut b, disk) = { let k = disk_and_optical(); (k.b, k.disk_conn) };
    assert_eq!(
        b.ring(disk, &block12(code::QUERY_CMD_STATUS, 0, 0), &[], &[(IN[0].0, 0x4c)]).completed(),
        0
    );
    assert_eq!(b.snapshot(0, 0x4c), vec![0u8; 0x4c], "rec+0x03 = 0 is state 6");
}

#[test]
fn a_pattern_write_fills_the_range_and_a_count_of_zero_means_the_rest_of_the_unit() {
    let (mut b, disk, dh) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.disk) };
    let mut blk = vec![0u8; 13];
    blk[0x00..0x02].copy_from_slice(&0x000du16.to_be_bytes());
    blk[0x02..0x04].copy_from_slice(&0x2101u16.to_be_bytes());
    blk[0x04..0x08].copy_from_slice(&8u32.to_be_bytes());
    blk[0x08..0x0c].copy_from_slice(&0x40u32.to_be_bytes());
    blk[0x0c] = 0x5a;
    assert_eq!(b.ring(disk, &blk, &[], &[]).completed(), 0);
    assert_eq!(dh.borrow().patterns, vec![(0x40, 8, 0x5a)]);
    assert_eq!(dh.borrow().sector(0x40)[0], 0x5a);

    blk[0x04..0x08].copy_from_slice(&0u32.to_be_bytes()); // count 0 = to the end
    blk[0x08..0x0c].copy_from_slice(&0x1f0u32.to_be_bytes());
    assert_eq!(b.ring(disk, &blk, &[], &[]).completed(), 0);
    assert_eq!(dh.borrow().patterns[1], (0x1f0, 0x10, 0x5a), "0x200 - 0x1f0 sectors");
}

#[test]
fn a_verify_checks_its_range_on_the_unit_and_moves_nothing() {
    // 0x1201 and 0x1281: count at +0x04 (0 = to the end of the unit), start at +0x08; status
    // 0 with no buffer for the data, nothing written; a range past the unit halts.
    let (mut b, disk, dh) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.disk) };
    assert_eq!(b.ring(disk, &block12(code::VERIFY_MOD, 0, 0), &[], &[(IN[0].0, 0x200)]).completed(), 0);
    assert_eq!(b.ring(disk, &block12(code::VERIFY, 0x10, 0x1f0), &[], &[]).completed(), 0);
    assert!(dh.borrow().writes.is_empty() && dh.borrow().patterns.is_empty(), "a Verify writes nothing");
    assert_eq!(b.snapshot(0, 0x200), vec![0; 0x200], "and reads nothing back");
    let why = b.ring(disk, &block12(code::VERIFY, 0x11, 0x1f0), &[], &[]).halted().to_string();
    assert!(why.contains("past the unit"), "{why}");
}

#[test]
fn a_format_is_a_pattern_zero_over_the_whole_unit() {
    let (mut b, disk, dh) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.disk) };
    let mut blk = vec![0u8; 15];
    blk[0x00..0x02].copy_from_slice(&0x000fu16.to_be_bytes());
    blk[0x02..0x04].copy_from_slice(&0x0500u16.to_be_bytes());
    assert_eq!(b.ring(disk, &blk, &[], &[]).completed(), 0);
    assert_eq!(dh.borrow().patterns, vec![(0, 0x200, 0)]);
}

#[test]
fn a_format_with_the_0x20_modifier_is_a_format() {
    // The CISC system's form, as sent when a second unit is added to the ASP.
    let (mut b, disk, dh) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.disk) };
    let blk = [0x00, 0x0f, 0x05, 0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0x03, 0x01, 0xa0];
    assert_eq!(b.ring(disk, &blk, &[], &[]).completed(), 0);
    assert_eq!(dh.borrow().patterns, vec![(0, 0x200, 0)]);
}

#[test]
fn a_skip_read_serves_only_the_selected_pages_in_mask_order() {
    let (mut b, disk, dh) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.disk) };
    // Page 0 is sectors 0..8, page 2 is 0x10..0x18 (page x 8 = first sector).
    dh.borrow_mut().place(0x00, [0xa0; 8], &[0xa0]);
    dh.borrow_mut().place(0x10, [0xc0; 8], &[0xc0]);
    let mut blk = vec![0u8; 0x0f];
    blk[0x00..0x02].copy_from_slice(&0x000fu16.to_be_bytes()); // 0x0c + 3 mask bytes
    blk[0x02..0x04].copy_from_slice(&0x1401u16.to_be_bytes());
    blk[0x04..0x08].copy_from_slice(&16u32.to_be_bytes()); // 2 pages x 8
    blk[0x08..0x0c].copy_from_slice(&0u32.to_be_bytes());
    blk[0x0c..0x0f].copy_from_slice(&[0xff, 0x00, 0xff]);
    let a = b.ring(disk, &blk, &[], &[(IN[0].0, 0x80), (IN[1].0, 0x2000)]);
    assert_eq!(a.completed(), 0);
    let headers = b.snapshot(0, 0x80);
    assert_eq!(&headers[0x00..0x08], &[0xa0; 8], "page 0 first");
    assert_eq!(&headers[0x40..0x48], &[0xc0; 8], "then page 2, packed next — page 1 is skipped");
    let data = b.snapshot(1, 0x2000);
    assert_eq!(data[0x0000], 0xa0);
    assert_eq!(data[0x1000], 0xc0);
}

#[test]
fn a_reassign_is_ledgered_and_an_undecoded_flags_word_halts() {
    let (mut b, disk, ioa) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.ioa) };
    assert_eq!(b.ring(disk, &block12(code::REASSIGN, 0, 0x80), &[], &[]).completed(), 0);
    assert_eq!(ioa.borrow().reassigned(), &[0x80]);
    let a = b.ring(disk, &block12(code::REASSIGN, 1, 0x81), &[], &[]);
    assert!(a.halted().contains("flags word is NOT decoded"), "{}", a.halted());
    assert_eq!(ioa.borrow().reassigned(), &[0x80], "the halted one was not ledgered");
}

/// `000c 5a0F`: the Lock/Unlock block with flags `f` in the command halfword's low byte.
fn lock_unlock(flags: u8) -> Vec<u8> {
    let mut blk = block12(code::LOCK_UNLOCK, 0, 0);
    blk[0x03] = flags;
    blk
}

#[test]
fn an_unlock_is_answered_and_a_load_with_an_empty_tray_changes_nothing() {
    let (mut b, opt, ioa, drive) = { let k = disk_and_optical(); (k.b, k.opt_conn, k.ioa, k.opt) };
    // 000c 5a00 = unlock, no load/unload.
    assert_eq!(b.ring(opt, &lock_unlock(0x00), &[], &[]).completed(), 0);
    assert!(!ioa.borrow().locked());
    assert_eq!(b.ring(opt, &lock_unlock(0x04), &[], &[]).completed(), 0); // bit 0x04 = lock
    assert!(ioa.borrow().locked());
    for load in [0x01, 0x03] {
        assert_eq!(b.ring(opt, &lock_unlock(load), &[], &[]).completed(), 0);
    }
    assert!(drive.borrow().mounts.is_empty(), "a closed drive holding its disc takes no load");
    assert!(drive.borrow().geometry.media_present);
    assert_eq!(ioa.borrow_mut().take_guest_media(), None, "nothing changed");
    assert!(b.ring(opt, &lock_unlock(0x06), &[], &[]).halted().contains("an eject and a lock together"));
}

#[test]
fn a_guest_eject_empties_the_drive_unlocks_it_keeps_the_disc_on_the_tray_and_is_taken_once() {
    let (mut b, opt, ioa, drive) = { let k = disk_and_optical(); (k.b, k.opt_conn, k.ioa, k.opt) };
    assert_eq!(b.ring(opt, &lock_unlock(0x04), &[], &[]).completed(), 0);
    // 000c 5a02: LoadUnload 2, an install done with its volume
    assert_eq!(b.ring(opt, &lock_unlock(0x02), &[], &[]).completed(), 0);
    assert!(!ioa.borrow().locked(), "the eject's lock bit is clear");
    assert_eq!(ioa.borrow_mut().take_guest_media(), Some(GuestMedia::Ejected));
    assert_eq!(ioa.borrow_mut().take_guest_media(), None, "the change is told once");
    assert_eq!(drive.borrow().mounts, vec![None], "the drive was emptied, once");
    assert!(!drive.borrow().geometry.media_present);
    assert_eq!(ioa.borrow().tray(0), Some(Path::new("fake.iso")));
}

#[test]
fn a_guest_load_after_its_eject_takes_the_trays_disc_back_in_ready_and_tells_it_once() {
    let (mut b, opt, ioa, drive) = { let k = disk_and_optical(); (k.b, k.opt_conn, k.ioa, k.opt) };
    assert_eq!(b.ring(opt, &lock_unlock(0x02), &[], &[]).completed(), 0);
    assert_eq!(ioa.borrow_mut().take_guest_media(), Some(GuestMedia::Ejected));
    // 000c 5a01: LoadUnload 1, the tray goes in
    assert_eq!(b.ring(opt, &lock_unlock(0x01), &[], &[]).completed(), 0);
    assert_eq!(ioa.borrow_mut().take_guest_media(), Some(GuestMedia::Loaded(PathBuf::from("fake.iso"))));
    assert_eq!(ioa.borrow_mut().take_guest_media(), None, "the change is told once");
    assert_eq!(drive.borrow().mounts, vec![None, Some("fake.iso".to_string())]);
    assert!(drive.borrow().geometry.media_present, "the disc is in");
    assert_eq!(ioa.borrow().tray(0), None, "the tray is in, empty");
    // a second load finds the tray empty and changes nothing
    assert_eq!(b.ring(opt, &lock_unlock(0x01), &[], &[]).completed(), 0);
    assert_eq!(ioa.borrow_mut().take_guest_media(), None);
    assert_eq!(drive.borrow().mounts.len(), 2);
}

#[test]
fn an_operators_change_after_a_guest_eject_empties_the_tray() {
    let (mut b, opt, ioa, drive) = { let k = disk_and_optical(); (k.b, k.opt_conn, k.ioa, k.opt) };
    assert_eq!(b.ring(opt, &lock_unlock(0x02), &[], &[]).completed(), 0);
    ioa.borrow_mut().take_guest_media();
    ioa.borrow_mut().mount_optical(None).unwrap();
    assert_eq!(ioa.borrow().tray(0), None, "the operator took the disc");
    assert_eq!(b.ring(opt, &lock_unlock(0x01), &[], &[]).completed(), 0);
    assert_eq!(ioa.borrow_mut().take_guest_media(), None, "an empty tray goes in: no change");
    assert!(!drive.borrow().geometry.media_present);
}

#[test]
fn set_optical_parameters_is_answered_and_its_undecoded_block_is_kept_for_the_report() {
    let (mut b, opt, ioa) = { let k = disk_and_optical(); (k.b, k.opt_conn, k.ioa) };
    let mut blk = vec![0u8; 0x2c];
    blk[0x00..0x02].copy_from_slice(&0x002cu16.to_be_bytes());
    blk[0x02..0x04].copy_from_slice(&0x5b04u16.to_be_bytes());
    blk[0x0c..0x10].copy_from_slice(&[0xf2, 0xf0, 0xf2, 0xf6]); // EBCDIC "2026"
    assert_eq!(b.ring(opt, &blk, &[], &[]).completed(), 0);
    let ioa = ioa.borrow();
    assert_eq!(ioa.unexplained().len(), 1);
    assert!(ioa.unexplained()[0].contains("f2f0f2f6"), "{:?}", ioa.unexplained());
    assert!(ioa.unexplained()[0].contains("not decoded"));
}

#[test]
fn continue_and_write_verify_are_answered_with_the_clean_status() {
    let (mut b, disk, dh) = { let k = disk_and_optical(); (k.b, k.disk_conn, k.disk) };
    assert_eq!(b.ring(disk, &block12(code::CONTINUE, 0, 0), &[], &[]).completed(), 0);
    let a = b.ring(disk, &block12(code::WRITE_VERIFY_MOD, 1, 0x50), &vec![7u8; 520], &[]);
    assert_eq!(a.completed(), 0);
    assert_eq!(dh.borrow().writes, vec![(0x50, 1)], "write-verify commits like a write");
}

#[test]
fn a_read_into_one_buffer_big_enough_for_both_lists_halts_rather_than_answering_half() {
    // A capacity check alone would pass this: 0x208 bytes is exactly one
    // sector.  But the header list ends its buffers and the data list starts
    // the next one, so one buffer means the data would land nowhere -- a silent
    // half-answer.
    let (mut b, disk) = { let k = disk_and_optical(); (k.b, k.disk_conn) };
    let a = b.ring(disk, &block12(code::READ, 1, 0x10), &[], &[(IN[0].0, 0x208)]);
    assert!(a.halted().contains("not the two-list shape"), "{}", a.halted());
}

#[test]
fn continue_is_answered_on_either_selector_because_the_machine_issues_it_on_both() {
    // 0x0300 Continue: of the three a D IPL issues, TWO arrive on optical
    // connections and one on the disk's, and the machine answers all three with
    // status 0.  A controller that filed it under the 6607 alone would halt on
    // the other two.
    for selector in [ServiceSelector::STORAGE_DISK, ServiceSelector::STORAGE_OPTICAL] {
        let mut k = disk_and_optical();
        let conn = if selector == ServiceSelector::STORAGE_DISK { k.disk_conn } else { k.opt_conn };
        let a = k.b.ring(conn, &block12(code::CONTINUE, 0, 0), &[], &[]);
        assert_eq!(a.completed(), 0, "0x0300 on {selector:?}: {}", a.halted());
    }
}

#[test]
fn a_write_whose_data_rides_out_of_line_reaches_the_disk() {
    // A real write of a page or more cannot ride in line -- an RRCB is capped
    // at 0x1000, so 4160 bytes arrive as two out-of-line 0x6800 descriptors,
    // headers then data -- and a gatherer that missed them would write ZEROS to
    // the UID page (sector 0x58).
    let mut k = disk_and_optical();
    let sectors = 8usize;
    let headers: Vec<u8> = (0..sectors * 8).map(|i| (i + 1) as u8).collect();
    let mut data = vec![0u8; sectors * 512];
    // The UID page record the machine stamps: da5d… then the generated Uid.
    data[0..8].copy_from_slice(&0xda5d_da5d_da5d_da5du64.to_be_bytes());
    data[8..16].copy_from_slice(&0xafe8_d1e0_1bcd_8000u64.to_be_bytes());

    let mut blk = vec![0u8; 12];
    blk[0..2].copy_from_slice(&0x000cu16.to_be_bytes());
    blk[2..4].copy_from_slice(&code::WRITE_SECTORS.to_be_bytes());
    blk[4..8].copy_from_slice(&(sectors as u32).to_be_bytes());
    blk[8..12].copy_from_slice(&0x58u32.to_be_bytes());

    let a = k.b.ring_ool(
        k.disk_conn,
        &blk,
        &[(IN[0].0, headers.clone()), (IN[1].0, data.clone())],
    );
    assert_eq!(a.completed(), 0, "{}", a.halted());

    let d = k.disk.borrow();
    let first = d.sector(0x58);
    assert_eq!(&first[..8], &headers[..8], "the sector header");
    assert_eq!(&first[8..24], &data[..16], "the UID record, not zeros");
    let last = d.sector(0x58 + sectors as u64 - 1);
    assert_eq!(&last[..8], &headers[(sectors - 1) * 8..sectors * 8]);
}


#[test]
fn a_declared_drive_with_no_disc_reports_media_absent() {
    // The 6320 the topology declares, with nothing in it: an EMPTY unit, not no unit.
    // Report Status byte 0 bit 0x01 is "media present", bit 0x20 "no media".
    let ioa = StorageIoa::new().with_declared_optical(None, true).unwrap();
    assert_eq!(ioa.optical_units(), 1);
    let (shared, _h) = Shared::new(ioa);
    let mut b = Bench::new(Box::new(shared));
    let opt = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c004);
    assert_eq!(b.ring(opt, &block12(code::REPORT_STATUS, 0, 0), &[], &[(IN[0].0, 4)]).completed(), 0);
    let st = b.snapshot(0, 4);
    assert_eq!(st[0] & 0x01, 0, "media present is clear: {st:02x?}");
    assert_eq!(st[0] & 0x20, 0x20, "no media is set: {st:02x?}");
}

#[test]
fn a_read_of_an_empty_drive_completes_not_ready_with_the_reply_blob_and_moves_nothing() {
    // The op-end's status top byte is the category the guest's device driver
    // switches on (2 -> the device-response decoder), and the reply blob behind
    // the rec+0x0e gate lands in the command: byte 0 the key, byte 1 the code,
    // which the guest turns into rc 0x2030.
    let ioa = StorageIoa::new().with_declared_optical(None, true).unwrap();
    let (shared, h) = Shared::new(ioa);
    let mut b = Bench::new(Box::new(shared));
    let opt = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c004);
    // The vary-on's first read with no disc: 1 block at LBA 0xd.
    let a = b.ring(opt, &block12(code::READ, 1, 0x0d), &[], &[(IN[0].0, 0x800), (IN[1].0, 0x800)]);
    assert_eq!(a.completed(), 0x0200_0000, "category 2: never failDevice");
    let rec = a.record.expect("an op-end record");
    assert_eq!(rec[0x0f], 0x02, "an op-end");
    assert_eq!(&rec[0x14..0x18], &0x0200_0000u32.to_be_bytes(), "the status word");
    assert_eq!(rec[0x0e], 0x81, "the gate that makes the guest copy the blob");
    let mut blob = [0u8; 16];
    blob[0] = 0x02;
    blob[1] = 0x3a;
    assert_eq!(&rec[0x18..0x28], &blob, "byte 0 key, byte 1 code, the rest zero");
    // Nothing was read, so nothing reached the guest's buffers or the lamps.
    assert!(b.snapshot(0, 0x800).iter().all(|x| *x == 0));
    assert!(b.snapshot(1, 0x800).iter().all(|x| *x == 0));
    assert_eq!((h.borrow().optical_ops, h.borrow().optical_bytes), (0, 0));
    // The recognizers' further reads (LBA 0x8c, then 0x10) get the same answer.
    for lba in [0x8c, 0x10] {
        let a = b.ring(opt, &block12(code::READ, 1, lba), &[], &[(IN[0].0, 0x800)]);
        assert_eq!(a.completed(), 0x0200_0000);
        assert_eq!(&a.record.unwrap()[0x18..0x28], &blob);
    }
}

#[test]
fn an_empty_drive_still_halts_what_is_not_decoded() {
    let ioa = StorageIoa::new().with_declared_optical(None, true).unwrap();
    let (shared, _h) = Shared::new(ioa);
    let mut b = Bench::new(Box::new(shared));
    let opt = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c004);
    let a = b.ring(opt, &block12(code::READ, 0, 0x10), &[], &[(IN[0].0, 0x800)]);
    assert!(a.halted().contains("zero-block read"), "{}", a.halted());
    let a = b.ring(opt, &block12(code::WRITE_SECTORS, 1, 0x10), &[0u8; 0x800], &[]);
    assert!(a.halted().contains("not a decoded 6320 command"), "{}", a.halted());
}

#[test]
fn a_read_with_a_disc_in_the_drive_still_carries_no_reply_blob() {
    let (mut b, opt, oh) = { let k = disk_and_optical(); (k.b, k.opt_conn, k.opt) };
    oh.borrow_mut().place(0x10, b"\x01CD001");
    let a = b.ring(opt, &block12(code::READ, 1, 0x10), &[], &[(IN[0].0, 0x800)]);
    assert_eq!(a.completed(), 0);
    let rec = a.record.unwrap();
    assert_eq!(rec[0x0e], 0, "no gate on a clean completion");
    assert!(rec[0x18..0x28].iter().all(|x| *x == 0));
}

#[test]
fn an_undeclared_drive_is_not_attached() {
    assert_eq!(StorageIoa::new().with_declared_optical(None, false).unwrap().optical_units(), 0);
}

// ----------------------------------------------------------- pass-through

mod pass_through {
    use super::*;
    use solstice_iop::declarations::{optical_inquiry_record, OPTICAL_INQUIRY_LEN};
    use solstice_iop::storage::{scsi, PASS_FORM, PASS_MODIFIER};

    /// A `0x39` block: the header, the form word, then the command descriptor block.
    fn block(modifier: u8, limit: u32, cdb: &[u8]) -> Vec<u8> {
        let len = 0x14 + cdb.len();
        let mut b = vec![0u8; len];
        b[0..2].copy_from_slice(&(len as u16).to_be_bytes());
        b[2] = code::PASS_THROUGH;
        b[3] = modifier;
        b[4..8].copy_from_slice(&limit.to_be_bytes());
        b[0x10..0x14].copy_from_slice(&PASS_FORM.to_be_bytes());
        b[0x14..].copy_from_slice(cdb);
        b
    }

    fn inquiry(allocation: u16) -> [u8; 6] {
        let a = allocation.to_be_bytes();
        [scsi::INQUIRY, 0, 0, a[0], a[1], 0]
    }

    fn empty_drive() -> (Bench, u32) {
        let ioa = StorageIoa::new().with_declared_optical(None, true).unwrap();
        let (shared, _h) = Shared::new(ioa);
        let mut b = Bench::new(Box::new(shared));
        let opt = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c004);
        (b, opt)
    }

    #[test]
    fn an_inquiry_answers_the_standard_inquiry_data_with_the_clean_status() {
        // The block's limit (0x2c) and the INQUIRY's allocation (0x44) both exceed the
        // 36-byte record: the whole record comes back, and nothing past it is written.
        let (mut b, opt, ioa) = { let k = disk_and_optical(); (k.b, k.opt_conn, k.ioa) };
        let a = b.ring(opt, &block(PASS_MODIFIER, 0x2c, &inquiry(0x44)), &[], &[(IN[0].0, 0x2c)]);
        assert_eq!(a.completed(), 0);
        let rec = a.record.unwrap();
        assert_eq!(rec[0x0e], 0, "no reply blob on a clean completion");
        let got = b.snapshot(0, 0x2c);
        assert_eq!(&got[..OPTICAL_INQUIRY_LEN], &optical_inquiry_record());
        assert!(got[OPTICAL_INQUIRY_LEN..].iter().all(|x| *x == 0), "{got:02x?}");
        // SPC: a CD/DVD device, removable, response format 2, 31 more bytes.
        assert_eq!(&got[0..5], &[0x05, 0x80, 0x02, 0x02, 31]);
        assert_eq!(&got[8..16], b"IBM     ");
        assert_eq!(&got[16..32], b"6320            ");
        // An INQUIRY moves nothing off the disc: the lamps stay where they were.
        assert_eq!((ioa.borrow().optical_ops, ioa.borrow().optical_bytes), (0, 0));
    }

    #[test]
    fn an_empty_drive_answers_the_same_inquiry_and_is_not_reported_not_ready() {
        let (mut b, opt) = empty_drive();
        let a = b.ring(opt, &block(PASS_MODIFIER, 0x2c, &inquiry(0x44)), &[], &[(IN[0].0, 0x2c)]);
        assert_eq!(a.completed(), 0, "INQUIRY reports no medium condition");
        assert_eq!(a.record.unwrap()[0x0e], 0, "no reply blob");
        assert_eq!(&b.snapshot(0, OPTICAL_INQUIRY_LEN), &optical_inquiry_record());
    }

    #[test]
    fn the_answer_is_cut_to_the_blocks_limit_and_to_the_allocation_length() {
        let (mut b, opt) = { let k = disk_and_optical(); (k.b, k.opt_conn) };
        let a = b.ring(opt, &block(PASS_MODIFIER, 8, &inquiry(0x44)), &[], &[(IN[0].0, 0x2c)]);
        assert_eq!(a.completed(), 0);
        let got = b.snapshot(0, 0x2c);
        assert_eq!(&got[..8], &optical_inquiry_record()[..8]);
        assert!(got[8..].iter().all(|x| *x == 0), "the limit is 8 bytes: {got:02x?}");

        let (mut b, opt) = { let k = disk_and_optical(); (k.b, k.opt_conn) };
        let a = b.ring(opt, &block(PASS_MODIFIER, 0x2c, &inquiry(5)), &[], &[(IN[0].0, 0x2c)]);
        assert_eq!(a.completed(), 0);
        let got = b.snapshot(0, 0x2c);
        assert_eq!(&got[..5], &optical_inquiry_record()[..5]);
        assert!(got[5..].iter().all(|x| *x == 0), "the allocation is 5 bytes: {got:02x?}");
    }

    #[test]
    fn buffers_that_cannot_hold_the_answer_decline() {
        let (mut b, opt) = { let k = disk_and_optical(); (k.b, k.opt_conn) };
        let a = b.ring(opt, &block(PASS_MODIFIER, 0x2c, &inquiry(0x44)), &[], &[(IN[0].0, 0x10)]);
        assert!(a.declined().contains("the INQUIRY data"), "{}", a.declined());
    }

    #[test]
    fn every_undecoded_header_field_halts() {
        let halts = |blk: &[u8], data_out: &[u8], what: &str| {
            let (mut b, opt) = { let k = disk_and_optical(); (k.b, k.opt_conn) };
            let a = b.ring(opt, blk, data_out, &[(IN[0].0, 0x2c)]);
            assert!(a.halted().contains(what), "{what}: {}", a.halted());
        };
        halts(&block(0x00, 0x2c, &inquiry(0x44)), &[], "pass-through modifier 0x00");
        let mut reserved = block(PASS_MODIFIER, 0x2c, &inquiry(0x44));
        reserved[0x0b] = 1;
        halts(&reserved, &[], "+0x08 word is 0x1");
        let mut form = block(PASS_MODIFIER, 0x2c, &inquiry(0x44));
        form[0x11] = 2;
        halts(&form, &[], "pass-through form 0x01020000");
        let mut header = block(PASS_MODIFIER, 0x2c, &[]);
        header.truncate(0x10);
        header[1] = 0x10;
        halts(&header, &[], "shorter than the pass-through's header");
        halts(&block(PASS_MODIFIER, 0x2c, &[]), &[], "no command descriptor block within the block's length 0x14");
        let mut long = block(PASS_MODIFIER, 0x2c, &inquiry(0x44));
        long[1] = 0x40;
        halts(&long, &[], "the block's length 0x40 exceeds the 0x1a bytes delivered");
        halts(&block(PASS_MODIFIER, 0x2c, &inquiry(0x44)), &[1, 2, 3], "with DATA-OUT");
    }

    #[test]
    fn a_command_descriptor_block_that_is_not_a_standard_inquiry_halts() {
        let halts = |cdb: &[u8], what: &str| {
            let (mut b, opt) = empty_drive();
            let a = b.ring(opt, &block(PASS_MODIFIER, 0x2c, cdb), &[], &[(IN[0].0, 0x2c)]);
            assert!(a.halted().contains(what), "{what}: {}", a.halted());
        };
        halts(&[scsi::INQUIRY, 0, 0, 0, 0x44, 0, 0], "an INQUIRY of 7 bytes, not 6");
        halts(&[scsi::INQUIRY, scsi::INQUIRY_EVPD, 0x83, 0, 0x44, 0], "vital product data page");
        halts(&[scsi::INQUIRY, 0, 0x80, 0, 0x44, 0], "vital product data page");
        halts(&[0x00, 0, 0, 0, 0, 0], "SCSI operation code 0x00");
    }

    #[test]
    fn a_pass_through_on_a_disk_connection_halts() {
        let (mut b, disk) = { let k = disk_and_optical(); (k.b, k.disk_conn) };
        assert_eq!(b.ring(disk, &block12(code::READ_DASD_PARMS, 0, 0), &[], &[(IN[0].0, 0x18)]).completed(), 0);
        let a = b.ring(disk, &block(PASS_MODIFIER, 0x2c, &inquiry(0x44)), &[], &[(IN[0].0, 0x2c)]);
        assert!(a.halted().contains("not a decoded DASD command"), "{}", a.halted());
    }
}

// ------------------------------------------------------------------- tape

mod tape {
    use super::*;
    use solstice_devices::Tape6382;
    use solstice_iop::declarations::{
        STATUS_TAPE_EXCEPTION, TAPE_EXC_SHORT_BLOCK, TAPE_EXC_TAPE_MARK, TAPE_PARMS_DENSITY,
        TAPE_STATUS_AT_BOT,
    };

    /// A SIMH .tap volume: one 80-byte label, a mark, a 1000-byte block, a 2048-byte block,
    /// a mark, then the closing double mark.
    fn image(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("solstice-tape-cmd-{}-{name}.tap", std::process::id()));
        let mut v = Vec::new();
        let rec = |v: &mut Vec<u8>, d: &[u8]| {
            v.extend_from_slice(&(d.len() as u32).to_le_bytes());
            v.extend_from_slice(d);
            if d.len() % 2 == 1 {
                v.push(0);
            }
            v.extend_from_slice(&(d.len() as u32).to_le_bytes());
        };
        let mark = |v: &mut Vec<u8>| v.extend_from_slice(&[0, 0, 0, 0]);
        let mut label = vec![0x40u8; 80];
        label[..4].copy_from_slice(&[0xe5, 0xd6, 0xd3, 0xf1]);
        rec(&mut v, &label);
        mark(&mut v);
        rec(&mut v, &vec![0xab; 1000]);
        rec(&mut v, &vec![0xcd; 2048]);
        mark(&mut v);
        mark(&mut v);
        mark(&mut v);
        std::fs::write(&p, v).unwrap();
        p
    }

    /// The 16-byte reply blob the op-end carried (`rec+0x18..0x28`, behind the
    /// `rec+0x0e = 0x81` gate), or None when the record carried none.
    fn blob(a: &solstice_iop::testing::Answer) -> Option<[u8; 16]> {
        let r = a.record.as_ref()?;
        if r.len() < 0x28 || r[0x0e] != 0x81 {
            return None;
        }
        let mut b = [0u8; 16];
        b.copy_from_slice(&r[0x18..0x28]);
        Some(b)
    }

    fn kit(name: &str) -> (Bench, u32, std::path::PathBuf) {
        let p = image(name);
        let (disk, _dh) = Shared::new(FakeDisk::new(0x200));
        let tape = Tape6382::with_media(&p).unwrap();
        let (shared, _ioa) = Shared::new(StorageIoa::new().with_disk(Box::new(disk)).with_tape(Box::new(tape)));
        let mut b = Bench::new(Box::new(shared));
        let _disk_conn = b.open(ServiceSelector::STORAGE_DISK, 0x0001_c003);
        // The tape's connection opens with the same storage service (MEASURED on V4R4).
        let tape_conn = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c004);
        (b, tape_conn, p)
    }

    #[test]
    fn report_status_binds_the_free_tape_unit_and_reports_the_load_point() {
        let (mut b, t, p) = kit("report_statu");
        let a = b.ring(t, &block12(0x0200, 0, 0), &[], &[(IN[0].0, 4)]);
        assert_eq!(a.completed(), 0);
        let r = b.snapshot(0, 4);
        assert_eq!(r[0], TAPE_STATUS_AT_BOT.value(), "a loaded cartridge at the load point");
        // past the first file it is no longer at the load point
        let a = b.ring(t, &block12(0x3101, 1, 0), &[], &[]);
        assert_eq!(a.completed(), 0);
        let a = b.ring(t, &block12(0x0200, 0, 0), &[], &[(IN[0].0, 4)]);
        assert_eq!(a.completed(), 0);
        assert_eq!(b.snapshot(0, 4)[0], 0);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn read_parameters_answers_the_density_the_driver_translates() {
        let (mut b, t, p) = kit("read_paramet");
        let a = b.ring(t, &block12(0x0a00, 0, 0), &[], &[(IN[0].0, 0x12)]);
        assert_eq!(a.completed(), 0);
        let r = b.snapshot(0, 0x12);
        assert_eq!(&r[0..2], &TAPE_PARMS_DENSITY.value().to_be_bytes());
        assert_eq!(r[7], 0x40, "+7 bit 0x40: +0 is a density code, not a bpi");
        assert_eq!(&r[4..6], &[0x02, 0x00], "+4 cartridge density: *QIC2GB media");
        assert_eq!(r[0x11], 0, "not write-protected");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn a_6343_reports_qic1000_so_the_cisc_os_initializes_its_cartridge() {
        // V2R3's INZTAP refuses the cartridge of a 6343 that answers the 6380's *QIC2GB, after
        // 0200 / 0A00 / 0C00 / 3200 and no write.
        let p = image("qic1000_parm");
        let tape = Tape6382::with_media(&p).unwrap();
        let ioa = StorageIoa::new()
            .with_tape_density(solstice_iop::declarations::TapeDensity::of_type("6343"))
            .with_tape(Box::new(tape));
        let (shared, _ioa) = Shared::new(ioa);
        let mut b = Bench::new(Box::new(shared));
        let t = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c004);
        let a = b.ring(t, &block12(0x0a00, 0, 0), &[], &[(IN[0].0, 0x12)]);
        assert_eq!(a.completed(), 0);
        let r = b.snapshot(0, 0x12);
        assert_eq!(&r[0..2], &[0x04, 0x00], "+0: *QIC1000, the 6343's write format");
        assert_eq!(&r[4..6], &[0x04, 0x00], "+4: a *QIC1000 cartridge");
        assert_eq!(r[7], 0x40);
        assert_eq!(solstice_iop::declarations::TapeDensity::of_type("6380").code(), TAPE_PARMS_DENSITY.value());
        let _ = std::fs::remove_file(p);

        let p6378 = image("qic525_parm");
        let tape6378 = Tape6382::with_media(&p6378).unwrap();
        let ioa6378 = StorageIoa::new()
            .with_tape_density(solstice_iop::declarations::TapeDensity::of_type("6378"))
            .with_tape(Box::new(tape6378));
        let (shared6378, _ioa6378) = Shared::new(ioa6378);
        let mut b6378 = Bench::new(Box::new(shared6378));
        let t6378 = b6378.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c004);
        let a6378 = b6378.ring(t6378, &block12(0x0a00, 0, 0), &[], &[(IN[0].0, 0x12)]);
        assert_eq!(a6378.completed(), 0);
        let r6378 = b6378.snapshot(0, 0x12);
        assert_eq!(&r6378[0..2], &[0x08, 0x00], "+0: *QIC525, the 6378's write format");
        assert_eq!(&r6378[4..6], &[0x08, 0x00], "+4: a *QIC525 cartridge");
        assert_eq!(r6378[7], 0x40);
        let _ = std::fs::remove_file(p6378);
    }

    #[test]
    fn a_read_of_a_short_block_lands_the_block_and_reports_the_residual() {
        let (mut b, t, p) = kit("a_read_of_a_");
        // space past the label and its mark: one file forward
        let a = b.ring(t, &block12(0x3101, 1, 0), &[], &[]);
        assert_eq!(a.completed(), 0);
        // read with a 0x8000 buffer as DST does: the 1000-byte block comes back short
        let a = b.ring(t, &block12(0x1004, 0x8000, 0), &[], &[(IN[0].0, 0x8000)]);
        assert_eq!(a.completed(), STATUS_TAPE_EXCEPTION.value());
        let bl = blob(&a).expect("the incorrect-length blob");
        assert_eq!(bl[0], TAPE_EXC_SHORT_BLOCK.value());
        assert_eq!(&bl[4..8], &(0x8000u32 - 1000).to_be_bytes(), "residual = request - block");
        let r = b.snapshot(0, 1000);
        assert!(r.iter().all(|x| *x == 0xab));
        // the 2048-byte block, then the mark
        let a = b.ring(t, &block12(0x1004, 0x8000, 0), &[], &[(IN[0].0, 0x8000)]);
        assert_eq!(blob(&a).unwrap()[0], TAPE_EXC_SHORT_BLOCK.value());
        let a = b.ring(t, &block12(0x1004, 0x8000, 0), &[], &[(IN[0].0, 0x8000)]);
        assert_eq!(a.completed(), STATUS_TAPE_EXCEPTION.value());
        let bl = blob(&a).unwrap();
        assert_eq!(bl[0], TAPE_EXC_TAPE_MARK.value());
        assert_eq!(&bl[4..8], &0x8000u32.to_be_bytes(), "a mark moved no data");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn a_write_after_a_rewind_replaces_the_volume_and_a_mark_closes_it() {
        let (mut b, t, p) = kit("a_write_afte");
        let a = b.ring(t, &block12(0x3200, 0, 0), &[], &[]);
        assert_eq!(a.completed(), 0, "rewind");
        let data = vec![0x11u8; 512];
        let a = b.ring(t, &block12(0x2000, 512, 0), &data, &[]);
        assert_eq!(a.completed(), 0, "write");
        let a = b.ring(t, &block12(0x3500, 1, 0), &[], &[]);
        assert_eq!(a.completed(), 0, "write tape mark");
        // the image now holds: the block, a mark, and the closing mark
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(&bytes[0..4], &512u32.to_le_bytes());
        assert_eq!(bytes.len(), 4 + 512 + 4 + 4 + 4, "block, one mark, one closing mark");
        let _ = std::fs::remove_file(p);
    }

    /// Write modifier 0x40 (compression in the IOP, OS/400 V2R1's save of a compressed object):
    /// the tape holds the block SNA-compressed, and a read gives back the compressed record,
    /// short, which expands to the block written (the reader's CVTSC does that).
    #[test]
    fn a_block_compressed_in_the_iop_goes_to_tape_compressed_and_comes_back_expanded() {
        let (mut b, t, p) = kit("a_write_comp");
        let a = b.ring(t, &block12(0x3200, 0, 0), &[], &[]);
        assert_eq!(a.completed(), 0, "rewind");
        // (the bench carries a DATA-OUT inline: 0xE00 bytes stand for a 0x6000-byte block)
        let mut data = vec![0x40u8; 0xE00];
        data[0..8].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xD8, 0xE2, 0xE8, 0xE2]);
        data[0x100..0x180].fill(0);
        let a = b.ring(t, &block12(0x2040, 0xE00, 0), &data, &[]);
        assert_eq!(a.completed(), 0, "write, compressed in the IOP");
        let packed = solstice_formats::sna::compress(&data);
        assert!(packed.len() < 0x100);
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(&bytes[0..4], &(packed.len() as u32).to_le_bytes(), "the record is the compressed block");
        assert_eq!(&bytes[4..4 + packed.len()], &packed[..]);
        assert_eq!(solstice_formats::sna::expand(&packed).as_deref(), Some(&data[..]));
        // read back: 0x1044 (the IOP expands) gives the block, 0x1004 the record as it is
        let a = b.ring(t, &block12(0x3200, 0, 0), &[], &[]);
        assert_eq!(a.completed(), 0, "rewind");
        let a = b.ring(t, &block12(0x1044, 0x1000, 0), &[], &[(IN[0].0, 0x1000)]);
        assert_eq!(a.completed(), STATUS_TAPE_EXCEPTION.value());
        let bl = blob(&a).expect("the incorrect-length blob");
        assert_eq!(bl[0], TAPE_EXC_SHORT_BLOCK.value());
        assert_eq!(&bl[4..8], &(0x1000u32 - 0xE00).to_be_bytes(), "residual = request - the expanded block");
        assert_eq!(b.snapshot(0, 0xE00), data);
        let a = b.ring(t, &block12(0x3200, 0, 0), &[], &[]);
        assert_eq!(a.completed(), 0, "rewind");
        let a = b.ring(t, &block12(0x1004, 0x1000, 0), &[], &[(IN[0].0, 0x1000)]);
        let bl = blob(&a).expect("the incorrect-length blob");
        assert_eq!(&bl[4..8], &(0x1000u32 - packed.len() as u32).to_be_bytes(), "residual = request - the record");
        assert_eq!(b.snapshot(0, packed.len()), packed);
        let _ = std::fs::remove_file(p);
    }
}

/// A disc change as the guest sees it on the drive's own connection: the Report Status
/// that polls it, and the commands that use it.
mod disc_change {
    use super::*;
    use solstice_devices::optical::{STATUS_MEDIA_PRESENT, STATUS_NO_MEDIA};
    use std::path::PathBuf;

    /// `blocks` 2 KB blocks with an ISO 9660 descriptor at LBA 16 naming `volume`; every
    /// other block holds `fill`.
    fn disc(name: &str, blocks: u64, volume: &str, fill: u8) -> PathBuf {
        let p = std::env::temp_dir().join(format!("solstice-disc-change-{}-{name}.iso", std::process::id()));
        let mut bytes = vec![fill; blocks as usize * 2048];
        let pvd = &mut bytes[16 * 2048..17 * 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[40..72].fill(b' ');
        pvd[40..40 + volume.len()].copy_from_slice(volume.as_bytes());
        std::fs::write(&p, bytes).unwrap();
        p
    }

    struct Drive {
        b: Bench,
        opt: u32,
        disk: u32,
        ioa: Rc<RefCell<StorageIoa>>,
        discs: [PathBuf; 2],
    }

    /// A disk and the 6320 with `first` in it, each connection bound by a first command.
    fn drive(name: &str) -> Drive {
        let first = disc(&format!("{name}-1"), 20, "B2924_01", 0x11);
        let second = disc(&format!("{name}-2"), 24, "B2924_02", 0x22);
        let (disk, _dh) = Shared::new(FakeDisk::new(0x200));
        let (shared, ioa) = Shared::new(
            StorageIoa::new().with_disk(Box::new(disk)).with_declared_optical(Some(&first), true).unwrap(),
        );
        let mut b = Bench::new(Box::new(shared));
        let disk = b.open(ServiceSelector::STORAGE_DISK, 0x0001_c003);
        let opt = b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c004);
        let mut d = Drive { b, opt, disk, ioa, discs: [first, second] };
        assert_eq!(d.status(), [STATUS_MEDIA_PRESENT, 0, 0, 0], "the first disc is in");
        assert_eq!(d.b.ring(d.disk, &block12(code::REPORT_STATUS, 0, 0), &[], &[(IN[0].0, 4)]).completed(), 0);
        d
    }

    impl Drive {
        fn status(&mut self) -> Vec<u8> {
            assert_eq!(self.b.ring(self.opt, &block12(code::REPORT_STATUS, 0, 0), &[], &[(IN[0].0, 4)]).completed(), 0);
            self.b.snapshot(0, 4)
        }
        fn block(&mut self, lba: u32) -> Vec<u8> {
            assert_eq!(self.b.ring(self.opt, &block12(code::READ, 1, lba), &[], &[(IN[0].0, 0x800)]).completed(), 0);
            self.b.snapshot(0, 0x800)
        }
        fn change(&mut self, to: Option<usize>) {
            let p = to.map(|i| self.discs[i].clone());
            self.ioa.borrow_mut().mount_optical(p.as_deref()).unwrap();
        }
    }

    impl Drop for Drive {
        fn drop(&mut self) {
            for p in &self.discs {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    #[test]
    fn the_report_status_after_a_change_shows_the_empty_drive_once_then_the_new_disc() {
        // A polling guest learns of a change only from byte 0 bit 0x20 coming and going
        // between two polls; a real change passes through the empty drive while the tray
        // is open, an operator's here does not, so the drive keeps it for one answer.
        let mut d = drive("poll");
        d.change(Some(1));
        assert_eq!(d.status(), [STATUS_NO_MEDIA, 0, 0, 0], "the empty drive, once");
        assert_eq!(d.status(), [STATUS_MEDIA_PRESENT, 0, 0, 0], "then the new disc");
        assert_eq!(d.status(), [STATUS_MEDIA_PRESENT, 0, 0, 0]);
        assert_eq!(&d.block(16)[40..48], b"B2924_02");
        assert_eq!(d.block(3)[0], 0x22);
    }

    #[test]
    fn a_read_after_a_change_finds_the_new_disc_in_and_no_empty_drive_is_left_to_show() {
        // A guest that re-reads on its own (the volume message's reply, the IOP's report
        // of the change) goes straight to the new disc, as before.
        let mut d = drive("read");
        d.change(Some(1));
        assert_eq!(d.block(3)[0], 0x22);
        assert_eq!(d.status(), [STATUS_MEDIA_PRESENT, 0, 0, 0]);
    }

    #[test]
    fn a_continue_on_the_drives_connection_puts_the_new_disc_in_and_one_on_the_disks_does_not() {
        let mut d = drive("continue");
        d.change(Some(1));
        assert_eq!(d.b.ring(d.disk, &block12(code::CONTINUE, 0, 0), &[], &[]).completed(), 0);
        assert_eq!(d.status(), [STATUS_NO_MEDIA, 0, 0, 0], "the disk's Continue is not the drive's");
        d.change(Some(0));
        assert_eq!(d.b.ring(d.opt, &block12(code::CONTINUE, 0, 0), &[], &[]).completed(), 0);
        assert_eq!(d.status(), [STATUS_MEDIA_PRESENT, 0, 0, 0], "the drive's own Continue finds the disc in");
        assert_eq!(&d.block(16)[40..48], b"B2924_01");
    }

    #[test]
    fn an_ejected_drive_says_no_media_until_a_disc_goes_in() {
        let mut d = drive("eject");
        d.change(None);
        assert_eq!(d.status(), [STATUS_NO_MEDIA, 0, 0, 0]);
        assert_eq!(d.status(), [STATUS_NO_MEDIA, 0, 0, 0]);
        d.change(Some(1));
        assert_eq!(d.status(), [STATUS_NO_MEDIA, 0, 0, 0], "a disc into the empty drive loads too");
        assert_eq!(d.status(), [STATUS_MEDIA_PRESENT, 0, 0, 0]);
        assert_eq!(d.block(3)[0], 0x22);
    }

    #[test]
    fn a_continue_on_an_optical_connection_not_yet_bound_puts_the_new_disc_in() {
        let mut d = drive("unbound");
        d.change(Some(1));
        let fresh = d.b.open(ServiceSelector::STORAGE_OPTICAL, 0x0001_c005);
        assert_eq!(d.b.ring(fresh, &block12(code::CONTINUE, 0, 0), &[], &[]).completed(), 0);
        assert_eq!(d.status(), [STATUS_MEDIA_PRESENT, 0, 0, 0]);
    }

    #[test]
    fn a_continue_on_a_disk_connection_not_yet_bound_leaves_the_disc_loading() {
        // A job opening a disk connection between the change and the next poll must not
        // take the empty drive from the poll.
        let mut d = drive("unbound-disk");
        d.change(Some(1));
        let fresh = d.b.open(ServiceSelector::STORAGE_DISK, 0x0001_c005);
        assert_eq!(d.b.ring(fresh, &block12(code::CONTINUE, 0, 0), &[], &[]).completed(), 0);
        assert_eq!(d.status(), [STATUS_NO_MEDIA, 0, 0, 0], "the disk connection's Continue is not the drive's");
        assert_eq!(d.status(), [STATUS_MEDIA_PRESENT, 0, 0, 0]);
    }

    #[test]
    fn a_report_status_refused_for_its_buffer_leaves_the_disc_loading() {
        let mut d = drive("short");
        d.change(Some(1));
        let a = d.b.ring(d.opt, &block12(code::REPORT_STATUS, 0, 0), &[], &[(IN[0].0, 2)]);
        assert!(a.declined().contains("0x0200 status bytes"), "{}", a.declined());
        assert_eq!(d.status(), [STATUS_NO_MEDIA, 0, 0, 0], "the empty drive is still owed");
        assert_eq!(d.status(), [STATUS_MEDIA_PRESENT, 0, 0, 0]);
    }
}
