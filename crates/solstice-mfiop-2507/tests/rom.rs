//! The card from power on, on the user's own ROM image and panel firmware.
//!
//!     SOLSTICE_2507_ROM=<64 KB image> SOLSTICE_PANEL_ROM=<8 KB image> \
//!         [SOLSTICE_2507_DISK=<image of 520-byte sectors, raw or qcow2>] \
//!         cargo test --profile ci -p solstice-mfiop-2507 --test rom -- --nocapture
//!
//! Without both ROMs it passes without running.  With them the panel runs from its own reset;
//! the test presses Power On with the keylock in Normal, as an operator does, and the card's ROM runs from its
//! reset vectors.  With a disk at target 0 the ROM loads the card's program from it, and the
//! program runs to the first question only the system can answer.  The test prints the frames on the panel's
//! link, the error records the ROM posts and the messages sent.  With the disk it checks the
//! progress codes the ROM shows on the panel and that the ROM posts no error record: the
//! nonvolatile storage holds the card's and the system's records, built here, and the ROM
//! recalls them into its storage.  Nothing of the ROM is passed over: all its self-tests run.

mod support;

use solstice_mfiop_2507::adapter6152::{Adapter, Leads};
use solstice_mfiop_2507::disk::{Disk, Identity};
use solstice_mfiop_2507::nvram::Nvram;
use solstice_mfiop_2507::panel::{From, Key};
use solstice_mfiop_2507::records::{ebcdic4, CardRecord, SystemRecord, RECORD};
use solstice_mfiop_2507::ros6152::{Record, Ros};
use solstice_mfiop_2507::{Answer, Card, Send, System, Time};

/// Where the ROM posts an error record (the record's code in d2).
const ERROR_RECORD: u32 = 0x80_5F1E;
/// The progress codes the ROM shows on the panel (`C1 0x B1 yy` frames: x, yy), in order.
/// The 0x85, 0x81 and 0x90 counts step with the card's timer while the ROM waits.
const PROGRESS: [(u8, u8); 19] = [
    (0, 0x22), (0, 0x11), (1, 0x11), (2, 0x11), (3, 0x11), (4, 0x11), (5, 0x11), (6, 0x11), (7, 0x11), (8, 0x11), (9, 0x11),
    (0, 0x12), (0, 0x85), (1, 0x85), (0, 0x81), (0, 0x90), (1, 0x90), (2, 0x90), (0, 0xF0),
];

/// The direct select to unit 0 that only the system can answer: where the test stops.
const FIRST_QUESTION: u16 = 0x91;
/// What the loaded program sends up to then: (start, unit, port).  The ROM has made the card
/// known on the bus as it started the program, so the program does not announce itself; it looks
/// for unit 1F, then reads unit 0's status.
const SENDS: [(u8, u16, u16); 4] = [(0, 0x1F, 0xFF), (0, 0, 0xB1), (0, 0, 0xFF), (0, 0, 0x91)];

/// When the operator presses Power On (the keylock in Normal), and for how long.
const POWER_PRESS: (u64, u64) = (2_000_000_000, 100_000_000);
/// The most of the card's time the test runs.
const LIMIT: Time = Time::from_ns(300_000_000_000);

/// The system as far as the card's start-up needs it: a message is taken with status 0 and
/// its data given back; a direct select of status (port B1) is answered with zeros; any other
/// direct select finds no unit.
#[derive(Default)]
struct StartUp {
    sends: Vec<Send>,
}

