//! The twinax line device: it walks a chain of 16-byte control blocks in board RAM, carries each
//! block's frames to the station it names and the station's poll response back, and writes each
//! block's status.
//!
//! A block (paragraph-aligned; inferred from the controller's code):
//!
//! | offset | content |
//! |---|---|
//! | +0 | 0x20 = a next block follows (link at +0x0E), 0x40 = stop after this block; low 5 bits the operation |
//! | +1 | the station: (port << 4) \| cable address |
//! | +2 | the mode: 01 inline frames (+3 count, from +4), 03 frames from a buffer (+6 address, +8 length, big-endian, address bits 16-19 in +3's low nibble), 00, 02, 04 and 08 a poll after transmit (the controller decodes +6 as a poll response) and 0A a poll (+4 the poll frame byte); 05 Activate Write, the buffer at +6 (+8 bytes) to the station; 07 Activate Read, the station's data into the buffer at +6 (big-endian, bits 16-19 in +3's low nibble), at most +8 bytes; 0x10-0x12 the device's own port and station set-up (status only) |
//! | +6, +7 | a poll's response: base status, then the keyboard frame |
//! | +0x0C | the status the device writes: 0 = done; the controller abends on any bit but 0x8000 and 0x0010 in a set-up block's |
//! | +0x0E | the next block's paragraph, big-endian |
//!
//! Decided here (no ROM or hardware to read): a station that is not on the cable, or does not
//! answer, gets status [`NO_RESPONSE`]; a block mode not listed above gets [`UNKNOWN_MODE`] and is
//! reported.  The frames of one block go to the station as one message; data a station sends back
//! outside a mode-07 block is reported, not stored.

use solstice_devices::twinax_printer::TwinaxPrinter;
use solstice_devices::twinax_station::{Frame, TwinaxStation};

/// The status of a block whose station did not answer (chosen).
pub const NO_RESPONSE: u8 = 0x01;
/// The status of a block in a mode this device does not know (chosen).
pub const UNKNOWN_MODE: u8 = 0x02;

/// How often the device polls a busy station again after a command before it reports the busy
/// status (chosen).
pub const BUSY_POLLS: u32 = 2000;

/// A station on a port.
pub struct Port {
    pub port: u8,
    pub station: TwinaxStation,
    /// The cable's end in another program ([`crate::remote`]): the messages go there, and
    /// `station` only gives the address.
    pub remote: Option<crate::remote::RemoteStation>,
}

/// A printer on a port.
pub struct PrinterPort {
    pub port: u8,
    pub printer: TwinaxPrinter,
}

/// A station as the line reaches it: its cable address, and one message answered.
trait OnCable {
    fn address(&self) -> u8;
    fn receive(&mut self, message: &[Frame]) -> Vec<Frame>;
    /// The station is another program's, at the cable's end ([`crate::remote`]).
    fn remote(&self) -> bool {
        false
    }
}

impl OnCable for Port {
    fn address(&self) -> u8 {
        self.station.address
    }
    fn receive(&mut self, message: &[Frame]) -> Vec<Frame> {
        let at = self.station.address;
        let Some(r) = &mut self.remote else { return self.station.receive(message) };
        // A command goes to a station only once it is not busy: the controller's code sends the
        // next command straight after a poll that said busy (the status request after an
        // Activate Write's data), and a station that runs its own firmware loses a command
        // that arrives while it still works on the data (measured with a 3487's: within some
        // 20 ms).  The device is taken to poll until the station is done (chosen), as after a
        // command ([`BUSY_POLLS`]).
        let poll = message.len() == 1 && message[0].byte() & 0x1F == 0x10;
        let mut tries = 0;
        while !poll && r.busy && tries < BUSY_POLLS {
            std::thread::sleep(std::time::Duration::from_micros(500));
            r.exchange(&[(at, 0x10)]);
            tries += 1;
        }
        let pairs: Vec<(u8, u8)> = message.iter().map(|f| (f.station(), f.byte())).collect();
        r.exchange(&pairs).into_iter().map(|b| Frame::new(at, b)).collect()
    }
    fn remote(&self) -> bool {
        self.remote.is_some()
    }
}

