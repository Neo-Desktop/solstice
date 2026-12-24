//! The card's cold start on the user's own ROM image, on a bench: no machine, a system that
//! does what the IPL exchange needs.
//!
//!     SOLSTICE_LAN_ROM=<image> [SOLSTICE_LAN_LOADS=<dir>] cargo test --release \
//!         -p solstice-lan-iop --test cold_start -- --nocapture
//!
//! Without `SOLSTICE_LAN_ROM` it passes without running.  With it the ROM must run its power-on
//! tests through and send its first message.  With `SOLSTICE_LAN_LOADS` too (a directory of
//! the card's loads, each file named by its eight-digit load ID) the loads the card asks for
//! are pushed to it, and it must be given every one it asks for and touch nothing outside
//! the board's map; `SOLSTICE_LAN_STEPS` is the instructions run (20,000,000; the whole
//! chain to the card's base takes some 400,000,000).

use solstice_cpu_m68k::{Cpu, Stop};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;

use solstice_lan_iop::{Board, System};

/// Where the bench's system keeps the load it is pushing.
const LOAD_AT: u32 = 0x0010_0000;

/// What the bench's system and the bench share: the load in the system's storage, the messages
/// waiting to go to the card, and the loads the card asked for.
#[derive(Default)]
struct Shared {
    load: Vec<u8>,
    to_card: VecDeque<[u32; 4]>,
    asked: Vec<u32>,
}

/// A system that holds a directory of loads (files named by their eight-digit load ID) and
/// pushes the one the card asks for by name, a 512-byte page a message, the last one marked.
struct Loads {
    dir: Option<PathBuf>,
    shared: Rc<RefCell<Shared>>,
}

impl Loads {
    /// Put load `lid` into the system's storage and queue its pages; `false` if it is not held.
    fn push(&mut self, lid: u32) -> bool {
        let name = format!("{lid:08x}");
        let Some(file) = self.dir.as_ref().and_then(|d| std::fs::read_dir(d).ok()).and_then(|mut entries| entries.find_map(|e| e.ok().filter(|e| e.file_name().to_string_lossy().starts_with(&name)))) else {
            return false;
        };
        let load = std::fs::read(file.path()).expect("the load");
        let pages = (load.len() as u32 + 511) / 512;
        let mut shared = self.shared.borrow_mut();
        shared.load = load;
        shared.to_card.extend((0..pages).map(|n| [0x0000_00CF, if n + 1 == pages { 0x0000_8003 } else { 0x0000_0003 }, 1 << 16 | n, LOAD_AT + 512 * n]));
        true
    }
}

impl System for Loads {
    fn message(&mut self, m: [u32; 4]) -> (u8, [u32; 2]) {
        // Port CF, function 70: the card asks for a load by name.
        if m[0] & 0xFF == 0xCF && m[1] & 0xFF == 0x70 {
            self.shared.borrow_mut().asked.push(m[2]);
            let held = self.push(m[2]);
            println!("  the card asks for load {:08x} ({:08x} {:08x} {:08x} {:08x}): {}", m[2], m[0], m[1], m[2], m[3], if held { "pushed" } else { "NOT held" });
        }
        (0, [0, 0])
    }
    fn fetch(&mut self, addr: u32, into: &mut [u8]) -> bool {
        let shared = self.shared.borrow();
        for (k, b) in into.iter_mut().enumerate() {
            *b = (addr as usize + k).checked_sub(LOAD_AT as usize).and_then(|at| shared.load.get(at)).copied().unwrap_or(0);
        }
        true
    }
    fn store(&mut self, _: u32, _: &[u8]) -> bool {
        true
    }
}

