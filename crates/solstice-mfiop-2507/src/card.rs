//! The card with its processor, on the machine's time.
//!
//! The panel runs from the moment the card has power (its standby power: the system's power is
//! off).  The 68000 is held in reset until the panel turns the system's power on and is ready
//! for the card ([`Panel::ready_for_card`]); then it starts from the ROM's reset vectors.  The
//! host runs the card up to the machine's time ([`Card::run_to`]); between two such runs
//! nothing of the card moves.  [`Card::next_event`] is the earliest time a device of the card
//! does something of its own, for a host that skips idle time.

use crate::board::{Access, Board, RomError, Wired};
use crate::panel::Panel;
use crate::{System, Time};
use solstice_cpu_m68k::Cpu;

/// One 68000 instruction: a stand-in's choice of a million instructions a second.
pub const INSTRUCTION_NS: u64 = 1_000;
/// How far the card's time moves in one step while the 68000 is in reset or stopped (the panel
/// runs meanwhile, and a frame it sends is seen no later than this).
pub const IDLE_STEP_NS: u64 = 10_000;

/// Why the card cannot go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// An access nothing on the card answers.
    Unanswered(Access),
    /// The 68000 halted (a double bus fault).
    Halted(solstice_cpu_m68k::Stop),
    /// The panel's 8031 cannot go on.
    Panel(crate::panel::PanelStop),
    /// The 68000 executed `RESET` at this address: what the reset line does to the card's
    /// devices is not modelled (the card's programmed IPL does not use it).
    ResetLine(u32),
    /// The ROM's stand-in was asked for something it does not provide.
    RomStandIn(crate::rom_standin::NotProvided),
}

/// What one step did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stepped {
    /// The 68000 is held in reset: only the panel ran.
    InReset,
    /// The 68000 left reset at this step.
    LeftReset,
    Instruction,
    Interrupt(u8),
    /// The 68000 is stopped, waiting for an interrupt.
    Waiting,
}

pub struct Card {
    pub cpu: Cpu,
    pub board: Board,
    now: Time,
    powered: bool,
}

impl Card {
    /// The card's panel: on its firmware (8 KB), or the stand-in ([`crate::panel_standin`]).
    fn panel(firmware: Option<&[u8]>) -> Result<Panel, RomError> {
        firmware.map_or_else(|| Ok(Panel::stand_in()), |f| Panel::new(f).map_err(|e| RomError(e.0)))
    }

    /// A card with its ROM image (64 KB) and its panel (on the panel's firmware, or the
    /// stand-in when none is given), its power just on.
    pub fn new(rom: &[u8], panel_firmware: Option<&[u8]>) -> Result<Card, RomError> {
        let panel = Card::panel(panel_firmware)?;
        Ok(Card { cpu: Cpu::new(), board: Board::new(rom, panel)?, now: Time::ZERO, powered: false })
    }

    /// A card with the ROM's stand-in ([`crate::rom_standin`]) in the ROM's place.
    pub fn with_rom_stand_in(panel_firmware: Option<&[u8]>) -> Result<Card, RomError> {
        let panel = Card::panel(panel_firmware)?;
        Ok(Card { cpu: Cpu::new(), board: Board::with_rom_stand_in(panel), now: Time::ZERO, powered: false })
    }

    pub fn now(&self) -> Time {
        self.now
    }

    /// The 68000 has left reset.
    pub fn running(&self) -> bool {
        self.powered
    }

    /// The earliest time one of the card's devices does something of its own.  The panel
    /// runs all the time; while it holds the 68000 in reset or the 68000 waits, the card's
    /// time moves on in steps of [`IDLE_STEP_NS`].
    pub fn next_event(&self) -> Option<Time> {
        self.board.next_event()
    }

    /// Run the card up to `until`.
    pub fn run_to(&mut self, until: Time, system: &mut dyn System) -> Result<(), Stop> {
        while self.now < until {
            self.step(system)?;
        }
        Ok(())
    }

    /// A snapshot of the whole card in the tree's state format: the 68000, the board with every
    /// device, the panel with its 8031, the pending events.  A halted 68000 has none.
    pub fn save(&self) -> Result<Vec<u8>, solstice_formats::state::StateError> {
        if self.cpu.halted.is_some() {
            return Err(solstice_formats::state::StateError::new("the 68000 is halted"));
        }
        let mut w = solstice_formats::state::Writer::new();
        let c = &self.cpu;
        w.put(&((c.d, c.a, c.pc), (c.sr, c.other_sp, c.stopped, c.count)));
        w.put(&(self.now, self.powered));
        self.board.save(&mut w);
        Ok(w.into_bytes())
    }

