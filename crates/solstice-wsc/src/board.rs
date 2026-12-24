//! The board: RAM, the bus mailbox, the line device, the interrupt sources, the ROM services
//! (the crate documentation), around the controller's processor.

use solstice_cpu_x86::cpu::{Bus, Cpu, Intercept, Stop};

use crate::line::{self, Port, PrinterPort};

/// The line device's interrupt (the controller's code installs 7000:EFFE).
pub const LINE_VECTOR: u8 = 0x35;
/// The bus mailbox's interrupt.  The controller's code does not install it; the ROM does, and its number is not
/// known: this board chooses 0x36 and points it at 5000:6000.
pub const BUS_VECTOR: u8 = 0x36;
/// The timer's interrupt (the controller's code installs 7000:BB60).
pub const TIMER_VECTOR: u8 = 0x37;

const MAILBOX: usize = 0xF0000;
const LINE: usize = 0xF1000;
const DMA: usize = 0xF2000;
const ROM: usize = 0xF8000;

/// A DMA transfer between the card's RAM and the system's main storage (inferred from the
/// controller's code and measured in a run): the system side F0080-F0083 (a real address,
/// big-endian), the card side (F2004 low nibble << 16) | F2000, the length F2002, the direction
/// F2005 bit 0 (1 = to the system); the code starts it by writing the word F0084 = 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dma {
    pub system: u32,
    pub local: u32,
    pub len: u16,
    pub to_system: bool,
}

/// Something the board did that its owner should know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The controller sent a message to the system: the class (the bus port code), the unit, 12 bytes.
    Sent { class: u8, unit: u8, data: [u8; 12] },
    /// The line device ran a chain.
    Line(Vec<line::Done>),
    /// Anything else worth a trace line.
    Note(String),
}

struct Board {
    ram: Vec<u8>,
    ports: Vec<Port>,
    printers: Vec<PrinterPort>,
    /// Interrupts waiting, by vector.
    pending: Vec<u8>,
    /// Status-word bits (high byte) that are not slot flags: 0x08 send done, 0x10 DMA done.
    done: u8,
    /// The inbound slot (1-3) the next message goes to.  The controller takes the slots in turn, from
    /// the one its index DS:054A names (stepped (n mod 3) + 1 after each); it never sets the index
    /// itself: it is the ROM's, left from the IPL exchange the ROM ran in the same mailbox.  This
    /// board hands over slot 1 ([`Wsc::start`] writes it there).
    next_slot: usize,
    /// The words the ROM's EE00 service reads (the card's identity store; empty: zeros).
    vpd: Vec<u16>,
    /// A transfer the DMA mover was started on, for the owner to carry out.
    dma: Option<Dma>,
    /// The line device's polling: the ring blocks with a poll response not yet told (one at a
    /// time, at F100C).
    ring_news: std::collections::VecDeque<u16>,
    /// The device was given its ring (command 03) and is not frozen (05 .. 06).
    ring_running: bool,
    events: Vec<Event>,
    stop: Option<String>,
}

impl Board {
    fn raise(&mut self, v: u8) {
        if !self.pending.contains(&v) {
            self.pending.push(v);
        }
    }

    /// The next ring block with news, if the device is not still telling one: F100C, status
    /// bit 0x08, the line interrupt.
    ///
    /// A frozen device tells nothing.  The controller's code freezes it (command 05), waits for
    /// "done", tests and clears a poll block's result bits and thaws it (06), all with interrupts
    /// on (7000:FEC1); when the bits were set its callers free the element the poll was to
    /// report on (7000:B4FA).  News raised inside that section reaches the line handler, which
    /// posts that element, and the caller then frees an element that is on a queue.
    fn tell_news(&mut self) {
        if !self.ring_running || self.ram[LINE] & 0x08 != 0 {
            return;
        }
        if let Some(p) = self.ring_news.pop_front() {
            self.ram[LINE + 0x0C..LINE + 0x0E].copy_from_slice(&p.to_be_bytes());
            self.ram[LINE] |= 0x08;
            self.raise(crate::LINE_VECTOR);
        }
    }

