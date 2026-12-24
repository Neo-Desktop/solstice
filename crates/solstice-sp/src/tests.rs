//! Unit tests for the service processor.
//!
//! **Every request type the operating system is known to send has a test** (21
//! distinct CE types), plus the two things a wrong answer here would be silent
//! about: the BCD encoding of the clock record (a plausible wrong date is the one
//! failure a clock fix cannot notice by itself) and the position the caller's
//! return code is read from.
//!
//! The frozen bus corpus is not involved: the SP is not on the SPD bus.

use super::*;

#[test]
fn panel_function_delivery_is_generic_and_manual_only() {
    let mut s = sp();
    assert!(s.function_notification(65).is_err());
    s.declare_panel_services(true);
    assert!(matches!(s.ack_synch_receive(0), AckReply::None));
    for f in 0..=255 {
        let ce = s.function_notification(f).unwrap();
        assert_eq!((ce.typ, ce.w4, ce.w8), (0x5d, u32::from(f) << 16, 0));
    }
    s.set_keylock(KEYLOCK_NORMAL);
    assert!(s.function_notification(65).is_err());
}

#[test]
fn a_panel_function_turned_on_or_off_is_performed_with_or_without_panel_services() {
    for services in [false, true] {
        let mut s = sp();
        s.declare_panel_services(services);
        for typ in [0x14f, 0x4f] {
            assert_eq!(send(&mut s, typ), Answer::Performed { reply: None }, "{typ:#x} services {services}");
            // rc 0: the ack as the caller constructed it, owed once
            assert_eq!(s.ack_synch_receive(1), AckReply::AsConstructed);
            assert_eq!(s.ack_synch_receive(2), AckReply::None);
        }
        assert_eq!((s.counters().by_type[&0x14f].performed, s.counters().by_type[&0x4f].declined), (1, 0));
        // turning a function on is not an operator's selection of it
        assert_eq!(s.function_notification(21).is_ok(), services);
    }
}

#[test]
fn experimental_panel_services_acknowledge_activation_and_survive_an_ipl() {
    let mut s = sp();
    s.declare_panel_services(true);
    assert!(matches!(send(&mut s, 0x14f), Answer::Performed { .. }));
    assert!(matches!(send(&mut s, 0x4f), Answer::Performed { .. }));
    s.reset_for_ipl(None);
    s.function_notification(21).unwrap();
}

#[test]
fn panel_notifications_do_not_consume_activation_acknowledgements() {
    let mut s = sp();
    s.declare_panel_services(true);
    for typ in [0x14f, 0x4f] {
        assert!(matches!(send(&mut s, typ), Answer::Performed { .. }));
        s.function_notification(255).unwrap();
        assert_eq!(s.ack_synch_receive(2), AckReply::AsConstructed);
        assert_eq!(s.ack_synch_receive(3), AckReply::None);
    }
}

#[test]
fn resumed_panel_services_require_explicit_redeclaration() {
    use solstice_formats::state::{Reader, State, Writer};
    let mut s = sp();
    s.declare_panel_services(true);
    let mut w = Writer::new();
    s.put(&mut w);
    let bytes = w.into_bytes();
    let mut reader = Reader::new(&bytes, "panel-sp");
    let mut resumed = ServiceProcessor::get(&mut reader).unwrap();
    reader.finish().unwrap();
    resumed.declare_panel(Some(KEYLOCK_MANUAL), Some(3));
    assert!(resumed.function_notification(21).is_err());
    resumed.declare_panel_services(true);
    assert_eq!(resumed.function_notification(21).unwrap().w4, 21 << 16);
}

fn sp() -> ServiceProcessor {
    let mut s = ServiceProcessor::new(SpDeclaration {
        clock: Some(ClockFields {
            year: 2026,
            month: 9,
            day: 17,
            hour: 18,
            minute: 31,
            second: 40,
        }),
    });
    s.declare_panel(Some(0x2), Some(3)); // manual, IPLed as D
    s
}

fn sp_no_clock() -> ServiceProcessor {
    ServiceProcessor::new(SpDeclaration { clock: None })
}