    /// A panel that stayed on its standby power while the system's was off (its state as
    /// [`Panel::save`] wrote it), into this card just built: the card's end of the link is a
    /// new card's, and the card's time goes on from the panel's.
    pub fn resume_panel(&mut self, state: &[u8]) -> Result<(), solstice_formats::state::StateError> {
        self.board.settle();
        let mut r = solstice_formats::state::Reader::new(state, "the 2507's panel");
        self.board.panel.load(&mut r)?;
        r.finish()?;
        self.board.panel.fresh_link();
        self.now = self.board.panel.time();
        Ok(())
    }

    /// A snapshot [`Card::save`] made, into a card built with the same ROM image and panel
    /// firmware and the same SCSI targets on their stores.
    pub fn load(&mut self, snapshot: &[u8]) -> Result<(), solstice_formats::state::StateError> {
        let mut r = solstice_formats::state::Reader::new(snapshot, "the 2507 card");
        let c = &mut self.cpu;
        ((c.d, c.a, c.pc), (c.sr, c.other_sp, c.stopped, c.count)) = r.get()?;
        c.halted = None;
        (self.now, self.powered) = r.get()?;
        self.board.load(&mut r)?;
        r.finish()
    }

    /// One step: an instruction, an interrupt taken, or a stretch of idle time.
    pub fn step(&mut self, system: &mut dyn System) -> Result<Stepped, Stop> {
        self.board.settle();
        self.step_with(system, false)
    }

    /// [`Card::step`], leaving out the panel's run and the devices' advance while neither has
    /// anything due and the processor has touched no device since they last ran (the step does
    /// what [`Card::step`] does, without the work that changes nothing).  Between two of these
    /// steps, whoever changes the board, its devices or its panel calls [`Card::touched`] first.
    pub fn step_quietly(&mut self, system: &mut dyn System) -> Result<Stepped, Stop> {
        self.step_with(system, true)
    }

    /// Whatever is about to change the board between two [`Card::step_quietly`] (its devices,
    /// its panel, its storage from outside, the card's state) ends the quiet stretch first.
    pub fn touched(&mut self) {
        self.board.settle();
    }