    fn slot_full(&self, n: usize) -> bool {
        let a = MAILBOX + 0xEE + 2 * n;
        self.ram[a] != 0 || self.ram[a + 1] != 0
    }
}

impl Bus for Board {
    fn read8(&mut self, a: u32) -> u8 {
        let a = a as usize & 0xFFFFF;
        match a {
            // the status word: low byte as stored, high byte the full slots and the done bits
            x if x == MAILBOX + 0xFF => {
                let slots = (1..=3).filter(|&n| self.slot_full(n)).fold(0u8, |acc, n| acc | 1 << (n - 1));
                let v = slots | self.done;
                self.done = 0;
                v
            }
            _ => self.ram[a],
        }
    }

    fn fetch16(&mut self, cs: u16, ip: u16) -> [u8; 16] {
        // storage as stored: every byte below the end of the address space, IP not wrapping,
        // and not the status word, whose read is not what is stored
        let a = Cpu::linear(cs, ip) as usize & 0xFFFFF;
        let status = MAILBOX + 0xFF;
        if ip <= 0xFFF0 && a + 16 <= self.ram.len() && !(a..a + 16).contains(&status) {
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&self.ram[a..a + 16]);
            return bytes;
        }
        let mut bytes = [0u8; 16];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = self.read8(Cpu::linear(cs, ip.wrapping_add(i as u16)));
        }
        bytes
    }

    fn write8(&mut self, a: u32, v: u8) {
        let a = a as usize & 0xFFFFF;
        if a >= ROM {
            return;
        }
        match a {
            x if x == MAILBOX + 0xFC => {
                // a send: the outbound message as the controller left it
                let r = &self.ram;
                let mut data = [0u8; 12];
                data.copy_from_slice(&r[MAILBOX + 4..MAILBOX + 16]);
                self.events.push(Event::Sent { class: r[MAILBOX + 2], unit: r[MAILBOX + 3], data });
                self.ram[a] = 0;
                self.done |= 0x08;
                // the send's completion interrupts at once once a slot flag stands (the code clears the
                // previous slot's flag, so one stands from the first message on): the handler
                // abends on an interrupt with no slot flag, so before that it waits for the next
                // inbound message
                if (1..=3).any(|n| self.slot_full(n)) {
                    self.ram[MAILBOX + 0xFE] |= 0x20;
                    self.raise(crate::BUS_VECTOR);
                }
                return;
            }
            x if x == LINE => {
                // the status byte: a bit written back acknowledges it
                self.ram[a] &= !v;
                self.tell_news();
                return;
            }
            x if x == LINE + 2 => {
                self.ram[a] = v;
                if v == 0x01 {
                    let head = u16::from_be_bytes([self.ram[LINE + 4], self.ram[LINE + 5]]);
                    let done = line::run(&mut self.ram, head, &mut self.ports, &mut self.printers);
                    self.events.push(Event::Line(done));
                    self.ram[LINE] |= 0x20;
                    self.raise(crate::LINE_VECTOR);
                } else {
                    // any other command (03 at the cold start with +6..+B, 05 before a port is
                    // set up again): the code waits for F100E bit 0x80, done; it is done at once
                    let regs: Vec<String> = self.ram[LINE..LINE + 0x10].iter().map(|b| format!("{b:02x}")).collect();
                    self.events.push(Event::Note(format!("line device control {v:02x}, registers {}", regs.join(" "))));
                    match v {
                        0x03 | 0x06 => self.ring_running = true,
                        0x05 => self.ring_running = false,
                        _ => {}
                    }
                    if v == 0x06 {
                        // thawed: what completed before the freeze and was not told yet
                        self.tell_news();
                    }
                    self.ram[LINE + 0x0E] |= 0x80;
                }
                return;
            }
            x if x == MAILBOX + 0x85 => {
                // the second byte of the controller's word write to F0084 = 0: the DMA mover's start
                let r = &self.ram;
                let system = u32::from_be_bytes([r[MAILBOX + 0x80], r[MAILBOX + 0x81], r[MAILBOX + 0x82], r[MAILBOX + 0x83]]);
                let local = (u32::from(r[DMA + 4] & 0x0F) << 16) | u32::from(u16::from_le_bytes([r[DMA], r[DMA + 1]]));
                let len = u16::from_le_bytes([r[DMA + 2], r[DMA + 3]]);
                let to_system = r[DMA + 5] & 0x01 != 0;
                self.dma = Some(Dma { system, local, len, to_system });
                self.ram[a] = v;
                return;
            }
            _ => {}
        }
        self.ram[a] = v;
    }

    fn intercept(&mut self, cpu: &mut Cpu) -> Intercept {
        if let Some(why) = self.stop.take() {
            return Intercept::Stop(why);
        }
        if cpu.s[1] != 0xF000 || cpu.ip < 0x8000 {
            return Intercept::Run;
        }
        let ss = cpu.s[2];
        let arg = |b: &mut Board, cpu: &Cpu, n: u16| b.read16(Cpu::linear(ss, cpu.r[4].wrapping_add(4 + 2 * n)));
        match cpu.ip {
            0xFF00 => {
                // the cold start returned to the ROM, which enters the main entry
                cpu.s[1] = 0x7000;
                cpu.ip = 0xE000;
                Intercept::Done
            }
            0xF274 => {
                // the count is a byte: the code sets CL alone before pushing CX (`mov cl,02;
                // push cx`, CH holding what it held), and a word count overruns the caller's frame
                let (dst_off, dst_seg, src_off, src_seg, count) =
                    (arg(self, cpu, 0), arg(self, cpu, 1), arg(self, cpu, 2), arg(self, cpu, 3), arg(self, cpu, 4) & 0xFF);
                for i in 0..count {
                    let v = self.read8(Cpu::linear(src_seg, src_off.wrapping_add(i)));
                    self.write8(Cpu::linear(dst_seg, dst_off.wrapping_add(i)), v);
                }
                self.events.push(Event::Note(format!("ROM F274: copy {count:#x} bytes {src_seg:04x}:{src_off:04x} -> {dst_seg:04x}:{dst_off:04x}")));
                retf(self, cpu, 10);
                Intercept::Done
            }
            0xEE00 => {
                // word n of the card's identity store (VPD): the words the owner set, else 0
                let n = arg(self, cpu, 0);
                cpu.r[0] = self.vpd.get(usize::from(n)).copied().unwrap_or(0);
                self.events.push(Event::Note(format!("ROM EE00: VPD word {n:#x} -> {:04x}", cpu.r[0])));
                retf(self, cpu, 2);
                Intercept::Done
            }
            ip => {
                let ds = cpu.s[3];
                let code: Vec<String> = (0..6).map(|i| format!("{:02x}", self.read8(Cpu::linear(ds, 0x140 + i)))).collect();
                Intercept::Stop(format!("the controller entered the board ROM at F000:{ip:04X} (an abend or fatal exit; DS:0140 {})", code.join(" ")))
            }
        }
    }
}

