//! The IOP-level declarations, DMA'd the way the `0x0332` and `0x0330`
//! commands DMA them: scatter-gathered across the guest's `0x4800` buffers.
//!
//! The controller here is a DEMONSTRATION, not the machine's IOP controller: it
//! exists to drive [`Topology::write_rst`] and [`vpd_reply`] through a real
//! [`solstice_bus::rrcb::DataIn`] and show what the IOP's own IOA has to do
//! with them.  What is under test is the payload and the scatter across every
//! segment of the guest's buffer.

use solstice_bus::declared::STATUS_COMPLETED;
use solstice_bus::ioa::{Command, Ioa, Outcome};
use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::rrcb::DataIn;
use solstice_iop::testing::{Bench, IN};
use solstice_iop::{vpd_reply, Resource, Topology};

/// What an IOP's own controller does with these generators.
struct IopControl {
    topology: Topology,
}

impl Ioa for IopControl {
    fn name(&self) -> String {
        format!("IOP control ({} resources)", self.topology.entry_count())
    }
    fn accepts(&self, selector: ServiceSelector) -> bool {
        selector == ServiceSelector::IOP_CONTROL
    }
    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        match cmd.code {
            // Resource Scan Table.  The status is the declared completed status
            // 0x01000000 — it lives in `solstice-bus` as a Declared so it is
            // never a literal here.
            0x0332 => match self.topology.write_rst(data_in) {
                Ok(_) => Outcome::Complete { status: STATUS_COMPLETED.value() },
                Err(e) => Outcome::Decline(e.to_string()),
            },
            // Read VPD: the length asked for is block+0x10.
            0x0330 => {
                let want = cmd.u32_at(0x10).unwrap_or(0) as usize;
                if data_in.capacity() < want {
                    return Outcome::Decline("the VPD buffer is shorter than the block asked for".into());
                }
                data_in.put(&vpd_reply(want, solstice_iop::declarations::VpdRecord::Generic));
                Outcome::Complete { status: STATUS_COMPLETED.value() }
            }
            _ => Outcome::Halt(format!("IOP control: {:#06x} is not decoded", cmd.code)),
        }
    }
}

/// A declared topology, three of its entries: the 6756 IOP, the 6607
/// controller, and the 6607 unit that is the load source.
fn topology() -> Topology {
    Topology::new(vec![
        Resource {
            unit_address_format: 2,
            ..Resource::storage(0xffff_0000, "6756", "", "")
        },
        Resource::storage(0x01ff_0000, "6607", "050", "1000000"),
        Resource {
            load_source: true,
            ..Resource::storage(0x0101_0000, "6607", "050", "1000001")
        },
    ])
}

fn bench() -> (Bench, u32) {
    let mut b = Bench::new(Box::new(IopControl { topology: topology() }));
    let conn = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
    (b, conn)
}

/// `000c 0332 00000000 <buffer size>`.
fn rst_block(size: u32) -> Vec<u8> {
    let mut blk = vec![0u8; 12];
    blk[0x00..0x02].copy_from_slice(&0x000cu16.to_be_bytes());
    blk[0x02..0x04].copy_from_slice(&0x0332u16.to_be_bytes());
    blk[0x08..0x0c].copy_from_slice(&size.to_be_bytes());
    blk
}

