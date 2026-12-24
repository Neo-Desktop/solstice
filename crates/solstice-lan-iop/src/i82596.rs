//! The Intel 82596 Ethernet controller as the card's code drives it: a chip with no register
//! file, which is told where its control blocks are in the card's storage and works there.
//!
//! The chip is on a big-endian bus in its linear mode: a 16-bit field reads as the card's code
//! wrote it, and a 32-bit address is stored with its two halves exchanged.
//!
//! So far: the PORT's functions, the first channel attention (the chip finds its control block
//! through the system configuration pointer and reports itself ready), acknowledgement, and
//! the command unit's list with each command marked done; a transmit command's frame is kept
//! for the wire.  The receive unit takes its start and holds no frame yet.

/// A PORT function, the low four bits of the value written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortFunction {
    Reset,
    SelfTest,
    /// A new address for the system configuration pointer.
    NewScp,
    Dump,
}

/// What the self test leaves at the address it is given: a signature of the chip's ROM, then
/// its result, all zero for a pass (bit 12 of the result is the test's failure).
pub const SELF_TEST_SIGNATURE: u32 = 0xFFC0_0000;

#[derive(Clone, Debug, Default)]
pub struct I82596 {
    /// The first of the two writes a PORT command comes in: its upper sixteen bits.
    upper: Option<u16>,
    /// The system configuration pointer's address: the chip's own default until a PORT gives
    /// another.
    pub scp: Option<u32>,
    /// The PORT commands taken, for the trace: (function, address).
    pub ports: Vec<(PortFunction, u32)>,
    /// The system control block, once the first channel attention has found it.
    pub scb: Option<u32>,
    /// The commands the command unit ran, for the trace: (the block's address, its command word).
    pub commands: Vec<(u32, u16)>,
    /// The station address the card's code gave the chip.
    pub station: Option<[u8; 6]>,
    /// Frames the card's code sent: each as it would go on the wire without its check
    /// sequence, and the check sequence that went with it (the chip's own, or the card's code's
    /// when the configuration says the code supplies it).
    pub sent: Vec<(Vec<u8>, u32)>,
    /// The bytes of the last configure command.
    pub configuration: Vec<u8>,
    /// The receive unit is ready, and the frame descriptor the next frame goes to.
    pub receiving: Option<u32>,
    /// The first channel attentions, for the trace: (the status then, the command taken).
    pub attentions: Vec<(u16, u16)>,
    /// The frames looped back, for the trace: (the configuration then, the destination, the
    /// length, taken).
    pub loops: Vec<(Vec<u8>, Vec<u8>, usize, bool)>,
    /// Where a suspended receive unit goes on when it is resumed.
    suspended: Option<u32>,
    /// The receive unit stopped for want of a descriptor.
    no_resources: bool,
    /// The next free receive buffer descriptor.  The chip keeps this itself: only the first
    /// frame descriptor a start names points at a buffer descriptor, and the chip writes
    /// into each later one which buffer descriptor its frame began in.
    buffers: Option<u32>,
    /// Where a suspended command unit goes on when it is resumed.
    command_suspended: Option<u32>,
    /// The chip has set a status bit since its interrupt was last taken.
    event: bool,
    /// Frames received into the card's storage, counted.
    pub received: u64,
}

// A machine's snapshot holds the chip as it stands; the lists kept for a bench's report start
// empty again.
solstice_formats::state_struct!(I82596 { upper, scp, scb, station, sent, configuration, receiving, suspended, no_resources, buffers, command_suspended, event, received } skip { ports = Vec::new(), commands = Vec::new(), attentions = Vec::new(), loops = Vec::new() });

/// The system control block's status: a command with its interrupt bit done, a frame
/// received, the command unit gone idle, the receive unit gone not ready.
pub const CX: u16 = 0x8000;
pub const FR: u16 = 0x4000;
pub const CNA: u16 = 0x2000;
pub const RNR: u16 = 0x1000;
/// A command block's status when done without error; its command word's end-of-list,
/// suspend and interrupt bits.
const DONE_OK: u16 = 0xA000;
const END_OF_LIST: u16 = 0x8000;
const INTERRUPT: u16 = 0x2000;
const SUSPEND: u16 = 0x4000;
/// A frame descriptor done with a frame shorter than the least.
const DONE_SHORT: u16 = 0x8080;
/// A frame descriptor done without room for the whole frame.
const DONE_NO_ROOM: u16 = 0x8200;
/// A frame descriptor done with a wrong check sequence.
const DONE_CHECK_ERROR: u16 = 0x8800;
/// A descriptor's command bit that puts the frame in buffer descriptors of their own.
const FLEXIBLE: u16 = 0x0008;