impl OnCable for TwinaxStation {
    fn address(&self) -> u8 {
        self.address
    }
    fn receive(&mut self, message: &[Frame]) -> Vec<Frame> {
        TwinaxStation::receive(self, message)
    }
}

impl OnCable for TwinaxPrinter {
    fn address(&self) -> u8 {
        self.address
    }
    fn receive(&mut self, message: &[Frame]) -> Vec<Frame> {
        TwinaxPrinter::receive(self, message)
    }
}

/// The station `key` names ((port << 4) | cable address): a display, else a printer.
fn target<'a>(key: u8, stations: &'a mut [Port], printers: &'a mut [PrinterPort]) -> Option<&'a mut dyn OnCable> {
    let (port, at) = (key >> 4, key & 7);
    if let Some(p) = stations.iter_mut().find(|p| p.port == port && p.station.address == at) {
        return Some(p);
    }
    printers.iter_mut().find(|p| p.port == port && p.printer.address == at).map(|p| &mut p.printer as &mut dyn OnCable)
}

/// What one block did, for the trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    pub block: u32,
    pub station: u8,
    pub mode: u8,
    pub status: u8,
    pub note: String,
}

/// A buffer block's card address: +6/+7 (big-endian), address bits 16-19 the low nibble of +3
/// (measured: the controller's Save Screen reads into 0x108F5 with +3 = 0x61, +6 = 0x08F5, and
/// uploads from there; its paints write from segment 0 with +3 = 0).
fn buffer(m: &[u8], b: usize) -> usize {
    (usize::from(m[b + 3] & 0x0F) << 16) | usize::from(be16(m, b + 6))
}

fn be16(m: &[u8], a: usize) -> u16 {
    u16::from_be_bytes([m[a], m[a + 1]])
}