    fn step_with(&mut self, system: &mut dyn System, quietly: bool) -> Result<Stepped, Stop> {
        let now = self.now;
        let level = match self.board.quiet.filter(|q| quietly && now < q.until) {
            Some(q) => {
                // the panel's run and the devices' advance would change nothing: the panel is
                // run up when a device is next touched
                self.board.now = now;
                self.board.panel_behind = true;
                q.level
            }
            None => {
                self.board.quiet = None;
                self.board.panel_behind = false;
                self.board.panel.run_to(now).map_err(Stop::Panel)?;
                self.board.advance(now, system);
                if !self.powered {
                    if !self.board.panel.ready_for_card() {
                        self.now = now.after(IDLE_STEP_NS);
                        return Ok(Stepped::InReset);
                    }
                    self.powered = true;
                    self.cpu.reset(&mut Wired { board: &mut self.board, system }).map_err(Stop::Halted)?;
                    return Ok(Stepped::LeftReset);
                }
                let level = self.board.level();
                if quietly {
                    self.board.quiet = self.board.quiet_until(now).map(|until| crate::board::Quiet { until, level });
                }
                level
            }
        };
        if level > 0 && self.cpu.interrupt(&mut Wired { board: &mut self.board, system }, level).map_err(Stop::Halted)? {
            self.now = now.after(INSTRUCTION_NS);
            return Ok(Stepped::Interrupt(level));
        }
        if self.cpu.stopped {
            let next = self.board.next_event().unwrap_or(Time::from_ns(u64::MAX)).max(now.after(1));
            self.now = next.min(now.after(IDLE_STEP_NS));
            return Ok(Stepped::Waiting);
        }
        self.board.pc = self.cpu.pc;
        if self.board.rom_stand_in() && (crate::board::ROM_BASE..crate::board::ROM_BASE + crate::board::ROM_LEN).contains(&self.cpu.pc) {
            self.board.settle();
            let landed = crate::rom_standin::land(&mut self.cpu, &mut self.board, system).map_err(Stop::RomStandIn)?;
            self.board.unanswered = None;
            self.cpu.count += u64::from(landed.instructions);
            self.now = now.after(u64::from(landed.instructions) * INSTRUCTION_NS);
            if landed.waiting {
                // as a ROM's polling loop: on to the device's next event
                let next = self.board.next_event().unwrap_or(Time::from_ns(u64::MAX)).max(self.now);
                self.now = next.min(self.now.after(IDLE_STEP_NS));
                return Ok(Stepped::Waiting);
            }
            return Ok(Stepped::Instruction);
        }
        self.cpu.step(&mut Wired { board: &mut self.board, system }).map_err(Stop::Halted)?;
        if let Some(a) = self.board.unanswered.take() {
            return Err(Stop::Unanswered(a));
        }
        if std::mem::take(&mut self.board.reset_line) {
            return Err(Stop::ResetLine(self.board.pc));
        }
        self.now = now.after(INSTRUCTION_NS);
        Ok(Stepped::Instruction)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailbox::SEND_NS;
    use crate::{Answer, Send};

    /// Panel firmware for the tests: system power on (latch output 6), the serial interrupt
    /// enabled (its handler only drops the flags), then nothing.
    fn panel() -> Vec<u8> {
        let mut rom = vec![0u8; crate::panel::ROM_LEN];
        rom[..8].copy_from_slice(&[0x75, 0x90, 0x16, 0x75, 0xA8, 0x90, 0x80, 0xFE]);
        rom[0x23..0x28].copy_from_slice(&[0xC2, 0x98, 0xC2, 0x99, 0x32]);
        rom
    }

    /// A ROM of `code` at 0x800100, with the reset vectors to it.
    fn rom(code: &[u16]) -> Vec<u8> {
        let mut rom = vec![0u8; 0x1_0000];
        rom[..8].copy_from_slice(&[0, 0, 0x10, 0, 0, 0x80, 0x01, 0]);
        for (k, w) in code.iter().enumerate() {
            rom[0x100 + 2 * k..0x102 + 2 * k].copy_from_slice(&w.to_be_bytes());
        }
        rom
    }

    #[derive(Default)]
    struct Recorder(Vec<Send>);

    impl System for Recorder {
        fn send(&mut self, s: Send) -> Answer {
            self.0.push(s);
            Answer::Completed { status: 0, reply: s.data }
        }
        fn fetch(&mut self, _: u32, _: &mut [u8]) -> bool {
            false
        }
        fn store(&mut self, _: u32, _: &[u8]) -> bool {
            false
        }
    }

    #[test]
    fn the_68000_leaves_reset_when_the_panel_has_power_on_and_a_send_is_answered() {
        // move.w #00CF,(4082C2).l; move.w #0071,(4082C6).l; move.b #1,(40840D).l
        // loop: move.w (40841E).l,d0; btst #2,d0; beq.s loop; stop #2700
        let code = [0x33FC, 0x00CF, 0x0040, 0x82C2, 0x33FC, 0x0071, 0x0040, 0x82C6, 0x13FC, 0x0001, 0x0040, 0x840D, 0x3039, 0x0040, 0x841E, 0x0800, 0x0002, 0x67F4, 0x4E72, 0x2700];
        let mut card = Card::new(&rom(&code), Some(&panel())).unwrap();
        let mut sys = Recorder::default();
        let mut started = None;
        while !card.cpu.stopped {
            if card.step(&mut sys).unwrap() == Stepped::LeftReset {
                started = Some(card.now());
            }
            assert!(card.now() < Time::from_ns(10_000_000));
        }
        let started = started.unwrap();
        assert_eq!(sys.0, vec![Send { start: 1, unit: 0, port: 0xCF, function: 0x71, data: [0, 0] }]);
        assert!(card.now().since(started) >= SEND_NS, "the answer took its time");
    }

    #[test]
    fn the_reset_instruction_is_a_named_stop() {
        // nop; reset
        let mut card = Card::new(&rom(&[0x4E71, 0x4E70]), Some(&panel())).unwrap();
        let mut sys = Recorder::default();
        let stop = loop {
            match card.step(&mut sys) {
                Ok(_) => assert!(card.now() < Time::from_ns(100_000_000)),
                Err(s) => break s,
            }
        };
        assert_eq!(stop, Stop::ResetLine(0x80_0102));
    }

    #[test]
    fn a_snapshot_loaded_into_a_fresh_card_runs_on_as_the_card_did() {
        // loop: addq.l #1,d1; move.l d1,(1000).l; move.w #00CF,(4082C2).l; move.b #1,(40840D).l
        // wait: move.w (40841E).l,d0; btst #2,d0; beq.s wait; move.w #4,(40841E).l; bra.s loop
        let code = [0x5281, 0x23C1, 0x0000, 0x1000, 0x33FC, 0x00CF, 0x0040, 0x82C2, 0x13FC, 0x0001, 0x0040, 0x840D, 0x3039, 0x0040, 0x841E, 0x0800, 0x0002, 0x67F4, 0x33FC, 0x0004, 0x0040, 0x841E, 0x60D2];
        let (rom, panel) = (rom(&code), panel());
        let mut card = Card::new(&rom, Some(&panel)).unwrap();
        card.board.dev406.set_time(crate::dev406::ClockTime { hour: 9, ..Default::default() }, Time::ZERO);
        let mut sys = Recorder::default();
        while !card.running() || card.cpu.d[1] < 3 {
            card.step(&mut sys).unwrap();
            assert!(card.now() < Time::from_ns(100_000_000));
        }
        // in the middle of a send's wait: an answer pending
        while card.board.mailbox.next_event().is_none() {
            card.step(&mut sys).unwrap();
        }
        let snapshot = card.save().unwrap();
        let before = sys.0.len();
        let mut other = Card::new(&rom, Some(&panel)).unwrap();
        other.load(&snapshot).unwrap();
        assert_eq!(other.save().unwrap(), snapshot, "loaded as saved");
        let mut sys2 = Recorder::default();
        for _ in 0..20_000 {
            card.step(&mut sys).unwrap();
            other.step(&mut sys2).unwrap();
        }
        assert_eq!((other.now(), other.cpu.pc, other.cpu.d[1]), (card.now(), card.cpu.pc, card.cpu.d[1]));
        assert!(card.cpu.d[1] > 10);
        assert_eq!(other.save().unwrap(), card.save().unwrap());
        assert_eq!(sys2.0[..], sys.0[before..], "the same sends after the snapshot");
        assert!(Card::new(&rom, Some(&panel)).unwrap().load(&snapshot[..snapshot.len() - 1]).is_err());
    }

    /// One command for target 0: the command, where its data are in the card's storage and how
    /// many bytes, whether they go to the target, and where in shared storage its status goes.
    struct Op<'a> {
        cdb: &'a [u8],
        at: u32,
        count: u16,
        out: bool,
        status_at: u16,
    }