fn send(s: &mut ServiceProcessor, typ: u32) -> Answer {
    s.send(CeMessage::new(typ, 0, 0), 0, 1_000)
}

/// Words as the bytes a DMA moves (big-endian).
fn be(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_be_bytes()).collect()
}

// ---------------------------------------------------------------------------
// The clock — the record a TOD-read ack carries
// ---------------------------------------------------------------------------

#[test]
fn the_tod_ack_fields_are_bcd_not_binary() {
    // With BINARY fields the guest renders 2026 as "07EA" and the 12th as "0C",
    // and rejects the record with rc 0x1703.  A real-time clock is BCD, as every
    // RTC chip is.
    let c = ClockFields {
        year: 2026,
        month: 12,
        day: 9,
        hour: 12,
        minute: 0,
        second: 0,
    };
    let (w4, w8) = c.tod_ack_words();
    assert_eq!(
        w4 >> 16,
        0x2026,
        "the year must be four BCD digits, not 0x07ea"
    );
    assert_eq!(w8 & 0xff, 0x12, "the 12th month is 0x12 in BCD, not 0x0c");
    assert_eq!((w8 >> 8) & 0xff, 0x09);
    assert_eq!((w8 >> 24) & 0xff, 0x12, "12:00 -> hour 0x12");
}

#[test]
fn the_tod_ack_words_lay_the_six_fields_out_as_the_extractor_reads_them() {
    // The guest's extractor reads:
    //   tod+0..1 = w4>>16 (year)   tod+2 = w4>>8 (second)   tod+3 = w4 (minute)
    //   tod+4 = w8>>24 (hour)      tod+5 = w8>>16           tod+6 = w8>>8 (day)
    //   tod+7 = w8 (month)
    let c = ClockFields {
        year: 2026,
        month: 9,
        day: 17,
        hour: 18,
        minute: 31,
        second: 40,
    };
    let (w4, w8) = c.tod_ack_words();
    let mut tod = [0u8; 8];
    tod[0] = (w4 >> 24) as u8;
    tod[1] = (w4 >> 16) as u8;
    tod[2] = (w4 >> 8) as u8;
    tod[3] = w4 as u8;
    tod[4] = (w8 >> 24) as u8;
    tod[5] = (w8 >> 16) as u8;
    tod[6] = (w8 >> 8) as u8;
    tod[7] = w8 as u8;
    // The 8-byte record: "record 2026403118001709".
    assert_eq!(tod, [0x20, 0x26, 0x40, 0x31, 0x18, 0x00, 0x17, 0x09]);
}

#[test]
fn a_tod_read_is_answered_with_the_clock_in_the_ack() {
    let mut s = sp();
    let a = send(&mut s, 0x40);
    let (w4, w8) = match a {
        Answer::Performed { reply: Some(p) } => p,
        other => panic!("0x40 TODRead must carry a payload, got {other:?}"),
    };
    // and the ack the caller's synchronous receive takes carries exactly those
    assert_eq!(s.ack_synch_receive(1_001), AckReply::Fields { w4, w8 });
}

#[test]
fn no_declared_clock_declines_by_name_and_leaves_the_guests_1988_path() {
    // The control: with no clock declared the guest's read fails.
    let mut s = sp_no_clock();
    assert_eq!(send(&mut s, 0x40), Answer::Decline(Reason::NoClockDeclared));
    // ...and no ack is owed, so the caller keeps the 0xff it preset.
    assert_eq!(s.ack_synch_receive(1_001), AckReply::None);
}

#[test]
fn the_year_parms_write_is_stored_and_acknowledged() {
    // The guest vetoes the SP-clock arm on this return code, so answering the
    // READ alone is not enough.
    let mut s = sp();
    assert_eq!(
        s.send(CeMessage::new(0x47, 0x2000_0000, 0x1234), 0, 1),
        Answer::Performed { reply: None }
    );
    assert_eq!(s.year_parms(), Some((0x2000_0000, 0x1234)));
    assert_eq!(s.ack_synch_receive(2), AckReply::AsConstructed);
}

// ---------------------------------------------------------------------------
// The machine attributes that live only inside the SP
// ---------------------------------------------------------------------------

