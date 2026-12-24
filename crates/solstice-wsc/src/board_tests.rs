use super::*;
use solstice_devices::twinax_station::{lookup, TwinaxStation};

fn board_with_station() -> Board {
    let st = TwinaxStation::new(lookup("3196", "A1").unwrap(), 2);
    Board { ram: vec![0; 0x100000], ports: vec![Port { port: 1, station: st, remote: None }], printers: Vec::new(), pending: Vec::new(), done: 0, next_slot: 1, vpd: Vec::new(), dma: None, ring_news: Default::default(), ring_running: false, events: Vec::new(), stop: None }
}

/// A block at paragraph `para`: flags/op, station, mode, then `rest` from +3.
fn block(b: &mut Board, para: u16, head: [u8; 3], rest: &[u8]) {
    let a = usize::from(para) << 4;
    b.ram[a..a + 16].fill(0);
    b.ram[a..a + 3].copy_from_slice(&head);
    b.ram[a + 3..a + 3 + rest.len()].copy_from_slice(rest);
}

fn go(b: &mut Board, head: u16) {
    b.write8((LINE + 4) as u32, (head >> 8) as u8);
    b.write8((LINE + 5) as u32, head as u8);
    b.write8((LINE + 2) as u32, 0x01);
}

#[test]
fn a_chain_carries_frames_and_a_poll_to_the_station_it_names() {
    let mut b = board_with_station();
    // frames at 0x2000: Set Mode, EOQ; then Load Address Counter 0x0010, WDLC count 2 C1 C2, EOQ
    b.ram[0x2000..0x2003].copy_from_slice(&[0x13, 0x00, 0x62]);
    b.ram[0x2010..0x2019].copy_from_slice(&[0x15, 0x00, 0x10, 0x11, 0x02, 0xC1, 0xC2, 0x62, 0x00]);
    // 0x100: transmit 3 frames from 0x2000 -> 0x101: poll 0x10 -> 0x102: transmit 8 from 0x2010 -> 0x103: poll (stop)
    // rest from +3: +6/+7 the address, +8/+9 the length, +0x0E/+0x0F the link
    block(&mut b, 0x100, [0x2B, 0x12, 0x03], &[0, 0, 0, 0x20, 0x00, 0x00, 0x03, 0, 0, 0, 0, 0x01, 0x01]);
    block(&mut b, 0x101, [0x34, 0x12, 0x02], &[0x71, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01, 0x02]);
    block(&mut b, 0x102, [0x2B, 0x12, 0x03], &[0, 0, 0, 0x20, 0x10, 0x00, 0x08, 0, 0, 0, 0, 0x01, 0x03]);
    block(&mut b, 0x103, [0x54, 0x12, 0x02], &[0x71, 0x30]);
    go(&mut b, 0x100);
    let Some(Event::Line(done)) = b.events.pop() else { panic!("{:?}", b.events) };
    assert_eq!(done.len(), 4, "{done:?}");
    assert!(done.iter().all(|d| d.status == 0), "{done:?}");
    assert_eq!(&b.ram[0x1016..0x1018], [0x01, 0x00], "the poll response after Set Mode: level 1, no key");
    let st = &b.ports[0].station;
    assert_eq!(&st.regen()[0x10..0x12], [0xC1, 0xC2]);
    assert_eq!(b.ram[LINE] & 0x20, 0x20, "the chain completed");
    assert_eq!(b.pending, [crate::LINE_VECTOR]);
    b.write8(LINE as u32, 0x20);
    assert_eq!(b.ram[LINE] & 0x20, 0, "acknowledged");
}

#[test]
fn a_block_for_a_station_not_on_the_cable_has_no_response() {
    let mut b = board_with_station();
    block(&mut b, 0x100, [0x0A, 0x13, 0x0A], &[0x51, 0x10]);
    go(&mut b, 0x100);
    assert_eq!(b.ram[0x100C], line::NO_RESPONSE);
    block(&mut b, 0x100, [0x0E, 0x12, 0x0F], &[]);
    go(&mut b, 0x100);
    assert_eq!(b.ram[0x100C], line::UNKNOWN_MODE);
}