fn retf(b: &mut Board, cpu: &mut Cpu, n: u16) {
    cpu.ip = cpu.pop(b);
    cpu.s[1] = cpu.pop(b);
    cpu.r[4] = cpu.r[4].wrapping_add(n);
}

/// A workstation controller board with its stations.
pub struct Wsc {
    pub cpu: Cpu,
    board: Board,
    /// The last control transfers (from, to), linear, newest last: what led to a stop.
    pub trail: std::collections::VecDeque<(u32, u32)>,
}

/// The bytes of the controller's load: 480 pages of 512, at 44000.
pub const LOAD_BASE: usize = 0x44000;
pub const LOAD_PAGES: usize = 480;

impl Wsc {
    pub fn new(ports: Vec<Port>) -> Wsc {
        Wsc { cpu: Cpu::new(), trail: std::collections::VecDeque::new(), board: Board { ram: vec![0; 0x100000], ports, printers: Vec::new(), pending: Vec::new(), done: 0, next_slot: 1, vpd: Vec::new(), dma: None, ring_news: Default::default(), ring_running: false, events: Vec::new(), stop: None } }
    }

    /// Page `n` of the load (an LFS page, 512 bytes).  Only pages 0..[`LOAD_PAGES`] are the
    /// load: a page past them would land on the mailbox, the registers and the ROM, so it is
    /// refused (false) and nothing is written.
    pub fn load_page(&mut self, n: usize, page: &[u8]) -> bool {
        if n >= LOAD_PAGES {
            return false;
        }
        let at = LOAD_BASE + n * 512;
        let len = page.len().min(512);
        self.board.ram[at..at + len].copy_from_slice(&page[..len]);
        true
    }