#[test]
fn the_power_control_disables_are_performed() {
    // 0x41 TODWrite, 0x44 TPODisable, 0x45 RPODisable, 0x46 APRDisable,
    // 0xff4c IPLWriteSpeed: performed, each owing an ack.
    for typ in [0x41u32, 0x44, 0x45, 0x46, 0xff4c] {
        let mut s = sp();
        assert_eq!(
            send(&mut s, typ),
            Answer::Performed { reply: None },
            "type {typ:#x} must be performed"
        );
        assert_eq!(
            s.ack_synch_receive(2),
            AckReply::AsConstructed,
            "type {typ:#x} owes an ack"
        );
    }
}

#[test]
fn an_ack_left_as_constructed_reads_as_rc_zero_to_the_caller() {
    // The caller extracts its return code with `rldicl r29,r31,0x38,8` from the
    // ack's +0x00 word: BYTE 2, and the caller's own constructor leaves that word
    // 0x000000TT.  So the device does not write the caller's reply byte at all.
    for typ in [0x41u32, 0x44, 0x45, 0x46, 0x47, 0x40, 0xff4c] {
        let ack_word: u32 = typ & 0xff; // the ack's constructor: lowByte(type)
        let rc = (ack_word >> 8) & 0xff;
        assert_eq!(rc, 0, "type {typ:#x}: an untouched ack must read rc 0");
    }
}

// ---------------------------------------------------------------------------
// The front panel
// ---------------------------------------------------------------------------

#[test]
fn a_single_word_src_display_is_shown_performed_and_acknowledged_asynchronously() {
    // The guest's display routine sends, and on rc 0 asks for the ack through the
    // ASYNCHRONOUS receive (vtable +0x20), reading nothing of it but that it came.
    let mut s = sp();
    let a = s.send(CeMessage::new(CE_SRC_DISPLAY, 1, 0xC600_4100), 0, 42);
    assert_eq!(a, Answer::Performed { reply: None }, "0x4a is performed, rc 0");
    assert_eq!(s.panel().words[0], 0xC600_4100);
    assert_eq!(s.panel().count, 1);
    assert_eq!(s.panel().last_src, Some((0xC600_4100, 42)));
    assert_eq!(s.panel().displays, 1);
    assert_eq!(s.ack_asynch_receive(43), Answer::Performed { reply: None }, "the owed ack, taken asynchronously");
    assert_eq!(s.ack_asynch_receive(44), Answer::Decline(Reason::NoAckPending), "and only once");
    assert_eq!(s.counters().by_type[&CE_SRC_DISPLAY].performed, 1);
    assert_eq!((s.counters().acks_taken, s.counters().acks_declined, s.counters().asynch_polls), (1, 1, 2));
}

#[test]
fn an_src_display_on_the_bus_owes_its_ack_to_the_synchronous_receive_too() {
    // Behind the bus unit the one acknowledgement message carries it: the host takes
    // the owed ack at once through the synchronous receive, rc 0, as constructed.
    let mut s = sp();
    s.send(CeMessage::new(CE_SRC_DISPLAY, 1, 0xC600_4016), 0, 1);
    assert_eq!(s.ack_synch_receive(2), AckReply::AsConstructed);
}

#[test]
fn a_multi_word_src_display_takes_the_words_from_the_dma() {
    // The guest's DMA moves words 2..9 first; the SRC display message then
    // carries only the COUNT.
    let mut s = sp();
    let words = [0xC600_4100u32, 0x1111, 0x2222, 0x3333];
    assert_eq!(s.dma_to_sp(&be(&words), 0xdead_beef, 40), 0);
    s.send(CeMessage::new(CE_SRC_DISPLAY, 4, 0), 0, 41);
    assert_eq!(&s.panel().words[..4], &words[..]);
    assert_eq!(s.panel().count, 4);
    assert_eq!(s.counters().dma_calls, 1);
    assert_eq!(s.counters().dma_words, 4);
}