#[test]
fn the_rom_starts_on_the_board() {
    let Ok(path) = std::env::var("SOLSTICE_LAN_ROM") else {
        eprintln!("SOLSTICE_LAN_ROM is not set: nothing run");
        return;
    };
    let mut board = Board::new(&std::fs::read(&path).expect("the ROM image")).expect("a ROM image");
    println!("card type {:04x}", board.card_type());
    let mut cpu = Cpu::new();
    cpu.reset(&mut board.attach(&mut solstice_lan_iop::Absent)).expect("the reset vectors, from the ROM");
    let limit: u64 = std::env::var("SOLSTICE_LAN_STEPS").ok().and_then(|s| s.parse().ok()).unwrap_or(20_000_000);
    // The IPL exchange as the system makes it: a message wrap, the load's name asked, the load
    // started; and then, since the card answers that it has no load source, the load it named
    // pushed, and every load it asks for after that.
    let shared = Rc::new(RefCell::new(Shared::default()));
    let dir = std::env::var("SOLSTICE_LAN_LOADS").ok().map(PathBuf::from);
    let mut system = Loads { dir: dir.clone(), shared: shared.clone() };
    shared.borrow_mut().to_card.extend([[0x0000_00CF, 0x0000_0000, 0x1122_3344, 0x5566_7788], [0x0000_00CF, 0x0000_0002, 0, 0], [0x0000_00CF, 0x0000_0020, 0, 0]]);
    let mut first_pushed = dir.is_none();
    let mut not_held = Vec::new();
    let (mut settled, mut enabled) = (0u64, false);
    let why = loop {
        if cpu.count >= limit {
            break format!("the limit of {limit} instructions");
        }
        if cpu.stopped {
            break "STOP: waiting for an interrupt".into();
        }
        let mut result = cpu.step(&mut board.attach(&mut system));
        board.tick(&mut system);
        // The load the card named in its answer to the name asked: pushed once it has answered
        // the start with a status that says it has no load source.
        if !first_pushed {
            if let Some(named) = board.sent.iter().find(|m| m[1] & 0xFF == 0x82).map(|m| m[2]) {
                if board.sent.iter().any(|m| m[1] & 0xFF == 0xA0 && m[1] >> 8 & 0xFF != 0) {
                    first_pushed = true;
                    if !(Loads { dir: dir.clone(), shared: shared.clone() }).push(named) {
                        not_held.push(named);
                    }
                }
            }
        }
        // The system enables the card before its first message, as its bus walk does; then,
        // with the adapter's interrupt open and nothing pending, its next message (a message
        // waits until the card's code has laid out the ring it lands in).
        if !enabled && board.sent.len() == 1 {
            enabled = true;
            board.enable();
        }
        if !board.level3 && cpu.mask() < 3 && cpu.count > settled {
            let next = shared.borrow().to_card.front().copied();
            if next.is_some_and(|m| board.deliver(m)) {
                shared.borrow_mut().to_card.pop_front();
                settled = cpu.count + 100_000;
            }
        }
        if let (true, Some(addr)) = (result.is_ok(), board.bus_error_due.take()) {
            result = cpu.bus_error(&mut board.attach(&mut system), addr, false);
        }
        if result.is_ok() && board.level6.is_some() && cpu.mask() < 6 && !board.lan_held() {
            result = cpu.interrupt(&mut board.attach(&mut system), 6).map(|_| ());
        }
        if result.is_ok() && board.level3 {
            result = cpu.interrupt(&mut board.attach(&mut system), 3).map(|_| ());
        }
        if result.is_ok() && board.level1 {
            result = cpu.interrupt(&mut board.attach(&mut system), 1).map(|_| ());
        }
        if let Err(Stop::Halted { pc, addr }) = result {
            break format!("halted: a double fault at {pc:#x}, address {addr:#x}");
        }
        if cpu.pc < 0x400 {
            break "the program counter is in the vector table: lost".into();
        }
    };
    let asked = shared.borrow().asked.clone();
    println!("stopped after {} instructions at {:#x}: {why}", cpu.count, cpu.pc);
    println!("  {} messages sent by the card, {} transfers by its mover", board.sent.len(), board.moved.len());
    println!("  loads asked for: {asked:08x?}");
    println!("  the controller: {} port commands, {} commands run, station {:02x?}", board.chip.ports.len(), board.chip.commands.len(), board.chip.station);
    println!("  test numbers written: {:02x?}", board.tests);
    println!("  {} device addresses touched; accesses outside the map: {:x?}", board.seen.len(), board.refused);
    assert!(!why.starts_with("halted") && !why.contains("lost"), "{why}");
    assert!(!board.sent.is_empty(), "the ROM sent no message in {limit} instructions");
    if dir.is_some() {
        not_held.extend(asked.iter().filter(|lid| !(Loads { dir: dir.clone(), shared: Rc::new(RefCell::new(Shared::default())) }).push(**lid)));
        assert!(not_held.is_empty(), "loads the card asked for that the directory does not hold: {not_held:08x?}");
        assert!(board.refused.is_empty(), "accesses outside the board's map: {:x?}", board.refused);
    }
}