#[test]
fn an_activate_read_block_takes_the_stations_answer_into_its_buffer() {
    let mut b = board_with_station();
    b.ports[0].station.receive(&[solstice_devices::Frame::new(2, 0x13), solstice_devices::Frame::new(2, 0x00), solstice_devices::Frame::last(0x62)]);
    b.ports[0].station.receive(&[solstice_devices::Frame::new(2, 0x10)]);
    // Read Device ID to the model ID, then mode 07: one byte into 0x3000
    b.ram[0x2000] = 0x8C;
    block(&mut b, 0x100, [0x23, 0x12, 0x03], &[0, 0, 0, 0x20, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0x01, 0x01]);
    block(&mut b, 0x101, [0x42, 0x12, 0x07], &[0x60, 0, 0, 0x30, 0x00, 0x00, 0x01]);
    go(&mut b, 0x100);
    assert_eq!(b.ram[0x3000], 0x10, "the 3196's model ID");
    assert_eq!(b.ram[0x101C], 0);
}

#[test]
fn a_keystroke_comes_back_in_the_poll_block() {
    let mut b = board_with_station();
    b.ports[0].station.receive(&[solstice_devices::Frame::new(2, 0x13), solstice_devices::Frame::new(2, 0x00), solstice_devices::Frame::last(0x62)]);
    b.ports[0].station.receive(&[solstice_devices::Frame::new(2, 0x10)]);
    b.ports[0].station.key(0x1C);
    block(&mut b, 0x100, [0x4A, 0x12, 0x0A], &[0x52, 0x30]);
    go(&mut b, 0x100);
    assert_eq!(&b.ram[0x1006..0x1008], [0x00, 0x1C], "level flipped, the key");
}

#[test]
fn the_mailbox_takes_a_message_in_and_sends_one_out() {
    let mut w = Wsc::new(Vec::new());
    assert!(w.deliver(0xC0, 0, &[0, 0, 0, 0x0E, 1, 2, 3, 4, 5, 6, 7, 8]));
    let r = w.ram();
    assert_eq!(&r[MAILBOX + 0x10..MAILBOX + 0x18], [0, 0, 0, 0xC0, 0, 0, 0, 0x0E], "slot 1 first");
    assert_eq!(w.board.pending, [BUS_VECTOR]);
    assert_eq!(w.board.read8((MAILBOX + 0xFF) as u32), 0x01, "slot 1 full");
    assert!(w.deliver(0xC0, 0, &[0; 12]) && w.deliver(0xC0, 0, &[0; 12]));
    assert_eq!(w.board.read8((MAILBOX + 0xFF) as u32), 0x07, "slots 1-3 full");
    assert!(!w.deliver(0xC0, 0, &[0; 12]), "the next slot (1) is still full");
    // the controller takes slot 1: its full flag cleared
    w.board.write16((MAILBOX + 0xF0) as u32, 0);
    assert!(w.deliver(0xC0, 0, &[0; 12]), "slot 1 again");
    // outbound
    let b = &mut w.board;
    b.write8((MAILBOX + 2) as u32, 0xD7);
    b.write8((MAILBOX + 3) as u32, 0);
    for i in 0..12 {
        b.write8((MAILBOX + 4 + i) as u32, i as u8);
    }
    b.write16((MAILBOX + 0xFC) as u32, 0);
    assert_eq!(b.events, [Event::Sent { class: 0xD7, unit: 0, data: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11] }]);
    assert_eq!(b.read8((MAILBOX + 0xFF) as u32) & 0x08, 0x08, "the send is done");
    assert_eq!(b.read8((MAILBOX + 0xFF) as u32) & 0x08, 0, "read once");
}