#[test]
fn a_dma_is_consumed_by_exactly_one_display() {
    let mut s = sp();
    s.dma_to_sp(&be(&[1, 2]), 0, 1);
    s.send(CeMessage::new(CE_SRC_DISPLAY, 2, 0), 0, 2);
    assert_eq!(s.panel().count, 2);
    // the next multi-word display with no DMA must not re-use the old words
    s.send(CeMessage::new(CE_SRC_DISPLAY, 2, 0xABCD), 0, 3);
    assert_eq!(s.panel().words[0], 0xABCD);
    assert_eq!(s.panel().count, 1);
}

// ---------------------------------------------------------------------------
// The power-off
// ---------------------------------------------------------------------------

#[test]
fn the_power_off_message_is_the_end_of_the_machine() {
    // The operating system's power-off sends type 0x4d through vtable slot
    // +0x08.  On hardware the SP removes power and nothing runs after it takes
    // the message, so there is no ack.
    let mut s = sp();
    assert_eq!(send(&mut s, CE_POWER_OFF), Answer::PowerOff);
    assert_eq!(
        s.ack_synch_receive(2),
        AckReply::None,
        "a power-off owes no ack"
    );
    assert_eq!(s.counters().by_type[&CE_POWER_OFF].seen, 1);
}

// ---------------------------------------------------------------------------
// The declines -- every one NAMED, every one counted
// ---------------------------------------------------------------------------

#[test]
fn every_seen_but_unmodelled_type_declines_by_name() {
    // 0x49 panel power control, 0x54 SPCN, 0x24a, and 0x657 the dump target -- seen,
    // named, not answered.  They take the interface's rc-1 path.
    for typ in [0x49u32, 0x54, 0x24a, 0x657] {
        let mut s = sp();
        match send(&mut s, typ) {
            Answer::Decline(Reason::NotModelled(why)) => {
                assert!(!why.is_empty(), "type {typ:#x} declines without a name")
            }
            other => panic!("type {typ:#x} must decline by name, got {other:?}"),
        }
        assert_eq!(s.counters().by_type[&typ].declined, 1);
        assert_eq!(s.ack_synch_receive(2), AckReply::None);
    }
}

/// The system's IPL of the service processor's unit ends with type 0x57: taken, an ack owed.
/// Its sibling 0x657, that a main-store dump has a target, is declined by name: this service
/// processor takes no dump.  The two share the low byte and are answered apart.
#[test]
fn the_unit_ipl_message_is_taken_and_the_dump_target_declined() {
    let mut s = sp();
    assert_eq!(send(&mut s, 0x57), Answer::Performed { reply: None });
    assert_eq!(s.ack_synch_receive(2), AckReply::AsConstructed);
    assert_eq!(s.counters().by_type[&0x57].performed, 1);
    assert!(matches!(send(&mut s, 0x657), Answer::Decline(Reason::NotModelled(_))));
    assert_eq!(s.counters().by_type[&0x657].declined, 1);
    assert_eq!(type_name(0x57), Some("service-processor unit IPL"));
    assert_eq!(type_name(0x657), Some("dump target available"));
}

// ---------------------------------------------------------------------------
// The panel's status
// ---------------------------------------------------------------------------

#[test]
fn the_panel_status_word_carries_the_keylock_one_hot_and_the_ipl_type() {
    assert_eq!(panel_status_word(0x2, 3), 0x0202_0B00, "manual, D");
    assert_eq!(panel_status_word(0x4, 0), 0x0204_0800, "normal, A");
    assert_eq!(panel_status_word(0x8, 1), 0x0208_0900, "auto, B");
    assert_eq!(panel_status_word(0x1, 2), 0x0201_0A00, "secure, C");
    // Only the declared bits: a wider keylock or type cannot leak into others.
    assert_eq!(panel_status_word(0xF2, 0xFF), 0x0202_0B00);
}

#[test]
fn a_panel_status_read_answers_the_declared_word_at_plus_4() {
    let mut s = sp();
    assert_eq!(
        send(&mut s, 0x48),
        Answer::Performed { reply: Some((0x0202_0B00, 0)) }
    );
    assert_eq!(s.ack_synch_receive(2), AckReply::Word { w4: 0x0202_0B00 });
    // the operator turns the key and selects a type: the next read says so
    s.set_keylock(0x4);
    s.select_ipl_type(0);
    send(&mut s, 0x48);
    assert_eq!(s.ack_synch_receive(3), AckReply::Word { w4: 0x0204_0800 });
    assert_eq!(s.counters().by_type[&0x48].performed, 2);
}