/// An Ethernet frame's check sequence (the 32-bit CRC, sent low byte first).
pub fn check_sequence(frame: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in frame {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { crc >> 1 ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn word(storage: &[u8], at: u32) -> u16 {
    storage.get(at as usize..at as usize + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
}

/// The address that ends a list: all ones.
const NO_ADDRESS: u32 = 0xFFFF_FFFF;

/// The length of the area a dump fills, before its status word.
const DUMP_LEN: u32 = 0x130;

fn put_word(storage: &mut [u8], at: u32, v: u16) {
    if let Some(b) = storage.get_mut(at as usize..at as usize + 2) {
        b.copy_from_slice(&v.to_be_bytes());
    }
}

/// A 32-bit address as the chip keeps it: its low half first.
fn address(storage: &[u8], at: u32) -> u32 {
    u32::from(word(storage, at)) | u32::from(word(storage, at.wrapping_add(2))) << 16
}

impl I82596 {
    /// A long written to the PORT.  A command is two writes: its upper half (in the low word),
    /// then the whole; its low four bits are the function, the rest an address in `storage`,
    /// the card's.
    pub fn port(&mut self, value: u32, storage: &mut [u8]) {
        let Some(upper) = self.upper.take() else {
            self.upper = Some(value as u16);
            return;
        };
        let command = u32::from(upper) << 16 | (value & 0xFFFF);
        let addr = command & !0xF;
        let function = match command & 0xF {
            0 => PortFunction::Reset,
            1 => PortFunction::SelfTest,
            2 => PortFunction::NewScp,
            _ => PortFunction::Dump,
        };
        self.ports.push((function, addr));
        match function {
            PortFunction::Reset => {
                self.scp = None;
                self.scb = None;
                (self.receiving, self.suspended, self.no_resources, self.command_suspended) = (None, None, false, None);
                self.configuration.clear();
            }
            PortFunction::SelfTest => {
                if let Some(block) = storage.get_mut(addr as usize..addr as usize + 8) {
                    block[..4].copy_from_slice(&SELF_TEST_SIGNATURE.to_be_bytes());
                    block[4..].fill(0);
                }
            }
            PortFunction::NewScp => {
                self.scp = Some(addr);
                self.scb = None;
            }
            // The dump's body (the chip's registers) is not modelled: the area is left as it
            // is but for the word after it, where the card's diagnostics wait for done
            // and good (a fit: the word's place and two bits are the test's, the rest unknown).
            PortFunction::Dump => put_word(storage, addr.wrapping_add(DUMP_LEN), DONE_OK),
        }
    }
}

impl I82596 {
    /// Any of the chip's status bits stands.
    pub fn interrupt(&self, storage: &[u8]) -> bool {
        self.scb.is_some_and(|scb| word(storage, scb) & 0xF000 != 0)
    }

    /// The chip has set a status bit since this was last asked: its interrupt, once for each
    /// time it has something new to say (the card's glue takes the edge).
    pub fn take_event(&mut self) -> bool {
        std::mem::take(&mut self.event)
    }

    /// Channel attention.  The first after a reset or a new pointer: the chip goes from the
    /// system configuration pointer to the intermediate block, takes the control block's
    /// address from it, clears its busy mark and reports itself ready.  Any later one: the
    /// control block's command word is taken, its acknowledgements first, then the command
    /// unit's and the receive unit's orders, and the word is cleared.
    pub fn attention(&mut self, storage: &mut [u8]) {
        let Some(scb) = self.scb else {
            let Some(scp) = self.scp else { return };
            let iscp = address(storage, scp.wrapping_add(8));
            let scb = address(storage, iscp.wrapping_add(4));
            put_word(storage, iscp, 0);
            // both units idle: the card's line code takes exactly CX and CNA here, and after
            // its first list exactly those with the command unit suspended
            (self.receiving, self.suspended, self.no_resources, self.command_suspended, self.buffers) = (None, None, false, None, None);
            put_word(storage, scb, CX | CNA);
            self.scb = Some(scb);
            self.event = true;
            return;
        };
        let command = word(storage, scb.wrapping_add(2));
        if self.attentions.len() < 64 {
            self.attentions.push((word(storage, scb), command));
        }
        let before = word(storage, scb) & 0xF000 & !command;
        let mut status = before;
        put_word(storage, scb.wrapping_add(2), 0);
        // the command unit: 1 starts the list at the control block's command pointer, 2 goes
        // on after the block it was suspended at, 3 suspends it, 4 aborts it.  A block with
        // its suspend bit is the last the unit runs until it is resumed.
        let from = match command >> 8 & 7 {
            1 => Some(address(storage, scb.wrapping_add(4))),
            2 => self.command_suspended.take(),
            4 => {
                self.command_suspended = None;
                None
            }
            _ => None,
        };
        if let Some(mut block) = from {
            self.command_suspended = None;
            for _ in 0..64 {
                let what = word(storage, block.wrapping_add(2));
                self.commands.push((block, what));
                self.run(block, what, storage);
                put_word(storage, block, DONE_OK);
                if what & INTERRUPT != 0 {
                    status |= CX;
                }
                if what & END_OF_LIST != 0 {
                    break;
                }
                block = address(storage, block.wrapping_add(4));
                if what & SUSPEND != 0 {
                    self.command_suspended = Some(block);
                    break;
                }
            }
            status |= CNA;
        }
        // the receive unit: 1 starts it at the control block's frame area, 4 aborts it
        match command >> 4 & 7 {
            1 => {
                // the unit takes up its first descriptor: the descriptor's status is the chip's
                // from here, and starts clear (a fit: the card's diagnostics never clear it
                // themselves, and want it clear after a frame the filter turned away)
                let first = address(storage, scb.wrapping_add(8));
                put_word(storage, first, 0);
                self.receiving = Some(first);
                self.buffers = Some(address(storage, first.wrapping_add(8))).filter(|a| *a != NO_ADDRESS);
                (self.suspended, self.no_resources) = (None, false);
            }
            2 => self.receiving = self.receiving.or(self.suspended.take()),
            3 => self.suspended = self.receiving.take().or(self.suspended),
            4 => (self.receiving, self.suspended, self.no_resources) = (None, None, false),
            _ => {}
        }
        put_word(storage, scb, status | self.states());
        self.event |= status & !before != 0;
        // in a loopback the frames just sent come straight back
        if self.loopback() {
            for (frame, sequence) in std::mem::take(&mut self.sent) {
                let taken = self.receive_checked(&frame, sequence, storage);
                self.loops.push((self.configuration.clone(), frame[..frame.len().min(6)].to_vec(), frame.len(), taken));
            }
        }
    }

    /// The two units' states as the control block's status word shows them beside the event
    /// bits: the command unit idle (0) or suspended (1) in bits 10-8 -- it is never seen active,
    /// a list runs within the attention -- and the receive unit idle (0), suspended (1), out of
    /// descriptors (2) or ready (4) in bits 7-4.
    fn states(&self) -> u16 {
        let command = u16::from(self.command_suspended.is_some());
        let receive = if self.receiving.is_some() {
            4
        } else if self.suspended.is_some() {
            1
        } else {
            2 * u16::from(self.no_resources)
        };
        command << 8 | receive << 4
    }

    /// Whether a received frame's check sequence is stored after it.  A fit to the one
    /// configuration read so far (the card's diagnostics', whose loopback wants it, with bit 2
    /// of the twelfth byte clear): which bit says so is to be read from the chip's book.
    pub fn check_in_storage(&self) -> bool {
        self.configuration.get(11).is_some_and(|b| b & 0x04 == 0)
    }

    /// The chip's address filter: the station's own address, the broadcast address, or any
    /// frame when the configuration says so (bit 0 of the ninth byte), or any group address
    /// when it says that (bit 5 of the twelfth byte clear: the card's diagnostics send
    /// to a group address nobody set up after clearing it, and waits for the frame).  The
    /// group addresses the card's code sets up one by one are not modelled yet.
    pub fn accepts(&self, frame: &[u8]) -> bool {
        let Some(to) = frame.get(..6) else { return false };
        let every_group = self.configuration.get(11).is_some_and(|b| b & 0x20 == 0);
        self.configuration.get(8).is_some_and(|b| b & 1 != 0) || to == [0xFF; 6] || self.station.is_some_and(|s| to == s) || (to[0] & 1 != 0 && every_group)
    }

    /// The configuration says the card's code supplies each frame's check sequence (bit 4 of
    /// the ninth byte).
    pub fn check_supplied(&self) -> bool {
        self.configuration.get(8).is_some_and(|b| b & 0x10 != 0)
    }

    /// The configure command's loopback bits (its fourth byte's top two).
    pub fn loopback(&self) -> bool {
        self.configuration.get(3).is_some_and(|b| b & 0xC0 != 0)
    }

    /// A frame from the wire (or the loopback) into the next frame descriptor: its bytes after
    /// the descriptor's sixteen-byte head (or in the buffer descriptors chained from it, when
    /// the descriptor asks), the count with its end marks, the descriptor done.  Without a
    /// ready receive unit the frame is lost, as on the chip.
    pub fn receive(&mut self, frame: &[u8], storage: &mut [u8]) -> bool {
        self.receive_checked(frame, check_sequence(frame), storage)
    }

    /// A frame with the check sequence that came with it.  A wrong one marks the descriptor
    /// with a check error in place of "good" and counts in the control block.
    pub fn receive_checked(&mut self, frame: &[u8], sequence: u32, storage: &mut [u8]) -> bool {
        let (Some(scb), Some(rfd)) = (self.scb, self.receiving) else { return false };
        if !self.accepts(frame) {
            return false;
        }
        let good = sequence == check_sequence(frame);
        // shorter, with its check sequence, than the configured least frame (the eleventh byte)
        let short = frame.len() + 4 < self.configuration.get(10).map_or(0, |b| usize::from(*b));
        // the control block counts each kind of bad frame
        for (bad, counter) in [(!good, 12), (short, 0x20)] {
            if bad {
                let n = address(storage, scb.wrapping_add(counter)).wrapping_add(1);
                put_word(storage, scb.wrapping_add(counter), n as u16);
                put_word(storage, scb.wrapping_add(counter + 2), (n >> 16) as u16);
            }
        }
        // the frame's check sequence goes into storage after it when the configuration says so
        let with_check;
        let frame = if self.check_in_storage() {
            with_check = [frame, &sequence.to_le_bytes()[..]].concat();
            &with_check[..]
        } else {
            frame
        };
        let command = word(storage, rfd.wrapping_add(2));
        // the frame did not fit the buffers there were
        let mut cut_short = false;
        if command & FLEXIBLE != 0 {
            let mut rbd = self.buffers.unwrap_or(NO_ADDRESS);
            put_word(storage, rfd.wrapping_add(8), rbd as u16);
            put_word(storage, rfd.wrapping_add(10), (rbd >> 16) as u16);
            let mut left = frame;
            for _ in 0..64 {
                self.buffers = Some(rbd).filter(|a| *a != NO_ADDRESS);
                if left.is_empty() {
                    break;
                }
                // no further buffer, or one still full from an earlier frame
                if rbd == NO_ADDRESS || word(storage, rbd) & 0x4000 != 0 {
                    cut_short = true;
                    break;
                }
                let size = usize::from(word(storage, rbd.wrapping_add(12)) & 0x3FFF);
                let last = word(storage, rbd.wrapping_add(12)) & END_OF_LIST != 0;
                let take = left.len().min(size);
                let to = address(storage, rbd.wrapping_add(8)) as usize;
                if let Some(b) = storage.get_mut(to..to + take) {
                    b.copy_from_slice(&left[..take]);
                }
                left = &left[take..];
                put_word(storage, rbd, take as u16 | 0x4000 | if left.is_empty() { 0x8000 } else { 0 });
                if last {
                    cut_short = !left.is_empty();
                    self.buffers = None;
                    break;
                }
                rbd = address(storage, rbd.wrapping_add(4));
            }
        } else {
            let to = rfd as usize + 16;
            if let Some(b) = storage.get_mut(to..to + frame.len()) {
                b.copy_from_slice(frame);
            }
            put_word(storage, rfd.wrapping_add(12), frame.len() as u16 | 0xC000);
        }
        put_word(storage, rfd, if cut_short { DONE_NO_ROOM } else if short { DONE_SHORT } else if good { DONE_OK } else { DONE_CHECK_ERROR });
        self.received += 1;
        let mut status = word(storage, scb) & 0xF000 | FR;
        if cut_short || command & (END_OF_LIST | SUSPEND) != 0 {
            // the last descriptor is used, or this one says to stop after it: the unit leaves
            // its ready state and says so
            // suspended only by a descriptor that says so: the last of the list, or buffers
            // run out, is the unit out of resources, which a resume does not mend
            self.suspended = (!cut_short && command & END_OF_LIST == 0).then(|| address(storage, rfd.wrapping_add(4)));
            self.no_resources = self.suspended.is_none();
            self.receiving = None;
            status |= RNR;
        } else {
            self.receiving = Some(address(storage, rfd.wrapping_add(4)));
        }
        put_word(storage, scb, status | self.states());
        self.event = true;
        true
    }

    /// One command block: 1 sets the station address, 4 transmits; the others change nothing
    /// that is modelled yet.
    fn run(&mut self, block: u32, what: u16, storage: &[u8]) {
        match what & 7 {
            2 => {
                // the count of configuration bytes is in the first of them
                let n = storage.get(block as usize + 8).map_or(0, |b| usize::from(b & 0x0F));
                if let Some(b) = storage.get(block as usize + 8..block as usize + 8 + n) {
                    self.configuration = b.to_vec();
                }
            }
            1 => {
                if let Some(b) = storage.get(block as usize + 8..block as usize + 14) {
                    self.station = Some([b[0], b[1], b[2], b[3], b[4], b[5]]);
                }
            }
            4 => {
                // the frame's bytes are in the buffers of the transmit descriptors chained
                // from the block: a count word (its top bit the last), the next, the buffer
                let mut frame: Vec<u8> = Vec::new();
                let mut tbd = address(storage, block.wrapping_add(8));
                for _ in 0..32 {
                    if tbd == 0xFFFF_FFFF {
                        break;
                    }
                    let count = word(storage, tbd);
                    let from = address(storage, tbd.wrapping_add(8)) as usize;
                    if let Some(b) = storage.get(from..from + usize::from(count & 0x3FFF)) {
                        frame.extend_from_slice(b);
                    }
                    if count & 0x8000 != 0 {
                        break;
                    }
                    tbd = address(storage, tbd.wrapping_add(4));
                }
                // the code's own check sequence is the frame's last four bytes
                let sequence = if self.check_supplied() && frame.len() >= 4 {
                    let tail = frame.split_off(frame.len() - 4);
                    u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]])
                } else {
                    check_sequence(&frame)
                };
                self.sent.push((frame, sequence));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_command_is_two_writes_and_the_self_test_reports_a_pass() {
        let mut chip = I82596::default();
        let mut storage = vec![0xFFu8; 0x100];
        chip.port(0x0000_0000, &mut storage);
        assert!(chip.ports.is_empty(), "the first write alone does nothing");
        chip.port(0x0000_0041, &mut storage);
        assert_eq!(chip.ports, [(PortFunction::SelfTest, 0x40)]);
        assert_eq!(&storage[0x40..0x48], &[0xFF, 0xC0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(storage[0x48], 0xFF);
        chip.port(0x0040, &mut storage);
        chip.port(0x0040_6E02, &mut storage);
        assert_eq!((chip.ports[1], chip.scp), ((PortFunction::NewScp, 0x0040_6E00), Some(0x0040_6E00)));
    }

    #[test]
    fn the_check_sequence_is_the_ethernet_crc() {
        assert_eq!(check_sequence(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn a_group_address_is_taken_when_the_configuration_asks_for_every_group() {
        let mut chip = I82596 { station: Some([8, 0, 0x5A, 0, 0, 1]), ..Default::default() };
        let mut cfg = vec![0x0E, 0xC8, 0xC0, 0x6E, 0, 0x60, 0, 0xF2, 0x02, 0, 0x40, 0xF3, 0, 0x3F];
        chip.configuration = cfg.clone();
        let group = [9, 0, 0x5A, 0, 0, 1, 0, 0];
        assert!(!chip.accepts(&group), "a group nobody set up");
        cfg[11] = 0xD3;
        chip.configuration = cfg;
        assert!(chip.accepts(&group));
        assert!(!chip.accepts(&[8, 0, 0x5A, 0, 0, 2, 0, 0]), "another station's own address");
    }

    #[test]
    fn the_chip_keeps_its_own_place_in_the_receive_buffers() {
        let mut chip = I82596 { scb: Some(0x300), station: Some([2, 0, 0x5E, 1, 2, 3]), ..Default::default() };
        let mut m = vec![0u8; 0x2000];
        // two frame descriptors asking for buffers of their own; only the first names one
        for (rfd, next, buffers) in [(0x500, 0x520, 0x600), (0x520, 0x500, NO_ADDRESS)] {
            put_word(&mut m, rfd + 2, FLEXIBLE);
            put_address(&mut m, rfd + 4, next);
            put_address(&mut m, rfd + 8, buffers);
        }
        // three buffers of 0x40 bytes
        for (k, rbd) in [0x600u32, 0x610, 0x620].into_iter().enumerate() {
            put_address(&mut m, rbd + 4, if k == 2 { NO_ADDRESS } else { rbd + 0x10 });
            put_address(&mut m, rbd + 8, 0x1000 + 0x40 * k as u32);
            put_word(&mut m, rbd + 12, 0x40 | if k == 2 { END_OF_LIST } else { 0 });
        }
        put_address(&mut m, 0x308, 0x500);
        put_word(&mut m, 0x302, 0x0010);
        chip.attention(&mut m);
        let frame = |fill: u8| [&[2, 0, 0x5E, 1, 2, 3][..], &[fill; 0x30][..]].concat();
        assert!(chip.receive(&frame(0xA1), &mut m));
        assert!(chip.receive(&frame(0xB2), &mut m));
        assert_eq!((word(&m, 0x500), word(&m, 0x520)), (DONE_OK, DONE_OK));
        assert_eq!((address(&m, 0x528), m[0x1040 + 6]), (0x610, 0xB2), "the second frame began in the second buffer");
        assert_eq!(word(&m, 0x610), 0x36 | 0xC000);
    }

    #[test]
    fn the_receive_unit_suspends_when_told_and_runs_out_when_its_buffers_do() {
        let mut chip = I82596 { scb: Some(0x300), station: Some([2, 0, 0x5E, 1, 2, 3]), ..Default::default() };
        let mut m = vec![0u8; 0x2000];
        for (rfd, next) in [(0x500, 0x520), (0x520, 0x500)] {
            put_word(&mut m, rfd + 2, FLEXIBLE);
            put_address(&mut m, rfd + 4, next);
        }
        // one buffer of 0x40 bytes, the last
        put_address(&mut m, 0x508, 0x600);
        put_address(&mut m, 0x604, NO_ADDRESS);
        put_address(&mut m, 0x608, 0x1000);
        put_word(&mut m, 0x60C, 0x40 | END_OF_LIST);
        put_address(&mut m, 0x308, 0x500);
        put_word(&mut m, 0x302, 0x0010);
        chip.attention(&mut m);
        // suspended on the code's word: nothing is taken until the resume
        put_word(&mut m, 0x302, 0x0030);
        chip.attention(&mut m);
        let frame = [&[2, 0, 0x5E, 1, 2, 3][..], &[0xA1; 0x30][..]].concat();
        assert_eq!((word(&m, 0x300) & 0x00F0, chip.receive(&frame, &mut m)), (0x10, false));
        put_word(&mut m, 0x302, 0x0020);
        chip.attention(&mut m);
        assert!(chip.receive(&frame, &mut m), "resumed: the frame is taken");
        // the one buffer is used: the next frame finds none, and the unit is out of resources
        assert!(chip.receive(&frame, &mut m));
        assert_eq!((word(&m, 0x520), word(&m, 0x300) & 0x00F0), (DONE_NO_ROOM, 0x20));
        put_word(&mut m, 0x302, 0x0020);
        chip.attention(&mut m);
        assert!(!chip.receive(&frame, &mut m), "a resume does not mend it");
        // a command list whose link is all ones and not marked last does not carry the chip off
        put_address(&mut m, 0x304, 0x700);
        put_address(&mut m, 0x704, NO_ADDRESS);
        put_word(&mut m, 0x302, 0x0100);
        chip.attention(&mut m);
    }

    /// A pointer as the chip reads it: the low half first.
    fn put_address(storage: &mut [u8], at: u32, v: u32) {
        put_word(storage, at, v as u16);
        put_word(storage, at + 2, (v >> 16) as u16);
    }

    #[test]
    fn the_first_attention_finds_the_control_block_and_later_ones_run_commands() {
        let mut chip = I82596::default();
        let mut m = vec![0u8; 0x2_0000];
        // the pointer at 0x100 -> the intermediate block at 0x1_0200 (busy) -> the control block at 0x300
        put_address(&mut m, 0x108, 0x1_0200);
        put_word(&mut m, 0x1_0200, 1);
        put_address(&mut m, 0x1_0204, 0x300);
        chip.port(0, &mut m);
        chip.port(0x102, &mut m);
        assert!(!chip.interrupt(&m));
        chip.attention(&mut m);
        assert_eq!((chip.scb, word(&m, 0x1_0200), word(&m, 0x300)), (Some(0x300), 0, CX | CNA));
        assert!(chip.interrupt(&m));
        // acknowledged
        put_word(&mut m, 0x302, CX | CNA);
        chip.attention(&mut m);
        assert_eq!((word(&m, 0x300), word(&m, 0x302)), (0, 0));
        assert!(!chip.interrupt(&m));
        // two commands: the station address, then (last, with its interrupt) a no-operation
        put_word(&mut m, 0x402, 1);
        put_address(&mut m, 0x404, 0x420);
        m[0x408..0x40E].copy_from_slice(&[2, 0, 0x5E, 1, 2, 3]);
        put_word(&mut m, 0x422, END_OF_LIST | INTERRUPT);
        put_address(&mut m, 0x304, 0x400);
        put_word(&mut m, 0x302, 0x0100);
        chip.attention(&mut m);
        assert_eq!(chip.commands, [(0x400, 1), (0x420, END_OF_LIST | INTERRUPT)]);
        assert_eq!(chip.station, Some([2, 0, 0x5E, 1, 2, 3]));
        assert_eq!((word(&m, 0x400), word(&m, 0x420), word(&m, 0x300)), (DONE_OK, DONE_OK, CX | CNA));
        // the receive unit started on two descriptors: a frame into the first, then the last
        put_word(&mut m, 0x302, 0xF000);
        chip.attention(&mut m);
        put_address(&mut m, 0x504, 0x600);
        put_word(&mut m, 0x602, END_OF_LIST);
        put_address(&mut m, 0x308, 0x500);
        put_word(&mut m, 0x302, 0x0010);
        chip.attention(&mut m);
        assert!(!chip.receive(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 0, 2, 0xAA, 0xBB], &mut m), "not the station's");
        assert!(chip.receive(&[2, 0, 0x5E, 1, 2, 3, 7, 8, 9, 10, 11, 12, 0, 2, 0xAA, 0xBB], &mut m));
        assert_eq!((word(&m, 0x500), word(&m, 0x50C), &m[0x510..0x514], word(&m, 0x300)), (DONE_OK, 16 | 0xC000, &[2u8, 0, 0x5E, 1][..], FR | 0x40), "a frame taken, the unit ready");
        assert!(chip.receive(&[0xFF; 14], &mut m));
        assert_eq!((word(&m, 0x600), word(&m, 0x300), chip.receiving), (DONE_OK, FR | RNR | 0x20, None), "the last descriptor: out of them");
        assert!(!chip.receive(&[0xFF; 14], &mut m), "no descriptor left: the frame is lost");
        // a block with its suspend bit stops the list; a resume goes on with the next
        put_word(&mut m, 0x402, SUSPEND);
        put_word(&mut m, 0x302, 0xF100);
        chip.attention(&mut m);
        assert_eq!((chip.commands.len(), word(&m, 0x300)), (3, CNA | 0x0100 | 0x20), "suspended after the first");
        put_word(&mut m, 0x302, 0x2200);
        chip.attention(&mut m);
        assert_eq!((chip.commands.len(), word(&m, 0x300)), (4, CX | CNA | 0x20), "the second ran: idle");
    }
}
