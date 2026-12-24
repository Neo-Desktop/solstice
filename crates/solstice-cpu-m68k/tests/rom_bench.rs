//! A bench for a card's own boot ROM: `SOLSTICE_M68K_ROM=<image> cargo test -p solstice-cpu-m68k
//! --test rom_bench -- --nocapture`.  The image is the user's (64 KB, alone or behind the
//! 0x40-byte header a load carries on the media); without the variable the test passes without
//! running.
//!
//! The ROM runs from reset against storage and a card of latches: every device register reads
//! back what was last written to it.  The report is what a card model starts from: the
//! registers the cold start touches, in order, and where it stops going forward.

use std::collections::BTreeMap;

use solstice_cpu_m68k::{Bus, BusError, Cpu, Size, Stop, Text};

const RAM: u32 = 0x70_0000;
const ROM: u32 = 0xC0_0000;
const ROM_LEN: u32 = 0x1_0000;
/// The card's devices: latches here.
const DEVICES: std::ops::Range<u32> = 0xD0_0000..0xDE_0000;

struct Touch {
    order: usize,
    pc: u32,
    write: bool,
    size: Size,
    value: u32,
    reads: u64,
    writes: u64,
}

struct Card {
    ram: Vec<u8>,
    rom: Vec<u8>,
    latch: BTreeMap<u32, u8>,
    touched: BTreeMap<u32, Touch>,
    /// The instruction running, and the count at the last new thing a device saw.
    pc: u32,
    count: u64,
    news: u64,
    refused: Vec<(u32, u32, bool)>,
}

impl Card {
    fn note(&mut self, addr: u32, write: bool, size: Size, value: u32) {
        let order = self.touched.len();
        let (pc, count) = (self.pc, self.count);
        let mut new = write;
        let t = self.touched.entry(addr).or_insert_with(|| {
            new = true;
            Touch {
                order,
                pc,
                write,
                size,
                value,
                reads: 0,
                writes: 0,
            }
        });
        if write {
            t.writes += 1;
        } else {
            t.reads += 1;
        }
        if new {
            self.news = count;
        }
    }
}

impl Bus for Card {
    fn read(&mut self, addr: u32, size: Size) -> Result<u32, BusError> {
        let n = size.bytes();
        let bytes = |m: &[u8], at: u32| {
            m[at as usize..(at + n) as usize]
                .iter()
                .fold(0, |v, &b| v << 8 | u32::from(b))
        };
        if addr + n <= RAM {
            Ok(bytes(&self.ram, addr))
        } else if (ROM..ROM + ROM_LEN).contains(&addr) && addr + n <= ROM + ROM_LEN {
            Ok(bytes(&self.rom, addr - ROM))
        } else if DEVICES.contains(&addr) {
            let v = (0..n).fold(0, |v, k| {
                v << 8 | u32::from(self.latch.get(&(addr + k)).copied().unwrap_or(0))
            });
            self.note(addr, false, size, v);
            Ok(v)
        } else {
            self.refused.push((self.pc, addr, false));
            Err(BusError)
        }
    }
    fn write(&mut self, addr: u32, size: Size, value: u32) -> Result<(), BusError> {
        let n = size.bytes();
        if addr + n <= RAM {
            self.ram[addr as usize..(addr + n) as usize]
                .copy_from_slice(&value.to_be_bytes()[(4 - n) as usize..]);
            Ok(())
        } else if DEVICES.contains(&addr) {
            for k in 0..n {
                self.latch
                    .insert(addr + k, (value >> (8 * (n - 1 - k))) as u8);
            }
            self.note(addr, true, size, value);
            Ok(())
        } else {
            self.refused.push((self.pc, addr, true));
            Err(BusError)
        }
    }
}