/// Run the chain whose first block is at paragraph `head` against `stations` and `printers`; the
/// blocks done.
pub fn run(ram: &mut [u8], head: u16, stations: &mut [Port], printers: &mut [PrinterPort]) -> Vec<Done> {
    let mut out = Vec::new();
    let mut para = head;
    for _ in 0..256 {
        let b = usize::from(para) << 4;
        if b + 16 > ram.len() {
            break;
        }
        let (flags, key, mode) = (ram[b], ram[b + 1], ram[b + 2]);
        let target = target(key, stations, printers);
        let (status, note) = match (mode, target) {
            (0x01 | 0x03 | 0x05, None) | (0x00 | 0x02 | 0x04 | 0x08 | 0x0A, None) => (NO_RESPONSE, "no station".to_string()),
            (0x01 | 0x03, Some(p)) => {
                let bytes: Vec<u8> = if mode == 0x01 {
                    let n = usize::from(ram[b + 3]);
                    ram[b + 4..(b + 4 + n).min(b + 16)].to_vec()
                } else {
                    let (at, n) = (buffer(ram, b), usize::from(be16(ram, b + 8)));
                    ram.get(at..at + n).map(<[u8]>::to_vec).unwrap_or_default()
                };
                let answer = send(p, &bytes);
                let note = format!("{} frames {}", bytes.len(), hex(&bytes));
                if answer.is_empty() {
                    (0, note)
                } else {
                    (0, format!("{note}; the station answered {} (not stored)", hex(&answer)))
                }
            }
            (0x05, Some(p)) => {
                // Activate Write: the buffer at +6, +8 bytes, after the Write Data the transmit
                // block before it sent
                let (at, n) = (buffer(ram, b), usize::from(be16(ram, b + 8)));
                let data = ram.get(at..at + n).map(<[u8]>::to_vec).unwrap_or_default();
                let mut frames = vec![0x01];
                frames.extend_from_slice(&data);
                send(p, &frames);
                (0, format!("activate write: {} bytes from {at:05x}, block {}", data.len(), hex(&ram[b..b + 16])))
            }
            (0x07, None) => (NO_RESPONSE, "no station".to_string()),
            (0x07, Some(p)) => {
                // Activate Read: the station's data frames into the buffer at +6, at most +8 bytes
                let (at, n) = (buffer(ram, b), usize::from(be16(ram, b + 8)));
                let answer = send(p, &[0x00]);
                let k = answer.len().min(n);
                if let Some(dst) = ram.get_mut(at..at + k) {
                    dst.copy_from_slice(&answer[..k]);
                }
                (0, format!("activate read: {} bytes into {at:05x}, block {}: {}", k, hex(&ram[b..b + 16]), hex(&answer[..k.min(24)])))
            }
            (0x00 | 0x02 | 0x04 | 0x08 | 0x0A, Some(p)) => {
                let mut r = send(p, &[ram[b + 4]]);
                // mode 02 is the poll the code puts after a command.  A station that runs its
                // own firmware answers it busy (status 0x80) while it still works on the
                // command, and the code does not poll it again: the device is taken to keep
                // polling until the station is done (chosen; a station modelled here is never
                // busy).  The wait is bounded, so a station that stays busy is reported as it is.
                if mode == 0x02 {
                    let mut tries = 0;
                    while r.first().is_some_and(|s| s & 0x80 != 0) && tries < BUSY_POLLS {
                        if p.remote() {
                            std::thread::sleep(std::time::Duration::from_micros(500));
                        }
                        r = send(p, &[ram[b + 4]]);
                        tries += 1;
                    }
                }
                match r.as_slice() {
                    [] => (NO_RESPONSE, "no poll response".to_string()),
                    [s] => {
                        ram[b + 6] = *s;
                        ram[b + 7] = 0;
                        (0, format!("poll {:02x}: {s:02x}", ram[b + 4]))
                    }
                    [s, k, ..] => {
                        ram[b + 6] = *s;
                        ram[b + 7] = *k;
                        (0, format!("poll {:02x}: {s:02x} {k:02x}", ram[b + 4]))
                    }
                }
            }
            // the device's own station and port set-up (the controller's completion handlers, CS:FE9A):
            // 0x11 (operation 0x0E) for a station, status 0x10 if none answers there; then 0x12
            // (0x0D), and 0x10 for a port; no frames reach the station from these here
            (0x11, None) => (0x10, "station set-up: no station".to_string()),
            (0x10..=0x12, _) => (0, format!("device operation, mode {mode:02x}")),
            (m, _) => (UNKNOWN_MODE, format!("mode {m:02x}: {}", hex(&ram[b..b + 16]))),
        };
        ram[b + 0x0C] = status;
        out.push(Done { block: b as u32, station: key, mode, status, note });
        if flags & 0x40 != 0 || flags & 0x20 == 0 {
            break;
        }
        para = be16(ram, b + 0x0E);
    }
    out
}

/// One message to the station: the frames addressed to it, the last the end of message.
fn send(st: &mut dyn OnCable, bytes: &[u8]) -> Vec<u8> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let n = bytes.len();
    let at = st.address();
    let frames: Vec<Frame> = bytes.iter().enumerate().map(|(i, &b)| if n > 1 && i + 1 == n { Frame::last(b) } else { Frame::new(at, b) }).collect();
    st.receive(&frames).iter().map(|f| f.byte()).collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