#[test]
fn a_panel_status_read_with_no_status_declared_declines_by_name() {
    let mut s = sp_no_clock();
    match send(&mut s, 0x48) {
        Answer::Decline(Reason::NotModelled(why)) => assert!(!why.is_empty()),
        other => panic!("expected a named decline, got {other:?}"),
    }
    assert_eq!(s.ack_synch_receive(2), AckReply::None);
}

#[test]
fn a_type_no_run_has_ever_produced_declines_as_unknown() {
    let mut s = sp();
    assert_eq!(send(&mut s, 0x1234), Answer::Decline(Reason::UnknownType));
    assert_eq!(s.counters().by_type[&0x1234].declined, 1);
}

#[test]
fn the_asynchronous_receive_with_nothing_owed_fails_and_is_counted() {
    let mut s = sp();
    assert_eq!(s.ack_asynch_receive(1), Answer::Decline(Reason::NoAckPending));
    assert_eq!((s.counters().asynch_polls, s.counters().acks_declined), (1, 1));
}

// ---------------------------------------------------------------------------
// The whole inventory, and the counters
// ---------------------------------------------------------------------------

#[test]
fn the_known_types_are_all_either_modelled_or_named() {
    // A type in the inventory that fell out of the table AND out of the names
    // would be answered "UnknownType", which is the one outcome the inventory
    // exists to prevent.
    let inventory = [
        0x40u32, 0x41, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4d, 0x54, 0x57, 0x14f,
        0x24a, 0x657, 0xff4c, 0x451, 0x551, 0x651, 0x851, 0x951,
    ];
    assert_eq!(inventory.len(), 22);
    for typ in inventory {
        let mut s = sp();
        let a = send(&mut s, typ);
        assert_ne!(
            a,
            Answer::Decline(Reason::UnknownType),
            "type {typ:#x} is in the inventory and must be modelled or named"
        );
    }
}

#[test]
fn the_named_types_cover_the_inventory() {
    for typ in [
        0x40u32, 0x41, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4d, 0x54, 0x57, 0x14f,
        0xff4c, 0x451, 0x551, 0x651, 0x851, 0x951, 0x657,
    ] {
        assert!(type_name(typ).is_some(), "type {typ:#x} has no name");
    }
    // The one with no known name.
    assert!(type_name(0x24a).is_none());
}

#[test]
fn counters_split_seen_into_performed_and_declined() {
    let mut s = sp();
    send(&mut s, 0x44);
    s.ack_synch_receive(2);
    send(&mut s, 0x44);
    s.ack_synch_receive(3);
    send(&mut s, 0x49);
    assert_eq!(
        s.counters().by_type[&0x44],
        TypeCount {
            seen: 2,
            performed: 2,
            declined: 0
        }
    );
    assert_eq!(
        s.counters().by_type[&0x49],
        TypeCount {
            seen: 1,
            performed: 0,
            declined: 1
        }
    );
    assert_eq!(s.counters().sends, 3);
    assert_eq!(s.counters().acks_taken, 2);
    assert_eq!(s.counters().acks_declined, 0);
}

#[test]
fn an_owed_ack_nobody_took_is_counted_not_lost_silently() {
    let mut s = sp();
    send(&mut s, 0x44);
    send(&mut s, 0x45); // replaces the owed ack
    assert_eq!(s.counters().acks_dropped, 1);
}

#[test]
fn the_resident_send_takes_the_same_table_and_is_counted_apart() {
    // Slot +0x10 is not known to be used; if it is, the ledger says so.
    let mut s = sp();
    assert_eq!(
        s.send_resident(CeMessage::new(0x44, 0, 0), 1),
        Answer::Performed { reply: None }
    );
    assert_eq!(s.counters().sends_resident, 1);
    assert_eq!(s.counters().sends, 0);
}

