//! The Acme codec over a flat guest memory.

use super::codec::{self, lcs_upper_error, sap_class, CodecError, Op, ReceiveIndication};
use super::guest::{FlatMemory, GuestFault, Record};

const PEER: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0x99];
const BASE: u32 = 0x0010_0000;
const IFACE: u32 = 0x0002_4000;

fn mem() -> FlatMemory {
    FlatMemory::new(BASE, 0x10000)
}

fn put(m: &mut FlatMemory, at: u32, b: &[u8]) {
    let o = (at - BASE) as usize;
    m.data[o..o + b.len()].copy_from_slice(b);
}

fn head(op: Op, tag: u16, len: usize) -> Vec<u8> {
    let mut r = vec![0u8; len];
    r[4..6].copy_from_slice(&tag.to_be_bytes());
    r[6..8].copy_from_slice(&op.code().to_be_bytes());
    r
}

fn lap_init_record() -> Vec<u8> {
    let mut r = head(Op::LapInit, 0x4515, 0x12);
    r[8..12].copy_from_slice(&0x1111_2222u32.to_be_bytes());
    r[12..16].copy_from_slice(&0x0abc_def0u32.to_be_bytes());
    r[16..18].copy_from_slice(&0x0007u16.to_be_bytes());
    r
}

fn open_record(sap: u8, correlator: u16) -> Vec<u8> {
    let mut r = head(Op::OpenSap, 0x4584, 0x1c);
    r[0x0c..0x10].copy_from_slice(&IFACE.to_be_bytes());
    r[0x10..0x12].copy_from_slice(&correlator.to_be_bytes());
    r[0x12..0x14].copy_from_slice(&sap_class(sap).to_be_bytes());
    r[0x15] = sap;
    r
}

fn close_record(sap: u8) -> Vec<u8> {
    let mut r = head(Op::CloseSap, 0x4586, 0x1c);
    r[0x0c..0x10].copy_from_slice(&IFACE.to_be_bytes());
    r[0x14] = 1;
    r[0x15] = sap;
    r
}

/// A transmit record at `at` naming a frame at `frame_at` and its inline address at `+0x26`.
fn transmit_record(at: u32, frame_at: u32, frame_len: u16) -> Vec<u8> {
    let mut r = head(Op::Transmit, 0x0001, 0x2c);
    r[0x0c..0x10].copy_from_slice(&frame_at.to_be_bytes());
    r[0x10..0x12].copy_from_slice(&frame_len.to_be_bytes());
    r[0x18..0x1c].copy_from_slice(&(at + 0x26).to_be_bytes());
    r[0x21] = 0x10;
    r[0x26..0x2c].copy_from_slice(&PEER);
    r
}

fn rec(at: u32, len: usize) -> Record {
    Record { addr: at, extent: len as u32 }
}

// 7 -- every operation's record one byte short of its minimum extent is refused, at the minimum
// decoded.
#[test]
fn records_shorter_than_their_minimum_extent_are_refused() {
    let mut m = mem();
    let records: Vec<(Op, Vec<u8>)> = vec![
        (Op::LapInit, lap_init_record()),
        (Op::OpenSap, open_record(0x04, 1)),
        (Op::CloseSap, close_record(0x04)),
        (Op::Transmit, transmit_record(BASE, BASE + 0x2000, 3)),
    ];
    for (op, r) in records {
        put(&mut m, BASE, &r);
        put(&mut m, BASE + 0x2000, &[4, 4, 3]);
        let min = op.minimum();
        let e = codec::decode(&m, Record { addr: BASE, extent: min - 1 }).unwrap_err();
        assert!(matches!(e, CodecError::Guest(GuestFault::Truncated { need, have, .. }) if need == min && have == min - 1), "{op:?}: {e:?}");
        assert_eq!(codec::decode(&m, Record { addr: BASE, extent: min }).unwrap().op(), op);
    }
    // the head alone: shorter than +0x06's operation
    assert!(matches!(codec::decode(&m, Record { addr: BASE, extent: 7 }), Err(CodecError::Guest(GuestFault::Truncated { .. }))));
    // a receive indication shorter than 0x26
    assert!(ReceiveIndication::decode(&m, Record { addr: BASE, extent: 0x25 }, 0xff).is_err());
}