    /// A program that runs a table of commands on target 0 (at 2000, 0x32 bytes an entry: the
    /// command block, DMA channel 0's address, count and control, a last-entry flag, the start
    /// word): it copies the block to the target's window, sets the channel, starts it, selects
    /// the target, waits for the end and drops the target's and the channel's bits.
    ///
    ///        lea (2000).l,a0
    /// next:  lea (410600).l,a1; moveq #9,d0
    /// copy:  move.l (a0)+,(a1)+; dbf d0,copy
    ///        move.l (a0)+,(408420).l; move.w (a0)+,(408460).l; move.b (a0)+,(4084A0).l
    ///        move.b (a0)+,d1; move.w (a0)+,(4084B6).l; move.b #40,(418000).l
    /// wait:  btst #6,(418002).l; beq.s wait
    ///        move.b #40,(418002).l; move.b #40,(418003).l; move.b #3,(408480).l
    ///        tst.b d1; beq.s next; stop #2700
    const OPS: [u16; 48] = [
        0x41F9, 0x0000, 0x2000, 0x43F9, 0x0041, 0x0600, 0x7009, 0x22D8, 0x51C8, 0xFFFC,
        0x23D8, 0x0040, 0x8420, 0x33D8, 0x0040, 0x8460, 0x13D8, 0x0040, 0x84A0,
        0x1218, 0x33D8, 0x0040, 0x84B6, 0x13FC, 0x0040, 0x0041, 0x8000,
        0x0839, 0x0006, 0x0041, 0x8002, 0x67F6,
        0x13FC, 0x0040, 0x0041, 0x8002, 0x13FC, 0x0040, 0x0041, 0x8003, 0x13FC, 0x0003, 0x0040, 0x8480,
        0x4A01, 0x67AA, 0x4E72, 0x2700,
    ];