#[test]
fn the_rst_reply_scatters_across_every_data_in_segment_in_order() {
    // A short segment before the page segments -- the case a first-segment-only
    // fill gets wrong.  Three entries = 4 + 3*32 = 0x64 bytes over two 0x40
    // buffers.
    let (mut b, conn) = bench();
    let a = b.ring(conn, &rst_block(0x64), &[], &[(IN[0].0, 0x40), (IN[1].0, 0x40)]);
    assert_eq!(a.completed(), 0x0100_0000, "the completed status, declared in solstice-bus");

    let first = b.snapshot(0, 0x40);
    // buf+0x00 u16 LITTLE-ENDIAN: the resource count.
    assert_eq!(&first[0x00..0x04], &[0x03, 0x00, 0x00, 0x00]);
    // entry 0 at buf+0x04: the IOP itself, CCIN "6756", uafmt 2.
    assert_eq!(&first[0x04..0x08], &0xffff_0000u32.to_be_bytes());
    assert_eq!(&first[0x0c..0x10], &[0xf6, 0xf7, 0xf5, 0xf6]);
    assert_eq!(first[0x04 + 0x1d], 2 << 5);
    // entry 1 at buf+0x24: the 6607 controller, model "050", serial "1000000".
    assert_eq!(&first[0x24 + 0x08..0x24 + 0x0c], &[0xf6, 0xf6, 0xf0, 0xf7]);
    assert_eq!(&first[0x24 + 0x0d..0x24 + 0x10], &[0xf0, 0xf5, 0xf0]);

    // Entry 1's flag byte is payload offset 4 + 32 + 0x1c = 0x40 — the FIRST
    // byte of the second buffer.  That is the scatter, proved on a boundary.
    let second = b.snapshot(1, 0x24);
    assert_eq!(second[0x00], 0x80, "operational, and not the load source");
    // entry 2 (buf+0x44) lands wholly in the second buffer, at its +0x04.
    assert_eq!(&second[0x04..0x08], &0x0101_0000u32.to_be_bytes());
    assert_eq!(&second[0x04 + 0x1c], &0x90, "0x80 operational | 0x10 the IPL bit");
    assert_eq!(&second[0x04 + 0x15..0x04 + 0x1c], &[0xf1, 0xf0, 0xf0, 0xf0, 0xf0, 0xf0, 0xf1]);
}

#[test]
fn an_rst_buffer_one_byte_too_small_drops_every_entry_rather_than_writing_some() {
    let (mut b, conn) = bench();
    let a = b.ring(conn, &rst_block(0x63), &[], &[(IN[0].0, 0x40), (IN[1].0, 0x23)]);
    assert!(a.declined().contains("0x64"), "{}", a.declined());
    assert_eq!(b.snapshot(0, 0x40), vec![0u8; 0x40], "all-or-nothing: nothing was written");
}

#[test]
fn the_vpd_reply_puts_its_record_four_bytes_into_the_buffer_the_block_asked_for() {
    let (mut b, conn) = bench();
    // The IOP's own VPD request: 20 bytes, +0x10 = 0x64.
    let mut blk = vec![0u8; 0x14];
    blk[0x00..0x02].copy_from_slice(&0x0014u16.to_be_bytes());
    blk[0x02..0x04].copy_from_slice(&0x0330u16.to_be_bytes());
    blk[0x04] = 0xc0; // the read-VPD mode
    blk[0x07] = 0x02; // the local-name type
    blk[0x10..0x14].copy_from_slice(&0x64u32.to_be_bytes());
    let a = b.ring(conn, &blk, &[], &[(IN[0].0, 0x64)]);
    assert_eq!(a.completed(), 0x0100_0000);

    let v = b.snapshot(0, 0x64);
    // The parser is handed buffer+4, so the record's own +0x18 and +0x1a are
    // here.
    assert_eq!(&v[0..4], &[0, 0, 0, 0]);
    assert_eq!(v[4 + 0x18], 0, "the format discriminator, one of {{0, 2, 3}}");
    assert_eq!(&v[4 + 0x1a..4 + 0x1c], &[0x00, 0x26], "the body length; the gate is >= 0x10");
    // The IOP's own read names no resource: the generic record, zero past the
    // framing (the tape unit's density sets ride only in ITS record).
    assert!(v[4 + 0x1c..].iter().all(|x| *x == 0), "the body and the tail past the record");
}

#[test]
fn an_iop_level_command_this_controller_does_not_decode_halts() {
    let (mut b, conn) = bench();
    let mut blk = vec![0u8; 12];
    blk[0x00..0x02].copy_from_slice(&0x000cu16.to_be_bytes());
    blk[0x02..0x04].copy_from_slice(&0x0442u16.to_be_bytes()); // RetrieveMeas
    let a = b.ring(conn, &blk, &[], &[]);
    assert!(a.halted().contains("0x0442"), "{}", a.halted());
}