#[test]
fn a_dma_start_names_both_sides_and_its_end_moves_the_counter() {
    let mut w = Wsc::new(Vec::new());
    let b = &mut w.board;
    b.write16((MAILBOX + 0x80) as u32, 0x6900);
    b.write16((MAILBOX + 0x82) as u32, 0x60B8);
    b.write16(DMA as u32, 0x0020);
    b.write16((DMA + 2) as u32, 0x0048);
    b.write8((DMA + 4) as u32, 0x01);
    b.write8((DMA + 5) as u32, 0x04);
    b.write16((MAILBOX + 0x84) as u32, 0);
    let d = w.take_dma().unwrap();
    assert_eq!(d, Dma { system: 0x0069B860, local: 0x10020, len: 0x48, to_system: false });
    w.local_mut(&d)[0] = 0xAB;
    assert_eq!(w.ram()[0x10020], 0xAB);
    w.dma_done(&d, 0);
    assert_eq!(&w.ram()[DMA..DMA + 2], [0x68, 0x00], "0x20 + 0x48");
    assert_eq!(w.board.read8((MAILBOX + 0xFF) as u32) & 0x10, 0x10, "DMA done");
}

#[test]
fn a_transfer_at_or_into_the_registers_moves_only_ram() {
    let w = Wsc::new(Vec::new());
    let at = |local: u32, len: u16| w.local(&Dma { system: 0, local, len, to_system: true }).len();
    assert_eq!(at(0xF7000, 0x40), 0, "the identity store is not RAM: nothing, and no panic");
    assert_eq!(at(0xEFFF0, 0x40), 0x10, "up to F0000");
    assert_eq!(at(0x10000, 0x40), 0x40);
}

#[test]
fn an_lfs_page_past_the_load_is_refused_and_writes_nothing() {
    let mut w = Wsc::new(Vec::new());
    let before = w.ram()[0xF0000..].to_vec();
    assert!(w.load_page(LOAD_PAGES - 1, &[0x5A; 512]));
    assert!(!w.load_page(LOAD_PAGES, &[0xA5; 512]), "page 480 would land on F0000");
    assert!(!w.load_page(1504, &[0xA5; 512]), "past the 1 MB: no panic");
    assert_eq!(w.ram()[0xF0000..], before[..]);
}

/// A station set to its mode and a ring of one poll block (mode 0A, poll with ACK) linked to
/// itself at paragraph 0x150, not armed.
fn board_with_ring() -> Board {
    let mut b = board_with_station();
    b.ram[0x2000..0x2003].copy_from_slice(&[0x13, 0x00, 0x62]);
    block(&mut b, 0x100, [0x2B, 0x12, 0x03], &[0, 0, 0, 0x20, 0x00, 0x00, 0x03, 0, 0, 0, 0, 0x01, 0x01]);
    block(&mut b, 0x101, [0x54, 0x12, 0x02], &[0x71, 0x10]);
    go(&mut b, 0x100);
    b.pending.clear();
    b.write8(LINE as u32, 0x20);
    block(&mut b, 0x150, [0x11, 0x12, 0x0A], &[0x52, 0x30, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01, 0x50]);
    b.ram[LINE + 6..LINE + 8].copy_from_slice(&[0x01, 0x50]);
    b
}

fn ring(b: &mut Board) {
    line::poll_armed(&mut b.ram, 0x150, &mut b.ports, &mut b.printers, &mut b.ring_news);
}

#[test]
fn a_ring_block_is_polled_once_for_each_arming() {
    let mut b = board_with_ring();
    ring(&mut b);
    assert!(b.ring_news.is_empty(), "not armed: not polled");
    b.ram[0x1500] = 0x17;
    ring(&mut b);
    assert_eq!(b.ram[0x1500], 0x11, "polled: the armed bits cleared");
    assert_eq!(b.ram[0x150A], 0x01, "level 1 after Set Mode, the block knew level 0: it follows");
    assert_eq!(b.ram[0x150C], 0x00, "no key came with it: not told as a new response");
    assert_eq!(b.ring_news, [0x150], "and the response is told, a keystroke or none");
}