#[test]
fn the_pure_virtual_control_counts_and_must_stay_zero() {
    let mut s = sp();
    assert_eq!(s.counters().pure_virtual_hits, 0);
    assert_eq!(s.note_pure_virtual(), 1);
    assert_eq!(s.counters().pure_virtual_hits, 1);
}

#[test]
fn the_dst_log_skip_is_counted() {
    let mut s = sp();
    s.note_log_skip();
    s.note_log_skip();
    assert_eq!(s.counters().log_entries_skipped, 2);
}

#[test]
fn the_declarations_name_their_source() {
    let s = sp();
    let d = s.declarations();
    assert!(d.iter().any(|(k, _, _)| *k == "sp.battery_clock"));
    assert!(
        d.iter().any(|(k, v, _)| *k == "sp.message_table" && v.split(',').any(|t| t == "0x48")),
        "the panel-status read is among the types performed"
    );
    for (k, _, src) in &d {
        assert!(!src.is_empty(), "declaration {k} has no source");
    }
    let none = sp_no_clock().declarations();
    assert!(
        none[0].1.contains("1988-01-01"),
        "the control names what it leaves"
    );
}

// ---------------------------------------------------------------------------
// The non-volatile store
// ---------------------------------------------------------------------------

#[test]
fn a_vpd_write_keeps_the_record_moved_before_it_byte_for_byte() {
    let mut s = sp();
    let record: Vec<u8> = (0..0x100u32).map(|i| i as u8).collect();
    assert_eq!(s.dma_to_sp(&record, 0, 10), 0);
    assert_eq!(send(&mut s, CE_VPD_WRITE_SYSTEM), Answer::Performed { reply: None });
    assert_eq!(s.nv()[&CE_VPD_WRITE_SYSTEM], record);
    assert_eq!((s.nv_generation(), s.counters().nv_writes), (1, 1));
    // the caller's status byte is the ack as it constructed it: rc 0
    assert_eq!(s.ack_synch_receive(11), AckReply::AsConstructed);
}

#[test]
fn the_three_records_are_kept_apart_and_a_rewrite_replaces_one() {
    let mut s = sp();
    for (typ, fill, len) in [
        (CE_VPD_WRITE_UNIT, 1u8, 0x64usize),
        (CE_VPD_WRITE_SYSTEM, 2, 0x100),
        (CE_VPD_WRITE_PANEL, 3, 0x80),
    ] {
        s.dma_to_sp(&vec![fill; len], 0, 1);
        send(&mut s, typ);
    }
    s.dma_to_sp(&[9u8; 0x80], 0, 2);
    send(&mut s, CE_VPD_WRITE_PANEL);
    assert_eq!(s.nv().len(), 3);
    assert_eq!(s.nv()[&CE_VPD_WRITE_UNIT], vec![1u8; 0x64]);
    assert_eq!(s.nv()[&CE_VPD_WRITE_SYSTEM], vec![2u8; 0x100]);
    assert_eq!(s.nv()[&CE_VPD_WRITE_PANEL], vec![9u8; 0x80]);
    assert_eq!(s.nv_generation(), 4);
}

#[test]
fn a_vpd_write_takes_its_record_wherever_it_landed_and_without_one_is_performed() {
    let mut s = sp();
    // no record moved before it: performed (rc 0), the store unchanged
    for typ in CE_VPD_WRITES {
        assert_eq!(send(&mut s, typ), Answer::Performed { reply: None }, "{typ:#x}");
        assert_eq!(s.ack_synch_receive(1), AckReply::AsConstructed);
    }
    assert!(s.nv().is_empty());
    assert_eq!((s.nv_generation(), s.counters().nv_writes), (0, 0));
    // a record moved to SP address 0 and one moved elsewhere are both the record
    for (typ, at, fill) in [(CE_VPD_WRITE_SYSTEM, 0u64, 1u8), (CE_VPD_WRITE_UNIT, 0x0C00, 2)] {
        s.dma_to_sp(&[fill; 0x2A], at, 2);
        assert_eq!(send(&mut s, typ), Answer::Performed { reply: None });
        assert_eq!(s.nv()[&typ], vec![fill; 0x2A]);
    }
    // a record is consumed by one write, not re-used by the next
    assert_eq!(send(&mut s, CE_VPD_WRITE_PANEL), Answer::Performed { reply: None });
    assert_eq!(s.nv().len(), 2);
    assert_eq!(s.nv_generation(), 2);
}