    fn put(card: &mut Card, at: u32, bytes: &[u8]) {
        for (k, &b) in bytes.iter().enumerate() {
            card.board.write(at + k as u32, solstice_cpu_m68k::Size::Byte, u32::from(b), &mut crate::Absent).unwrap();
        }
    }

    fn ram(card: &mut Card, at: u32, n: usize) -> Vec<u8> {
        (0..n as u32).map(|k| card.board.read(at + k, solstice_cpu_m68k::Size::Byte).unwrap() as u8).collect()
    }

    /// The card (built on [`OPS`]) runs `ops`; the status byte of each.
    fn run_ops(card: &mut Card, ops: &[Op]) -> Vec<u8> {
        table(card, ops);
        let mut sys = Recorder::default();
        while !card.cpu.stopped {
            card.step(&mut sys).unwrap();
            assert!(card.now() < Time::from_ns(2_000_000_000), "the commands end");
        }
        ops.iter().map(|op| ram(card, 0x41_0000 + u32::from(op.status_at), 1)[0]).collect()
    }

    /// The table of `ops` [`OPS`] runs, put in the card's storage.
    fn table(card: &mut Card, ops: &[Op]) {
        let mut table = Vec::new();
        for (k, op) in ops.iter().enumerate() {
            let mut block = [0u8; 0x28];
            block[0x14..0x16].copy_from_slice(&op.status_at.to_be_bytes());
            // a target command, with data in or out
            block[0x18] = match (op.count, op.out) {
                (0, _) => 0x08,
                (_, false) => 0x1C,
                (_, true) => 0x1D,
            };
            block[0x1E..0x1E + op.cdb.len()].copy_from_slice(op.cdb);
            table.extend_from_slice(&block);
            table.extend_from_slice(&op.at.to_be_bytes());
            table.extend_from_slice(&op.count.to_be_bytes());
            // the card's own storage (bit 5), to the device or from it
            table.push(if op.out { 0x30 } else { 0x20 });
            table.push(u8::from(k + 1 == ops.len()));
            table.extend_from_slice(&(if op.count > 0 { 0x8000u16 } else { 0 }).to_be_bytes());
            put(card, 0x41_0000 + u32::from(op.status_at), &[0xFF]);
        }
        put(card, 0x2000, &table);
    }

    /// Two cards on the same ROM and the panel's stand-in, one stepped with [`Card::step`] and one with
    /// [`Card::step_quietly`]: after every step the same result, time, registers and sends, and
    /// every few hundred steps the same whole card.  `outside` changes a card between steps (as
    /// an operator or the system would), the quiet one after [`Card::touched`], at step
    /// `outside_at`.  The steps the quiet card took without running its devices, the sends, and
    /// D3 at the end.
    fn side_by_side(rom: &[u8], setup: &dyn Fn(&mut Card), outside: &dyn Fn(&mut Card), outside_at: usize, steps: usize) -> (usize, usize, u32) {
        // the panel's stand-in, as the machine runs it (the 8031's own firmware is never quiet)
        let (mut full, mut quiet) = (Card::new(rom, None).unwrap(), Card::new(rom, None).unwrap());
        let (mut fsys, mut qsys) = (Recorder::default(), Recorder::default());
        for (c, sys) in [(&mut full, &mut fsys), (&mut quiet, &mut qsys)] {
            // the operator: keylock Normal, Power On held until the system has power; then the
            // card out of reset (a panel tick is about 21 ms of the card's time)
            c.board.panel.set_keylock(crate::panel::Keylock::Normal);
            c.board.panel.press(crate::panel::Key::PowerOn);
            while !c.board.panel.system_power() {
                c.step(sys).unwrap();
            }
            c.board.panel.release(crate::panel::Key::PowerOn);
            while !c.running() {
                c.step(sys).unwrap();
                assert!(c.now() < Time::from_ns(10_000_000_000), "the card leaves reset");
            }
            setup(c);
        }
        assert_eq!(full.save().unwrap(), quiet.save().unwrap(), "both cards start alike");
        let (mut quiet_steps, mut sends) = (0, 0);
        for step in 0..steps {
            if step == outside_at {
                outside(&mut full);
                quiet.touched();
                outside(&mut quiet);
            }
            let (f, q) = (full.step(&mut fsys), quiet.step_quietly(&mut qsys));
            assert_eq!(f, q, "step {step}: what the step did");
            quiet_steps += usize::from(quiet.board.panel_behind);
            let regs = |c: &Card| (c.now(), c.cpu.pc, c.cpu.d, c.cpu.a, c.cpu.sr, c.cpu.stopped, c.cpu.count);
            assert_eq!(regs(&full), regs(&quiet), "step {step}: the time and the registers");
            assert_eq!(fsys.0, qsys.0, "step {step}: the sends");
            sends = fsys.0.len();
            if step % 499 == 0 {
                // the whole card, the quiet one's devices and panel brought up to its time first
                quiet.touched();
                assert_eq!(full.save().unwrap(), quiet.save().unwrap(), "step {step}: the whole card");
            }
        }
        (quiet_steps, sends, full.cpu.d[3])
    }