/// The 1988 build of the controller's code takes +0x0C = 0x20 for a keystroke whatever the
/// keyboard frame holds: the device says it only for a response at a new level.
#[test]
fn a_ring_poll_says_new_only_for_a_response_at_a_new_level() {
    let mut b = board_with_ring();
    b.ram[0x1500] = 0x17;
    ring(&mut b);
    b.ring_news.clear();
    // armed anew, nothing typed: the same level
    b.ram[0x1500] = 0x17;
    ring(&mut b);
    assert_eq!(b.ring_news, [0x150], "told all the same");
    assert_eq!(&b.ram[0x1506..0x1508], [0x01, 0x00]);
    assert_eq!(b.ram[0x150C], 0x00, "not a new response");
    b.ring_news.clear();
    // a keystroke: the level flips
    b.ports[0].station.key(0x29);
    b.ram[0x1500] = 0x17;
    ring(&mut b);
    assert_eq!(&b.ram[0x1506..0x1508], [0x00, 0x29]);
    assert_eq!(b.ram[0x150C], 0x20, "a new response");
    assert_eq!(b.ram[0x150A], 0x00, "the block follows the level");
    b.ring_news.clear();
    // the code's own poll (mode 08) brought the next level and the code flipped the bit itself
    b.ports[0].station.key(0x1C);
    block(&mut b, 0x101, [0x54, 0x12, 0x08], &[0x71, 0x30]);
    go(&mut b, 0x101);
    assert_eq!(&b.ram[0x1016..0x1018], [0x01, 0x1C]);
    b.ram[0x150A] ^= 0x01;
    b.ram[0x1500] = 0x17;
    ring(&mut b);
    assert_eq!(b.ram[0x150C], 0x00, "the ring does not say it twice");
}

/// A ring block the code turned into a watch for not busy (mode 02, poll 10, armed with 14).
#[test]
fn a_ring_watch_polls_until_the_station_is_not_busy() {
    let mut b = board_with_ring();
    b.ram[0x1502] = 0x02;
    b.ram[0x1504] = 0x10;
    b.ram[0x1500] = 0x14;
    ring(&mut b);
    assert_eq!(b.ram[0x1500], 0x10, "polled: the armed bits cleared");
    assert_eq!(&b.ram[0x1506..0x1508], [0x01, 0x00]);
    assert_eq!(b.ram[0x150C], 0x00);
    assert_eq!(b.ring_news, [0x150]);
}

#[test]
fn a_keystroke_told_is_not_polled_away_before_the_code_arms_its_block_anew() {
    let mut b = board_with_ring();
    b.ports[0].station.key(0x29);
    b.ports[0].station.key(0x1C);
    b.ram[0x1500] = 0x17;
    ring(&mut b);
    assert_eq!(b.ram[0x1507], 0x29, "the keystroke in the block");
    // the code takes the news and works on the key: the block stays as the device left it
    b.ring_news.clear();
    ring(&mut b);
    ring(&mut b);
    assert_eq!(b.ram[0x1507], 0x29, "not polled again: the poll would acknowledge the key");
    assert!(b.ring_news.is_empty());
    // the code arms the block anew: the poll acknowledges the first key and brings the second
    b.ram[0x1500] = 0x17;
    ring(&mut b);
    assert_eq!(b.ram[0x1507], 0x1C, "the next keystroke, none lost");
}

#[test]
fn a_poll_the_code_cancelled_is_never_made() {
    let mut b = board_with_ring();
    b.ports[0].station.key(0x29);
    // armed, then the code's station check finds the poll still out and takes it back
    b.ram[0x1500] = 0x17;
    b.ram[0x1500] &= !0x0E;
    ring(&mut b);
    assert!(b.ring_news.is_empty(), "nothing told");
    assert_eq!(b.ports[0].station.keys_waiting(), 1, "and the key is still the station's");
}

#[test]
fn a_frozen_device_tells_no_news_until_it_is_thawed() {
    let mut b = board_with_ring();
    b.write8((LINE + 2) as u32, 0x03);
    b.ram[0x1500] = 0x17;
    ring(&mut b);
    b.write8((LINE + 2) as u32, 0x05);
    b.tell_news();
    assert_eq!(b.ram[LINE] & 0x08, 0, "frozen: silent");
    assert!(b.pending.is_empty());
    b.write8((LINE + 2) as u32, 0x06);
    assert_eq!(b.ram[LINE] & 0x08, 0x08, "thawed: told");
    assert_eq!(&b.ram[LINE + 0x0C..LINE + 0x0E], [0x01, 0x50]);
    assert_eq!(b.pending, [crate::LINE_VECTOR]);
}