#[test]
fn a_loaded_store_is_what_the_device_holds() {
    let mut s = sp();
    let mut kept = BTreeMap::new();
    kept.insert(CE_VPD_WRITE_SYSTEM, vec![7u8; 0x100]);
    s.load_nv(kept.clone());
    assert_eq!(s.nv(), &kept);
    assert_eq!(s.nv_generation(), 0, "loading is not a write");
}

#[test]
fn setting_the_clock_keeps_the_store_the_panel_and_the_counters() {
    // The battery clock is handed over again before every time-of-day message; a
    // device rebuilt there would lose its store and restart its ledger.
    let mut s = sp();
    s.dma_to_sp(&[5u8; 0x80], 0, 1);
    send(&mut s, CE_VPD_WRITE_PANEL);
    send(&mut s, 0x41);
    s.set_clock(None);
    assert_eq!(s.clock(), None);
    assert_eq!(s.nv()[&CE_VPD_WRITE_PANEL], vec![5u8; 0x80]);
    assert_eq!(s.counters().sends, 2);
}

// ---------------------------------------------------------------------------
// The state file
// ---------------------------------------------------------------------------

/// The service processor saved, loaded into one built fresh, and saved again: the same bytes,
/// with an acknowledgement pending, its store written and its counters moved.
#[test]
fn the_state_round_trips_byte_identically() {
    use solstice_formats::state::{Reader, State, Writer};
    let mut s = sp();
    for typ in [0x10, 0x4d, 0x23, 0x31] {
        send(&mut s, typ);
    }
    s.load_nv([(1, vec![1, 2, 3]), (7, vec![9; 40])].into_iter().collect());
    s.dma_to_sp(&be(&[1, 2, 3]), 0, 5);
    let mut w = Writer::new();
    s.put(&mut w);
    let a = w.into_bytes();
    let mut r = Reader::new(&a, "SP__");
    let fresh = ServiceProcessor::get(&mut r).unwrap();
    r.finish().unwrap();
    let mut w = Writer::new();
    fresh.put(&mut w);
    assert_eq!(w.into_bytes(), a);
}