    /// The quiet steps do what the full ones do: a program that sends and waits for each answer
    /// (the clock set from outside midway), and one that drives a disk through the controller.
    #[test]
    fn a_quiet_step_does_what_a_full_step_does() {
        // move.w #2000,sr; move.b #40,(40101F).l (the attention byte's bit 6 enabled for level 5)
        // loop: the send loop of the snapshot test with work between sends that touches no
        // device: addq.l #1,d1; move.l d1,(1000).l; move.w #1000,d2; work: dbf d2,work; a send;
        // its wait; bra.s loop
        // level 5 (vector at 74): addq.l #1,d3; move.b #40,(401019).l; rte
        let sends = [
            0x46FC, 0x2000, 0x13FC, 0x0040, 0x0040, 0x101F,
            0x5281, 0x23C1, 0x0000, 0x1000, 0x343C, 0x03E8, 0x51CA, 0xFFFE, 0x33FC, 0x00CF, 0x0040, 0x82C2, 0x13FC, 0x0001, 0x0040, 0x840D, 0x3039, 0x0040, 0x841E, 0x0800, 0x0002, 0x67F4, 0x33FC, 0x0004, 0x0040, 0x841E, 0x60CA,
            0x5283, 0x13FC, 0x0040, 0x0040, 0x1019, 0x4E73,
        ];
        let vector = |c: &mut Card| put(c, 0x74, &0x0080_0142u32.to_be_bytes());
        // from outside, as the system or an adapter would: an attention the program takes at level 5
        let attention = |c: &mut Card| c.board.attention.raise_byte(0x40);
        let (quiet, sent, taken) = side_by_side(&rom(&sends), &vector, &attention, 7_000, 60_000);
        assert!(quiet > 10_000 && sent > 10, "the quiet stretches were taken: {quiet} steps, {sent} sends");
        assert_eq!(taken, 1, "the outside attention was taken once");

        use crate::disk::{Disk, Identity, MemoryStore, SECTOR};
        let disk = |c: &mut Card| {
            c.board.scsi.attach(0, Box::new(Disk::new(Box::new(MemoryStore::new(64)), Identity::new("IBM", "6100", "0001"))));
            put(c, 0x2900, &[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 2, 8]);
            let out: Vec<u8> = (0..2 * SECTOR).map(|k| (k * 7 % 251) as u8).collect();
            put(c, 0x3000, &out);
            let n = 2 * SECTOR as u16;
            let ops = [
                Op { cdb: &[0x12, 0, 0, 0, 36, 0], at: 0x2800, count: 36, out: false, status_at: 0x7000 },
                Op { cdb: &[0x15, 0x10, 0, 0, 12, 0], at: 0x2900, count: 12, out: true, status_at: 0x7002 },
                Op { cdb: &[0x2A, 0, 0, 0, 0, 5, 0, 0, 2, 0], at: 0x3000, count: n, out: true, status_at: 0x7004 },
                Op { cdb: &[0x28, 0, 0, 0, 0, 5, 0, 0, 2, 0], at: 0x4000, count: n, out: false, status_at: 0x7006 },
            ];
            table(c, &ops);
        };
        let clock = |c: &mut Card| c.board.dev406.set_time(crate::dev406::ClockTime { hour: 9, ..Default::default() }, c.now());
        let (quiet, _, _) = side_by_side(&rom(&OPS), &disk, &clock, 3_000, 20_000);
        assert!(quiet > 0, "the quiet stretches were taken in the disk's waits: {quiet}");
    }