    /// The whole load at once.
    pub fn load(&mut self, image: &[u8]) {
        for (n, page) in image.chunks(512).enumerate().take(LOAD_PAGES) {
            self.load_page(n, page);
        }
    }

    /// Start the load as the ROM does: the bus vector set, the cold start far-called (its
    /// return enters the main entry).  SS:SP 1000:0000: the controller code takes SS to be
    /// segment 1000. Its cold start writes the initial IDs of its text-support tables through SS,
    /// and its structured-field handlers read the same tables through a far pointer to 1000:06C0;
    /// on any other segment the tables keep ID 0, so a host table that also has ID 0 is taken as
    /// already loaded and dropped. SP 0000 is still chosen (the ROM's value is not known).
    pub fn start(&mut self) {
        let v = usize::from(BUS_VECTOR) * 4;
        self.board.ram[v..v + 4].copy_from_slice(&[0x00, 0x60, 0x00, 0x50]);
        // the ROM's hand-over: the inbound slot the controller takes next (the board's
        // `next_slot`), and the one before it, whose full flag the code clears when it takes the
        // next (DS:054B: it clears the previous slot's flag, not the one it takes)
        let n = self.board.next_slot;
        self.board.ram[0x54A] = n as u8;
        self.board.ram[0x54B] = ((n + 1) % 3 + 1) as u8;
        self.cpu = Cpu::new();
        self.cpu.s = [0, 0xF000, 0x1000, 0];
        self.cpu.push(&mut self.board, 0xF000);
        self.cpu.push(&mut self.board, 0xFF00);
        self.cpu.s[1] = 0x7000;
        self.cpu.ip = 0xD800;
    }

    /// A message from the system into a free inbound slot: its class (port code), unit, and 12
    /// data bytes.  False when all three slots are full.
    pub fn deliver(&mut self, class: u8, unit: u8, data: &[u8; 12]) -> bool {
        let n = self.board.next_slot;
        if self.board.slot_full(n) {
            return false;
        }
        self.board.next_slot = n % 3 + 1;
        let at = MAILBOX + 0x10 * n;
        let r = &mut self.board.ram;
        r[at..at + 4].copy_from_slice(&[0, unit, 0, class]);
        r[at + 4..at + 16].copy_from_slice(data);
        r[MAILBOX + 0xEE + 2 * n] = 0xFF;
        r[MAILBOX + 0xEF + 2 * n] = 0xFF;
        // the low status byte: the bus handler takes 0x20 as an ordinary event (0x80 is fatal,
        // 0x40 latches F00FA, none of the three ends in an abend); chosen, not decoded further
        r[MAILBOX + 0xFE] |= 0x20;
        self.board.raise(BUS_VECTOR);
        true
    }

    /// One timer tick of the code's.
    pub fn tick(&mut self) {
        self.board.raise(TIMER_VECTOR);
    }

    /// One pass of the line device, at its own pace (the board's hardware, not the code's
    /// timer): running, it polls the ring blocks the code has armed.
    pub fn line(&mut self) {
        let b = &mut self.board;
        if b.ring_running {
            let head = u16::from_be_bytes([b.ram[LINE + 6], b.ram[LINE + 7]]);
            let found = line::poll_armed(&mut b.ram, head, &mut b.ports, &mut b.printers, &mut b.ring_news);
            if !found.is_empty() {
                b.events.push(Event::Line(found));
            }
            b.tell_news();
        }
    }