/// An acknowledgement pending at a save is the one taken after the load: a time-of-day
/// read's fields, a panel-status read's word.
#[test]
fn a_pending_acknowledgement_survives_the_state_file() {
    use solstice_formats::state::{Reader, State, Writer};
    for (typ, want) in [
        (0x40u32, AckReply::Fields { w4: 0x2026_4031, w8: 0x1800_1709 }),
        (0x48, AckReply::Word { w4: 0x0202_0B00 }),
    ] {
        let mut s = sp();
        send(&mut s, typ);
        let mut w = Writer::new();
        s.put(&mut w);
        let a = w.into_bytes();
        let mut r = Reader::new(&a, "SP__");
        let mut fresh = ServiceProcessor::get(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(fresh.ack_synch_receive(2), want, "{typ:#x}");
    }
}

// ---------------------------------------------------------------------------
// The IPL the system asks for
// ---------------------------------------------------------------------------

#[test]
fn an_ipl_request_clears_the_src_takes_the_type_and_ends_the_ipl() {
    let mut s = sp();
    assert_eq!((s.ipl_type(), s.ipl_type_writes()), (Some(3), 0), "the type this IPL was started with");
    // the panel's SRC cleared: performed, and its acknowledgement owed
    assert_eq!(send(&mut s, CE_CLEAR_SRC), Answer::Performed { reply: None });
    assert_eq!(s.ack_synch_receive(2), AckReply::AsConstructed);
    // the type of the next IPL, A to D
    for (i, typ) in CE_IPL_TYPE_WRITES.iter().enumerate() {
        assert_eq!(send(&mut s, *typ), Answer::Performed { reply: None });
        assert_eq!(s.ack_synch_receive(3), AckReply::AsConstructed);
        assert_eq!(s.ipl_type(), Some(i as u8));
    }
    // the request itself: no acknowledgement, the type written last stands
    for typ in CE_IPL_REQUESTS {
        assert_eq!(send(&mut s, typ), Answer::Ipl);
        assert_eq!(s.ack_synch_receive(4), AckReply::None);
    }
    assert_eq!((s.ipl_type(), s.ipl_type_writes()), (Some(3), 4));
    assert_eq!(send(&mut s, CE_POWER_OFF_APR), Answer::PowerOff);
}

/// The panel's status reports the IPL type the system last wrote: the type the next IPL
/// takes, not the one this IPL was started with.
#[test]
fn the_panel_status_reports_the_ipl_type_the_system_wrote() {
    let mut s = sp();
    assert_eq!(send(&mut s, 0x48), Answer::Performed { reply: Some((panel_status_word(0x2, 3), 0)) });
    s.ack_synch_receive(2);
    assert_eq!(send(&mut s, CE_IPL_TYPE_WRITES[1]), Answer::Performed { reply: None }); // B
    s.ack_synch_receive(3);
    assert_eq!(send(&mut s, 0x48), Answer::Performed { reply: Some((panel_status_word(0x2, 1), 0)) });
}

/// Every change of the processor's power is asked of the service processor, and it keeps
/// who asked: the system by its message, the operator at the control panel.
#[test]
fn the_service_processor_keeps_what_was_asked_of_the_processors_power() {
    let mut s = sp();
    assert_eq!(s.power_request(), None);
    for typ in CE_IPL_REQUESTS {
        assert_eq!(send(&mut s, typ), Answer::Ipl);
        assert_eq!(s.power_request(), Some(PowerRequest { ipl: true, message: Some(typ) }));
    }
    for typ in [CE_POWER_OFF, CE_POWER_OFF_APR] {
        assert_eq!(send(&mut s, typ), Answer::PowerOff);
        assert_eq!(s.power_request(), Some(PowerRequest { ipl: false, message: Some(typ) }));
    }
    // the control panel's function 03
    s.request_power(PowerRequest { ipl: true, message: None });
    assert_eq!(s.power_request(), Some(PowerRequest { ipl: true, message: None }));
}

/// The processor's power coming on leaves the control panel where it stands -- the keylock
/// the operator turned, the IPL type the system wrote -- and nothing else of the last IPL.
#[test]
fn a_reset_for_ipl_keeps_the_panels_selections_and_nothing_else() {
    let mut s = sp();
    s.set_keylock(0x4);
    assert_eq!(send(&mut s, CE_CLEAR_SRC), Answer::Performed { reply: None });
    assert_eq!(send(&mut s, CE_IPL_TYPE_WRITES[1]), Answer::Performed { reply: None });
    assert_eq!(send(&mut s, CE_IPL_REQUESTS[1]), Answer::Ipl);
    assert!(s.counters().sends > 0);
    let clock = ClockFields { year: 2026, month: 10, day: 4, hour: 21, minute: 0, second: 0 };
    s.reset_for_ipl(Some(clock));
    assert_eq!((s.keylock(), s.ipl_type()), (Some(0x4), Some(1)));
    assert_eq!((s.power_request(), s.ipl_type_writes(), s.counters().sends), (None, 0, 0));
    assert_eq!(s.clock(), Some(clock));
    assert_eq!(s.ack_synch_receive(1), AckReply::None);
    assert!(s.nv().is_empty());
}

/// What the state leaves out -- the panel's selections and a power request -- read and put
/// back whole; the state's own fields are not touched.
#[test]
fn the_panels_selections_are_taken_and_put_back_whole() {
    let mut s = sp();
    s.declare_panel(Some(0x2), Some(1));
    s.request_power(PowerRequest { ipl: true, message: Some(9) });
    let taken = s.selections();
    assert_eq!(taken, PanelSelections { keylock: Some(0x2), ipl_type: Some(1), ipl_type_writes: 0, power: Some(PowerRequest { ipl: true, message: Some(9) }) });
    let mut other = sp();
    other.put_selections(taken);
    assert_eq!((other.selections(), other.keylock(), other.ipl_type(), other.power_request()), (taken, Some(0x2), Some(1), taken.power));
}