    #[test]
    fn the_card_drives_a_disk_through_the_controller() {
        use crate::disk::{Disk, Identity, MemoryStore, SECTOR};
        let mut card = Card::new(&rom(&OPS), Some(&panel())).unwrap();
        card.board.scsi.attach(0, Box::new(Disk::new(Box::new(MemoryStore::new(64)), Identity::new("IBM", "6100", "0001"))));
        // MODE SELECT's list: a block descriptor of 520-byte blocks
        put(&mut card, 0x2900, &[0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 2, 8]);
        // two whole 520-byte blocks
        let out: Vec<u8> = (0..2 * SECTOR).map(|k| (k * 7 % 251) as u8).collect();
        put(&mut card, 0x3000, &out);
        let n = 2 * SECTOR as u16;
        let status = run_ops(&mut card, &[
            Op { cdb: &[0x12, 0, 0, 0, 36, 0], at: 0x2800, count: 36, out: false, status_at: 0x7000 },
            Op { cdb: &[0x15, 0x10, 0, 0, 12, 0], at: 0x2900, count: 12, out: true, status_at: 0x7002 },
            Op { cdb: &[0x2A, 0, 0, 0, 0, 5, 0, 0, 2, 0], at: 0x3000, count: n, out: true, status_at: 0x7004 },
            Op { cdb: &[0x28, 0, 0, 0, 0, 5, 0, 0, 2, 0], at: 0x4000, count: n, out: false, status_at: 0x7006 },
        ]);
        assert_eq!(status, [0, 0, 0, 0], "every command good");
        let inquiry = ram(&mut card, 0x2800, 36);
        assert_eq!((&inquiry[8..16], &inquiry[16..20]), (&b"IBM     "[..], &b"6100"[..]));
        assert_eq!(ram(&mut card, 0x4000, out.len()), out, "read back as written: whole blocks, no header count");
        assert_eq!(card.board.scsi.commands_done.iter().map(|c| c.2[0]).collect::<Vec<_>>(), [0x12, 0x15, 0x2A, 0x28]);
    }

    #[test]
    fn the_card_drives_a_tape_through_the_controller() {
        use crate::disk::Identity;
        use crate::tape::{Cartridge, Record, Tape};
        let mut card = Card::new(&rom(&OPS), Some(&panel())).unwrap();
        let mut tape = Tape::new(Identity::new("IBM", "6157", ""));
        let rec = |n: usize, f: u8| Record::Data((0..n).map(|k| f ^ k as u8).collect());
        tape.load(Cartridge { records: vec![rec(100, 0x11), rec(80, 0x22), Record::Filemark, rec(50, 0x33)], write_protected: false });
        card.board.scsi.attach(0, Box::new(tape));
        let status = run_ops(&mut card, &[
            Op { cdb: &[0x00, 0, 0, 0, 0, 0], at: 0, count: 0, out: false, status_at: 0x7000 },
            Op { cdb: &[0x03, 0, 0, 0, 18, 0], at: 0x2800, count: 18, out: false, status_at: 0x7002 },
            Op { cdb: &[0x08, 0, 0, 0, 100, 0], at: 0x3000, count: 100, out: false, status_at: 0x7004 },
            Op { cdb: &[0x11, 1, 0, 0, 1, 0], at: 0, count: 0, out: false, status_at: 0x7006 },
            Op { cdb: &[0x08, 0, 0, 0, 50, 0], at: 0x3100, count: 50, out: false, status_at: 0x7008 },
        ]);
        assert_eq!(status, [2, 0, 0, 0, 0], "a unit attention for the cartridge put in, then good");
        let sense = ram(&mut card, 0x2800, 18);
        assert_eq!((sense[2] & 0xF, sense[12]), (6, 0x28), "the medium changed");
        assert_eq!(ram(&mut card, 0x3000, 100), (0..100).map(|k| 0x11 ^ k as u8).collect::<Vec<_>>());
        assert_eq!(ram(&mut card, 0x3100, 50), (0..50).map(|k| 0x33 ^ k as u8).collect::<Vec<_>>(), "past the filemark");
    }

    #[test]
    fn an_access_to_an_unmodelled_register_is_a_named_stop() {
        // move.w (405000).l,d0
        let mut card = Card::new(&rom(&[0x3039, 0x0040, 0x5800]), Some(&panel())).unwrap();
        let mut sys = Recorder::default();
        let stop = loop {
            if let Err(s) = card.step(&mut sys) {
                break s;
            }
        };
        assert_eq!(stop, Stop::Unanswered(Access { addr: 0x40_5800, size: solstice_cpu_m68k::Size::Word, direction: crate::Direction::Read, pc: 0x80_0100 }));
    }
}