/// The device's own polling (inferred from the controller's code: its line handler at 7000:FA73,
/// its station check at 7000:FEC1 and the blocks it builds; the 1988 build's handler is
/// 7000:C061, its ring cases 7000:CA3F and 7000:C729).  Command 03 gives the device a ring
/// of poll blocks (head paragraph at F1006; each block's +0x0E the next, the last back to the
/// head).  A poll block (mode 0A) names the station at +1 and the poll byte at +4.  The code
/// arms a block by writing its +0 with the bits 0x0E set (17 for a poll); the device then polls
/// the station once, puts the response at +6/+7, clears the bits 0x0E and tells the controller
/// (the block's paragraph into `news`, told at F100C with status bit 0x08, the one bit the
/// code's error mask, DS:03EC = F7, leaves out).
///
/// **A new response.**  The block's +0x0A bit 0 is the response level the code knows (it
/// compares and flips that bit itself when one of its own polls, mode 08, brings a new level).
/// A response whose level is not that one is new: the device flips the bit, and sets +0x0C to
/// 0x20 when the keyboard frame holds something.  Any other response is told with +0x0C = 0.
/// The 1988 build takes 0x20 for a keystroke whatever the keyboard frame holds, and a zero
/// frame is then its operator error 0002, an invalid scan code: so the level a station takes
/// at Set Mode, which brings no key, is not told as new.  The 1997 build asks for a non-zero
/// frame itself and reads either rule alike.
///
/// **A watch for not busy.**  The code turns a ring block into mode 02 or 04 (poll byte 10,
/// armed with 14) when a station answered a poll of its own busy: the device polls until the
/// station is not busy, and tells that response.
///
/// **A printer's status poll.**  For a printer the code makes the station's ring block mode 00
/// (poll byte 30, armed with 15): the device polls once and tells the response, both frames,
/// with +0x0C and +0x0D zero and the level bit left alone.  The code reads the second frame
/// itself (print complete, buffers full) and arms the block again while it waits for either.
///
/// It does not poll the block again until the code arms it anew.  The handler does that at once
/// for a response that needs nothing (it writes the armed value back), and not while it works on
/// a keystroke.  The station check, with the device frozen, takes set bits as "the poll is still
/// out", clears them itself and frees the poll's element: a cancelled poll is never told.  So
/// every poll, and the acknowledgement its poll byte carries, waits for the code to have taken
/// the response before it: a poll sent sooner would have the station drop a keystroke the code
/// has not read, and the code, told of a key that is gone, ends in its kernel's assert
/// (7000:82B0).  A station that does not answer leaves the block as it is (chosen).
pub fn poll_armed(ram: &mut [u8], head: u16, stations: &mut [Port], printers: &mut [PrinterPort], news: &mut std::collections::VecDeque<u16>) -> Vec<Done> {
    let mut out = Vec::new();
    let mut para = head;
    for _ in 0..64 {
        let b = usize::from(para) << 4;
        if para == 0 || b + 16 > ram.len() {
            break;
        }
        let (key, mode) = (ram[b + 1], ram[b + 2]);
        let watch = matches!(mode, 0x02 | 0x04);
        // a printer's status poll: its block is mode 00
        let status = mode == 0x00;
        if (mode == 0x0A || watch || status) && ram[b] & 0x0E != 0 && !news.contains(&para) {
            let target = target(key, stations, printers);
            let poll = ram[b + 4];
            let answer = target.map(|p| send(p, &[poll])).unwrap_or_default();
            // a watch for not busy polls on while the station is busy
            if let Some(&s) = answer.first().filter(|&&s| !(watch && s & 0x80 != 0)) {
                let k = answer.get(1).copied().unwrap_or(0);
                ram[b + 6] = s;
                ram[b + 7] = k;
                ram[b] &= !0x0E;
                // a new response: not the level the block knows (+0x0A bit 0); told as one when
                // its keyboard frame holds something
                let level = !watch && !status && (s ^ ram[b + 0x0A]) & 0x01 != 0;
                if level {
                    ram[b + 0x0A] ^= 0x01;
                }
                let new = level && k != 0;
                ram[b + 0x0C] = if new { 0x20 } else { 0 };
                ram[b + 0x0D] = 0;
                news.push_back(para);
                if k != 0 || s & 0xCE != 0 || watch {
                    let what = if watch { "ring watch" } else if status { "ring status poll" } else { "ring poll" };
                    let news = if new { ", a new response" } else { "" };
                    out.push(Done { block: b as u32, station: key, mode, status: 0, note: format!("{what} {:02x}: {}{news}", ram[b + 4], hex(&answer)) });
                }
            }
        }
        para = be16(ram, b + 0x0E);
        if para == head {
            break;
        }
    }
    out
}