#[test]
fn the_roms_cold_start() {
    let Ok(path) = std::env::var("SOLSTICE_M68K_ROM") else {
        eprintln!("SOLSTICE_M68K_ROM is not set: nothing run");
        return;
    };
    let file = std::fs::read(&path).expect("the ROM image");
    let rom = match file.len() as u32 {
        ROM_LEN => file,
        n if n == ROM_LEN + 0x40 => file[0x40..].to_vec(),
        n => panic!("{path}: {n:#x} bytes, not a 64 KB image"),
    };
    let limit: u64 = std::env::var("SOLSTICE_M68K_STEPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(50_000_000);
    let mut card = Card {
        ram: vec![0; RAM as usize],
        rom,
        latch: BTreeMap::new(),
        touched: BTreeMap::new(),
        pc: 0,
        count: 0,
        news: 0,
        refused: Vec::new(),
    };
    // At reset the ROM answers at 0: its first two long words are the stack pointer and the entry.
    let vectors: Vec<u8> = card.rom[..8].to_vec();
    card.ram[..8].copy_from_slice(&vectors);
    let mut cpu = Cpu::new();
    cpu.reset(&mut card).expect("the reset vectors");
    println!("reset: stack {:#x}, entry {:#x}", cpu.a[7], cpu.pc);

    let mut window = (u32::MAX, 0u32);
    // The last places the program counter did not simply move on from: the way here.
    let mut trail: std::collections::VecDeque<(u32, u32)> = std::collections::VecDeque::new();
    let why = loop {
        if cpu.count >= limit {
            break format!("the limit of {limit} instructions");
        }
        if cpu.stopped {
            break "STOP: waiting for an interrupt".to_string();
        }
        if cpu.pc < 0x100 {
            break "the program counter is in the vector table: lost".to_string();
        }
        // Two million instructions with nothing new at any device: a wait.
        if cpu.count - card.news > 2_000_000 {
            break format!(
                "no new device access since instruction {}: a wait in {:#x}..={:#x}",
                card.news, window.0, window.1
            );
        }
        if cpu.count - card.news > 1_900_000 {
            window = (window.0.min(cpu.pc), window.1.max(cpu.pc));
        }
        card.pc = cpu.pc;
        card.count = cpu.count;
        let (from, len) = (cpu.pc, cpu.fetch(&mut card).len);
        let result = cpu.step(&mut card);
        if cpu.pc != from.wrapping_add(len) {
            if trail.len() == 24 {
                trail.pop_front();
            }
            trail.push_back((from, cpu.pc));
        }
        if let Err(Stop::Halted { pc, addr }) = result {
            break format!("halted: a double fault at {pc:#x}, address {addr:#x}");
        }
    };

    println!(
        "stopped after {} instructions at {:#x}: {why}",
        cpu.count, cpu.pc
    );
    println!("  d {:08x?}", cpu.d);
    println!("  a {:08x?}  sr {:04x}", cpu.a, cpu.sr);
    println!(
        "  the last transfers: {}",
        trail
            .iter()
            .map(|(a, b)| format!("{a:x}>{b:x}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut pc = cpu.pc;
    for _ in 0..8 {
        let mut at = cpu.clone();
        at.pc = pc;
        let i = at.fetch(&mut card);
        println!("  {pc:06x}  {}", Text(&i));
        pc += i.len;
    }
    let mut order: Vec<(&u32, &Touch)> = card.touched.iter().collect();
    order.sort_by_key(|(_, t)| t.order);
    println!(
        "{} device registers, in the order first touched:",
        order.len()
    );
    for (addr, t) in order {
        let z = match t.size {
            Size::Byte => 'b',
            Size::Word => 'w',
            Size::Long => 'l',
        };
        println!(
            "  {addr:06x}.{z}  first {} {:#x} at {:06x}; {} reads, {} writes",
            if t.write { "write" } else { "read" },
            t.value,
            t.pc,
            t.reads,
            t.writes
        );
    }
    println!(
        "{} accesses outside storage, the ROM and the devices (bus errors):",
        card.refused.len()
    );
    for (pc, addr, write) in card.refused.iter().take(40) {
        println!(
            "  {addr:06x} {} at {pc:06x}",
            if *write { "write" } else { "read" }
        );
    }
}