impl System for StartUp {
    fn send(&mut self, s: Send) -> Answer {
        self.sends.push(s);
        match (s.start, s.port & 0xFF) {
            (1, _) => Answer::Completed { status: 0, reply: s.data },
            (0, 0xB1) => Answer::Completed { status: 0, reply: [0, 0] },
            _ => Answer::NoUnit,
        }
    }
    fn fetch(&mut self, _: u32, _: &mut [u8]) -> bool {
        false
    }
    fn store(&mut self, _: u32, _: &[u8]) -> bool {
        false
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

#[test]
#[ignore = "needs the user's files: SOLSTICE_2507_ROM and SOLSTICE_PANEL_ROM"]
fn the_card_runs_its_rom_from_power_on() {
    let (Some(rom), Some(panel)) = (std::env::var_os("SOLSTICE_2507_ROM"), std::env::var_os("SOLSTICE_PANEL_ROM")) else {
        panic!("SOLSTICE_2507_ROM and SOLSTICE_PANEL_ROM not both set");
    };
    let rom = std::fs::read(rom).expect("the card's ROM image");
    let panel = std::fs::read(panel).expect("the panel's firmware");
    let mut card = Card::new(&rom, Some(&panel)).expect("a card");
    // the communications adapter in slot 2, its ROS built here
    let ros = Ros { card_id: 0x34, ports: 0, records: vec![Record::Vectors { wanted: 8, alignment: 3 }, Record::Product { kind: 0, model: 0, length: 0x20 }] };
    card.board.adapters.push(Adapter::new(2, ros.build(), 0x6B, Leads::Wrap));
    // the records in the nonvolatile storage: the card's, and a system's with a made-up serial
    let card_record = CardRecord { card_type: 0x2507, level: 1, load_id: 0 };
    let system_record = SystemRecord { load_id: 0, word_4: 0, serial: [0, 0, 0, 0x10, 0x01, 0, 0, 0x01], machine_type: ebcdic4("9404"), model: ebcdic4("B10") };
    card.board.nvram = Nvram::with_records(&card_record, &system_record);
    let disk = std::env::var("SOLSTICE_2507_DISK").ok();
    if let Some(path) = &disk {
        let store = support::ImageStore::open(path).expect("the disk image");
        println!("disk at target 0: {} sectors", solstice_mfiop_2507::disk::BlockStore::sectors(&store));
        card.board.scsi.attach(0, Box::new(Disk::new(Box::new(store), Identity::new("IBM", "6100", ""))));
    }
    let mut system = StartUp::default();
    let mut entered: Option<(Time, u32)> = None;
    let mut pressed = false;
    let mut errors: Vec<(Time, u16, u16)> = Vec::new();
    let stop = loop {
        let now = card.now();
        if !pressed && now.ns() >= POWER_PRESS.0 {
            card.board.panel.press(Key::PowerOn);
            pressed = true;
        }
        if pressed && now.ns() >= POWER_PRESS.0 + POWER_PRESS.1 {
            card.board.panel.release(Key::PowerOn);
        }
        if card.running() && !card.cpu.stopped {
            let pc = card.cpu.pc;
            if pc == ERROR_RECORD {
                errors.push((now, card.cpu.d[2] as u16, card.board.read(0x40_83FA, solstice_cpu_m68k::Size::Word).unwrap_or(0) as u16));
            }
            if entered.is_none() && pc < 0x20_0000 {
                entered = Some((now, pc));
            }
        }
        if let Err(s) = card.step(&mut system) {
            break format!("stopped: {s:x?} at {:?}", card.now());
        }
        if system.sends.iter().any(|s| s.start == 0 && s.unit == 0 && s.port & 0xFF == FIRST_QUESTION) {
            break "the program asked the system its first question".into();
        }
        if card.now() >= LIMIT {
            break format!("the card's time limit reached at pc {:06x}", card.cpu.pc);
        }
    };
    println!("{stop}");
    match entered {
        Some((t, pc)) => println!("the program loaded by the ROM entered at {pc:06X}, {} ns", t.ns()),
        None => println!("the ROM did not enter a loaded program"),
    }
    println!("error records posted:");
    for (t, code, test) in &errors {
        println!("  {:>14} ns  {code:04X}  (test and progress {test:04X})", t.ns());
    }
    println!("the card's record in the copy: {:?}", card.board.nvram.card_record());
    println!("the system's record in the copy: {:?}", card.board.nvram.system_record());
    println!("frames on the panel's link:");
    for f in &card.board.panel.frames {
        println!("  {:>14} ns  {}  {}", f.at.ns(), if f.from == From::Card { "card ->" } else { "<- panel" }, hex(&f.bytes));
    }
    println!("panel shows |{}|", card.board.panel.display());
    println!("messages sent:");
    for (t, s) in &card.board.mailbox.sent {
        println!("  {:>14} ns  start {:02X} unit {:04X} port {:04X} function {:08X} data {:08X} {:08X}", t.ns(), s.start, s.unit, s.port, s.function, s.data[0], s.data[1]);
    }
    println!("SCSI commands: {}", card.board.scsi.commands_done.len());
    for (t, id, cdb) in card.board.scsi.commands_done.iter().take(40) {
        println!("  {:>14} ns  target {id}  {}", t.ns(), hex(cdb));
    }
    assert!(card.running(), "the panel let the card out of reset");
    assert!(!card.board.panel.frames.is_empty(), "the ROM talked to the panel");
    if disk.is_some() {
        assert!(entered.is_some(), "{stop}");
        assert!(stop.starts_with("the program asked"), "{stop}");
        assert_eq!(system.sends.iter().map(|s| (s.start, s.unit, s.port & 0xFF)).collect::<Vec<_>>(), SENDS);
        let progress: Vec<(u8, u8)> = card.board.panel.frames.iter().filter(|f| f.from == From::Card && f.bytes[0] == 0xC1 && f.bytes[2] == 0xB1).map(|f| (f.bytes[1], f.bytes[3])).collect();
        assert_eq!(progress, PROGRESS);
        assert_eq!(errors.iter().map(|e| e.1).collect::<Vec<_>>(), Vec::<u16>::new(), "no error record");
        let mut ram = |at: u32, n: usize| -> Vec<u8> { (0..n as u32).map(|k| card.board.read(at + k, solstice_cpu_m68k::Size::Byte).unwrap() as u8).collect() };
        assert_eq!(ram(0x3B00, RECORD), card_record.bytes(), "the card's record recalled");
        assert_eq!(ram(0xA14, RECORD), system_record.bytes(), "the system's record recalled");
        assert_eq!((ram(0x3B69, 1)[0], ram(0xA01, 1)[0]), (0, 0), "both read as stored");
        assert_eq!(card.board.nvram.system_record(), Ok(system_record), "the copy the machine keeps");
    }
}

/// The card as the test above builds it, with the disk if one is given.
fn built(rom: &[u8], panel: &[u8], disk: Option<&str>) -> Card {
    let mut card = Card::new(rom, Some(panel)).expect("a card");
    let ros = Ros { card_id: 0x34, ports: 0, records: vec![Record::Vectors { wanted: 8, alignment: 3 }, Record::Product { kind: 0, model: 0, length: 0x20 }] };
    card.board.adapters.push(Adapter::new(2, ros.build(), 0x6B, Leads::Wrap));
    if let Some(path) = disk {
        let store = support::ImageStore::open(path).expect("the disk image");
        card.board.scsi.attach(0, Box::new(Disk::new(Box::new(store), Identity::new("IBM", "6100", ""))));
    }
    card
}

/// A snapshot taken while the ROM loads the program from the disk, loaded into a second card
/// built the same way: both run on alike.
#[test]
#[ignore = "needs the user's files: SOLSTICE_2507_ROM, SOLSTICE_PANEL_ROM and SOLSTICE_2507_DISK"]
fn a_snapshot_of_the_card_at_work_runs_on_alike() {
    let (Some(rom), Some(panel), Ok(disk)) = (std::env::var_os("SOLSTICE_2507_ROM"), std::env::var_os("SOLSTICE_PANEL_ROM"), std::env::var("SOLSTICE_2507_DISK")) else {
        panic!("SOLSTICE_2507_ROM, SOLSTICE_PANEL_ROM and SOLSTICE_2507_DISK not all set");
    };
    let rom = std::fs::read(rom).expect("the card's ROM image");
    let panel = std::fs::read(panel).expect("the panel's firmware");
    let mut card = built(&rom, &panel, Some(&disk));
    let mut system = StartUp::default();
    let step = |card: &mut Card, system: &mut StartUp| {
        let t = card.now().ns();
        if (POWER_PRESS.0..POWER_PRESS.0 + POWER_PRESS.1).contains(&t) {
            card.board.panel.press(Key::PowerOn);
        } else if t >= POWER_PRESS.0 + POWER_PRESS.1 {
            card.board.panel.release(Key::PowerOn);
        }
        card.step(system).expect("the card runs");
    };
    // into the ROM's first commands to the disk
    while card.board.scsi.commands_done.is_empty() {
        step(&mut card, &mut system);
    }
    let until = card.now();
    let snapshot = card.save().expect("a snapshot");
    let mut other = built(&rom, &panel, Some(&disk));
    other.load(&snapshot).expect("the snapshot loads");
    let mut system2 = StartUp::default();
    for _ in 0..3_000_000 {
        step(&mut card, &mut system);
        step(&mut other, &mut system2);
    }
    println!("snapshot of {} bytes at {} ns; both at {} ns, pc {:06X}", snapshot.len(), until.ns(), card.now().ns(), card.cpu.pc);
    assert_eq!((other.now(), other.cpu.pc), (card.now(), card.cpu.pc));
    assert!(other.save().unwrap() == card.save().unwrap(), "the two cards' states agree");
    assert_eq!(other.board.scsi.commands_done, card.board.scsi.commands_done[1..], "the same commands after the snapshot");
}