    /// Run up to `n` instructions; an interrupt waiting is taken when the controller allows it.
    pub fn run(&mut self, n: u64) -> Result<(), Stop> {
        let end = self.cpu.count + n;
        while self.cpu.count < end {
            if let Some(&v) = self.board.pending.first() {
                if self.cpu.external(&mut self.board, v)? {
                    self.board.pending.remove(0);
                }
            }
            let before = self.cpu.count;
            let pc = self.cpu.pc();
            self.cpu.step(&mut self.board)?;
            let to = self.cpu.pc();
            if to.wrapping_sub(pc) > 6 {
                if self.trail.len() == 48 {
                    self.trail.pop_front();
                }
                self.trail.push_back((pc, to));
            }
            if self.cpu.halted && self.board.pending.is_empty() {
                break;
            }
            if self.cpu.count == before && !self.cpu.halted {
                // a ROM service stood in for an instruction: count it as one
                self.cpu.count += 1;
            }
        }
        Ok(())
    }

    /// The DMA transfer the controller started, if any: the owner carries it out ([`Wsc::local`],
    /// [`Wsc::local_mut`]) and reports it done ([`Wsc::dma_done`]).
    pub fn take_dma(&mut self) -> Option<Dma> {
        self.board.dma.take()
    }

    /// The card's RAM a transfer reads.
    pub fn local(&self, d: &Dma) -> &[u8] {
        let (a, end) = Self::span(d);
        &self.board.ram[a..end]
    }

    /// A transfer's span of the card's RAM, both ends below F0000 (the registers and the ROM are
    /// not RAM): a transfer that starts at or above it, or runs into it, moves only what lies
    /// below -- nothing for one that starts there.
    fn span(d: &Dma) -> (usize, usize) {
        let end = (d.local as usize + usize::from(d.len)).min(0xF0000);
        ((d.local as usize).min(end), end)
    }

    /// The card's RAM a transfer writes.
    pub fn local_mut(&mut self, d: &Dma) -> &mut [u8] {
        let (a, end) = Self::span(d);
        &mut self.board.ram[a..end]
    }

    /// The transfer is done (`status` 0, or an error): the card-side counter has moved on by the
    /// length (the code checks it), F0085 holds the status, and the bus interrupt says DMA done.
    pub fn dma_done(&mut self, d: &Dma, status: u8) {
        let r = &mut self.board.ram;
        let end = u16::from_le_bytes([r[DMA], r[DMA + 1]]).wrapping_add(d.len);
        r[DMA..DMA + 2].copy_from_slice(&end.to_le_bytes());
        r[MAILBOX + 0x84] = 0;
        r[MAILBOX + 0x85] = status & 0x7F;
        self.board.done |= 0x10;
        self.board.ram[MAILBOX + 0xFE] |= 0x20;
        self.board.raise(BUS_VECTOR);
    }

    /// What happened since the last call.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.board.events)
    }

    pub fn ports(&mut self) -> &mut Vec<Port> {
        &mut self.board.ports
    }

    /// The printers on the board's cable (none until one is pushed here).
    pub fn printers(&mut self) -> &mut Vec<PrinterPort> {
        &mut self.board.printers
    }

    /// Write the board's store (F7000-F7FFF, the ROM's to fill: the card's identity the controller reports),
    /// `offset` from F7000.
    pub fn set_store(&mut self, offset: usize, bytes: &[u8]) {
        let at = 0xF7000 + offset;
        self.board.ram[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// The words of the card's identity store the ROM's EE00 service reads.
    pub fn set_vpd(&mut self, words: Vec<u16>) {
        self.board.vpd = words;
    }

    /// Bytes of the board ROM's image the controller reads as data (its code is never run):
    /// `offset` from F8000.  The controller reports the word at F000:FFFA (offset 0x7FFA), the ROM's identification, in
    /// hex.
    pub fn set_rom(&mut self, offset: usize, bytes: &[u8]) {
        let at = ROM + offset;
        self.board.ram[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// Board memory, for inspection.
    pub fn ram(&self) -> &[u8] {
        &self.board.ram
    }
}

#[cfg(test)]
#[path = "board_tests.rs"]
mod tests;