// 8 -- pointers that are unmapped or wrap are refused before any byte is copied.
#[test]
fn unmapped_and_wrapping_guest_pointers_are_refused() {
    let mut m = mem();
    let at = BASE;
    // the frame pointer outside every mapping
    put(&mut m, at, &transmit_record(at, 0x0900_0000, 16));
    assert!(matches!(codec::decode(&m, rec(at, 0x2c)), Err(CodecError::Guest(GuestFault::Unmapped { addr: 0x0900_0000, len: 16 }))));
    // a frame that runs past the end of the mapping
    put(&mut m, at, &transmit_record(at, BASE + 0xfff8, 16));
    assert!(matches!(codec::decode(&m, rec(at, 0x2c)), Err(CodecError::Guest(GuestFault::Unmapped { .. }))));
    // a frame span that wraps 32 bits
    put(&mut m, at, &transmit_record(at, 0xffff_fff0, 0x20));
    assert!(matches!(codec::decode(&m, rec(at, 0x2c)), Err(CodecError::Guest(GuestFault::Wraps { addr: 0xffff_fff0, len: 0x20 }))));
    // the address pointer wraps
    let mut r = transmit_record(at, BASE + 0x2000, 3);
    r[0x18..0x1c].copy_from_slice(&0xffff_fffeu32.to_be_bytes());
    put(&mut m, at, &r);
    assert!(matches!(codec::decode(&m, rec(at, 0x2c)), Err(CodecError::Guest(GuestFault::Wraps { .. }))));
    // a record whose own span wraps
    assert!(matches!(codec::decode(&m, Record { addr: 0xffff_fff0, extent: 0x2c }), Err(CodecError::Guest(GuestFault::Wraps { .. }))));
    // a receive indication's optional bytes outside the mapping
    let ind = ReceiveIndication { word_14: 0, optional_at: 0x0900_0000, optional_len: 8, meta_1d: 0, meta_1e: 0, source: PEER };
    put(&mut m, at, &ind.encode());
    assert!(ReceiveIndication::decode(&m, rec(at, 0x26), 0xff).is_err());
}

// 14 -- an operation Acme does not define is a structured refusal: never a Bali record.
#[test]
fn unknown_operations_are_refused_and_never_decoded_as_bali() {
    let mut m = mem();
    for code in [0x0380u16, 0x0395, 0x03a2, 0x0d11, 0x0c0d] {
        let mut r = vec![0u8; 0x40];
        r[6..8].copy_from_slice(&code.to_be_bytes());
        // a Bali command halfword at +2 too: the Acme decoder reads +6 alone
        r[2..4].copy_from_slice(&0x0d11u16.to_be_bytes());
        put(&mut m, BASE, &r);
        let e = codec::decode(&m, rec(BASE, r.len())).unwrap_err();
        assert_eq!(e, CodecError::Unsupported { op: code, record: BASE });
        assert!(e.to_string().contains("not decoded as Bali"), "{e}");
    }
    // a receive indication is the IOP's, not a request
    let mut r = vec![0u8; 0x26];
    r[6..8].copy_from_slice(&Op::Receive.code().to_be_bytes());
    put(&mut m, BASE, &r);
    assert!(matches!(codec::decode(&m, rec(BASE, r.len())), Err(CodecError::NotARequest { op: Op::Receive, .. })));
}

// 15 -- the RISC port's codec is untouched: Bali's opcodes are its own, Acme's not among them.
#[test]
fn the_bali_lan_codec_keeps_its_own_commands() {
    use crate::lan;
    assert_eq!(lan::READ_MAC_CONFIG, 0x0c31);
    assert_eq!(lan::config::GET_CONFIG.value(), 0x0aa2);
    for op in [Op::LapInit, Op::Transmit, Op::Receive, Op::OpenSap, Op::CloseSap] {
        assert!((0x0390..=0x0394).contains(&op.code()));
        assert_ne!(op.code(), lan::READ_MAC_CONFIG);
    }
}

#[test]
fn nonzero_lcs_statuses_map_to_the_upper_tasks_errors() {
    assert_eq!(lcs_upper_error(0), None);
    assert_eq!((1..=6).map(|s| lcs_upper_error(s).unwrap()).collect::<Vec<_>>(), [0x3900_3210, 0x3900_3220, 0x3900_3230, 0x3900_3240, 0x3900_3250, 0x3900_3260]);
    assert_eq!(lcs_upper_error(7), Some(0x3900_3200));
    assert_eq!(lcs_upper_error(0xffff_ffff), Some(0x3900_3200));
}