/// The board with its station another program's, which answers as `answer` says.
fn board_with_program(answer: impl FnMut(&[u8]) -> Option<Vec<u8>> + Send + 'static) -> (Board, std::thread::JoinHandle<Vec<Vec<u8>>>) {
    let mut b = board_with_station();
    let r = crate::remote::RemoteStation::listen(&["127.0.0.1:0".parse().unwrap()]);
    let program = crate::remote::test_program(&r, answer);
    b.ports[0].remote = Some(r);
    (b, program)
}

/// Mode 02 at 0x100, the poll the code puts after a command; its status and the poll response.
fn poll_after_command(b: &mut Board) -> (u8, u8) {
    block(b, 0x100, [0x54, 0x12, 0x02], &[0x71, 0x10]);
    go(b, 0x100);
    (b.ram[0x100C], b.ram[0x1006])
}

/// Mode 01 at 0x100: the one-byte command `command`.
fn command(b: &mut Board, command: u8) {
    block(b, 0x100, [0x4B, 0x12, 0x01], &[0x01, command]);
    go(b, 0x100);
}

#[test]
fn a_poll_after_a_command_waits_until_a_linked_station_is_not_busy() {
    let mut polls = 0;
    let (mut b, program) = board_with_program(move |_| {
        polls += 1;
        Some(vec![if polls <= 5 { 0x80 } else { 0x01 }])
    });
    assert_eq!(poll_after_command(&mut b), (0, 0x01));
    drop(b);
    assert_eq!(program.join().unwrap(), vec![vec![0x10]; 6], "five busy answers, then the one reported");
}

#[test]
fn a_command_waits_until_a_linked_station_is_not_busy() {
    let mut polls = 0;
    let (mut b, program) = board_with_program(move |m| {
        if m != [0x10] {
            return Some(Vec::new());
        }
        polls += 1;
        Some(vec![if polls <= 5 { 0x80 } else { 0x00 }])
    });
    // a poll of mode 08 reports busy as it is
    block(&mut b, 0x100, [0x54, 0x12, 0x08], &[0x71, 0x10]);
    go(&mut b, 0x100);
    assert_eq!(b.ram[0x1006], 0x80);
    command(&mut b, 0x62);
    drop(b);
    let mut want = vec![vec![0x10]; 6];
    want.push(vec![0x62]);
    assert_eq!(program.join().unwrap(), want, "polled until not busy, then the command");
}

#[test]
fn a_linked_station_that_stays_busy_is_waited_for_no_longer_than_the_bound() {
    let (mut b, program) = board_with_program(|m| Some(if m == [0x10] { vec![0x80] } else { Vec::new() }));
    assert_eq!(poll_after_command(&mut b), (0, 0x80), "reported busy, as it is");
    command(&mut b, 0x62);
    drop(b);
    let seen = program.join().unwrap();
    let bound = line::BUSY_POLLS as usize;
    assert_eq!(seen.len(), (1 + bound) + (bound + 1));
    assert_eq!(seen.iter().position(|m| m == &[0x62]), Some(seen.len() - 1), "the command goes out after the bound");
}

#[test]
fn commands_to_a_linked_station_whose_program_left_while_busy_do_not_wait() {
    let mut polls = 0;
    let (mut b, program) = board_with_program(move |_| {
        polls += 1;
        (polls == 1).then(|| vec![0x80])
    });
    block(&mut b, 0x100, [0x54, 0x12, 0x08], &[0x71, 0x10]);
    go(&mut b, 0x100);
    assert_eq!(b.ram[0x1006], 0x80);
    program_gone(&mut b);
    program.join().unwrap();
    let start = std::time::Instant::now();
    for _ in 0..3 {
        command(&mut b, 0x62);
    }
    // one wait to the bound is at least BUSY_POLLS x 0.5 ms = 1 s
    assert!(start.elapsed() < std::time::Duration::from_millis(500), "{:?}", start.elapsed());
}

/// The poll that finds the program gone.
fn program_gone(b: &mut Board) {
    block(b, 0x100, [0x54, 0x12, 0x08], &[0x71, 0x10]);
    go(b, 0x100);
    assert_eq!(b.ram[0x100C], line::NO_RESPONSE);
}
