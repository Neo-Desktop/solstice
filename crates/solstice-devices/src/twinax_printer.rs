//! A twinax printer at the cable: the command queue, the two poll response frames, the device
//! ID and the data a Write Data carries, driven by 16-bit frames.
//!
//! The interface is the one IBM's attachment information for the 5250 family (1989) describes in
//! chapter 3, "Printer Interface"; the section numbers below are that book's.  The frame is the
//! display station's ([`Frame`]); a message is the frames between a line turnaround and the
//! end-of-message address, and [`TwinaxPrinter::receive`] takes one and answers it.
//!
//! What the printer is sent is a standard character string (3.6).  This type does not read it:
//! the bytes of every Write Data are kept in the order received ([`TwinaxPrinter::take_data`])
//! for whoever prints them.
//!
//! ## What this type decides
//!
//! * **Commands run when they arrive, and printing takes no time.**  A real printer queues up to
//!   16 frames, works them off, and prints from two receive buffers while it reports busy and
//!   print-not-complete; here a queue load is carried out as it is received, an Activate Write is
//!   answered busy to one poll, and the print is complete at the poll after that.  The receive
//!   buffers are never full.
//! * **The printer is always ready.**  Unit not available (3.5.1.1.1.3) is never reported: the
//!   forms are in and the Start switch is pressed, also after a Reset, where a real printer waits
//!   for its operator.  No outstanding status, cancel request, end of forms or graphic check
//!   arises.
//! * **One response level.**  The level bit (3.5.1.1.1.6) marks news in the two bits that wait
//!   for an acknowledgement, cancel request and graphic check; neither arises, so the level
//!   stays 0.
//! * **No timing.**  The fill count Set Mode carries is kept and reported only.

use crate::twinax_station::{Exception, Frame};

/// One twinax printer, as the cable sees it.
#[derive(Debug, PartialEq, Eq)]
pub struct TwinaxPrinterModel {
    pub devtype: &'static str,
    pub model: &'static str,
    /// The device ID byte (3.5.2.1): model bits, `10` printer, the printer type.
    pub id: u8,
}

impl TwinaxPrinterModel {
    pub fn name(&self) -> String {
        format!("{}-{}", self.devtype, self.model)
    }
}

/// The station type bits of a printer's device ID, `10` (3.5.2.1).
const PRINTER: u8 = 0x20;

/// The twinax printers: the 5225 models 1 to 4 (printer type `1000`), told apart by the model
/// bits of the device ID alone.
pub static TWINAX_PRINTERS: [TwinaxPrinterModel; 4] = [
    TwinaxPrinterModel { devtype: "5225", model: "1", id: PRINTER | 0x08 },
    TwinaxPrinterModel { devtype: "5225", model: "2", id: 0x40 | PRINTER | 0x08 },
    TwinaxPrinterModel { devtype: "5225", model: "3", id: 0x80 | PRINTER | 0x08 },
    TwinaxPrinterModel { devtype: "5225", model: "4", id: 0xC0 | PRINTER | 0x08 },
];

/// The printer row for `devtype` and `model` (the model with or without leading zeros).
pub fn lookup(devtype: &str, model: &str) -> Option<&'static TwinaxPrinterModel> {
    let m = model.trim_start_matches('0');
    TWINAX_PRINTERS.iter().find(|p| p.devtype == devtype && p.model == m)
}

/// A command byte, named (3.4, Figure 68).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    ActivateRead,
    ActivateWrite,
    Clear,
    EndOfQueue,
    /// 3.5.1: bit 8 resets the line parity error, bit 9 acknowledges the last response.
    Poll { reset_parity: bool, ack: bool },
    /// 3.5.2: the device address, `000` the base printer.
    ReadDeviceId(u8),
    ReadStatus,
    Reset,
    SetMode,
    WriteData,
    WriteControlData,
    ReadMultibyte,
    Unknown(u8),
}

impl Command {
    pub fn decode(b: u8) -> Command {
        match b {
            0x00 => Command::ActivateRead,
            0x01 => Command::ActivateWrite,
            0x02 => Command::Reset,
            0x05 => Command::WriteControlData,
            0x12 => Command::Clear,
            0x13 => Command::SetMode,
            0x1E => Command::WriteData,
            0x62 => Command::EndOfQueue,
            0x88 => Command::ReadStatus,
            0x8A => Command::ReadMultibyte,
            b if b & 0x9F == 0x10 => Command::Poll { reset_parity: b & 0x40 != 0, ack: b & 0x20 != 0 },
            b if b & 0x1F == 0x0C => Command::ReadDeviceId(b >> 5),
            b => Command::Unknown(b),
        }
    }
}

/// A block transfer command waiting for its Activate (3.5.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    Write,
    Status,
    DeviceId(u8),
}

/// Frames one queue load may hold (3.4).
const QUEUE: usize = 16;
/// Bytes one Write Data may carry: an input buffer (3.5.5.2).
pub const INPUT_BUFFER: usize = 256;
/// Poll response frame 2, bit 10: print complete (3.5.1.1.2.4).
const PRINT_COMPLETE: u8 = 0x10;

/// A twinax printer (the module note).
pub struct TwinaxPrinter {
    pub model: &'static TwinaxPrinterModel,
    /// The cable address, 0..6.
    pub address: u8,
    /// Messages addressed to the printer.
    addressed: u64,
    /// After Set Mode: the poll response is two frames.
    two_frames: bool,
    /// The fill count Set Mode carried.
    fill: u8,
    exception: Option<Exception>,
    line_parity: bool,
    busy: bool,
    after_eoq: bool,
    print_complete: bool,
    waiting: Option<Waiting>,
    /// What the Write Data commands carried and nobody has taken.
    data: Vec<u8>,
    /// The bytes an overrun did not store, since last taken: (where in `data` they were lost,
    /// how many).
    lost: Vec<(usize, usize)>,
    /// Write Data transfers taken in, and their bytes.
    pub writes: u64,
    pub bytes: u64,
}

impl TwinaxPrinter {
    /// A printer just powered on at cable address `address`.
    pub fn new(model: &'static TwinaxPrinterModel, address: u8) -> TwinaxPrinter {
        let mut p = TwinaxPrinter {
            model,
            address,
            addressed: 0,
            two_frames: false,
            fill: 0,
            exception: None,
            line_parity: false,
            busy: false,
            after_eoq: false,
            print_complete: true,
            waiting: None,
            data: Vec::new(),
            lost: Vec::new(),
            writes: 0,
            bytes: 0,
        };
        p.reset();
        p
    }

    /// Messages addressed to the printer since power on.
    pub fn addressed(&self) -> u64 {
        self.addressed
    }

    pub fn exception(&self) -> Option<Exception> {
        self.exception
    }

    /// The fill count the controller set (3.5.6); `None` before Set Mode.
    pub fn mode(&self) -> Option<u8> {
        self.two_frames.then_some(self.fill)
    }

    /// The bytes the printer was sent since they were last taken, in the order received.
    pub fn take_data(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.data)
    }

    /// The bytes sent and not stored (an overrun) since last taken, with the data
    /// [`TwinaxPrinter::take_data`] gives: (the offset in that data they were lost at, how many).
    pub fn take_lost(&mut self) -> Vec<(usize, usize)> {
        std::mem::take(&mut self.lost)
    }

    /// One message from the controller; the printer's frames in answer (the module note).
    pub fn receive(&mut self, message: &[Frame]) -> Vec<Frame> {
        let Some(first) = message.first() else { return Vec::new() };
        if !first.sound() {
            // every station sees a bad first frame (3.5.1.1.1.2)
            self.line_parity = true;
            return Vec::new();
        }
        if first.station() != self.address {
            return Vec::new();
        }
        if message.iter().any(|f| !f.sound()) {
            self.line_parity = true;
            if self.waiting.take().is_some() {
                self.exception = Some(Exception::NullOrAttribute);
            }
            return Vec::new();
        }
        self.addressed += 1;
        let command = Command::decode(first.byte());
        if let Command::Poll { reset_parity, ack: _ } = command {
            return self.poll(reset_parity);
        }
        if self.line_parity || self.after_eoq {
            return Vec::new();
        }
        match command {
            Command::ActivateRead | Command::ActivateWrite => self.activate(command, &message[1..]),
            _ => {
                self.queue_load(message);
                Vec::new()
            }
        }
    }

    /// Reset, and power on (3.5.8).
    fn reset(&mut self) {
        self.two_frames = false;
        self.fill = 0;
        self.exception = Some(Exception::PowerOn);
        self.busy = false;
        self.after_eoq = false;
        self.print_complete = true;
        self.waiting = None;
    }

    /// The poll response (3.5.1.1): the base frame, then (after Set Mode) frame 2.
    fn poll(&mut self, reset_parity: bool) -> Vec<Frame> {
        if reset_parity && self.line_parity && !self.busy {
            self.line_parity = false;
        }
        let status = (u8::from(self.busy) << 7) | (u8::from(self.line_parity) << 6) | (self.exception.map_or(0, |e| e as u8) << 1);
        if !self.busy {
            self.after_eoq = false;
            // nothing is left to print once the transfer's busy has been answered
            self.print_complete = true;
        }
        self.busy = false;
        if self.two_frames {
            vec![Frame::new(self.address, status), Frame::last(if self.print_complete { PRINT_COMPLETE } else { 0 })]
        } else {
            vec![Frame::last(status)]
        }
    }

    /// An Activate (3.5.5): the waiting transfer, read out or taken in.
    fn activate(&mut self, command: Command, data: &[Frame]) -> Vec<Frame> {
        let Some(waiting) = self.waiting.take() else {
            self.raise(Exception::InvalidActivate);
            return Vec::new();
        };
        if self.exception.is_some() {
            return Vec::new();
        }
        match (command, waiting) {
            (Command::ActivateRead, Waiting::DeviceId(device)) => {
                self.busy = true;
                // a special feature that is not installed answers zero (3.5.2)
                vec![Frame::last(if device == 0 { self.model.id } else { 0 })]
            }
            (Command::ActivateRead, Waiting::Status) => {
                self.busy = true;
                vec![Frame::last(0)]
            }
            (Command::ActivateWrite, Waiting::Write) => {
                self.busy = true;
                self.print_complete = false;
                if data.len() > INPUT_BUFFER {
                    // the overrun data is not stored (3.5.5.2)
                    self.raise(Exception::Overrun);
                }
                let taken = &data[..data.len().min(INPUT_BUFFER)];
                self.data.extend(taken.iter().map(|f| f.byte()));
                if data.len() > taken.len() {
                    self.lost.push((self.data.len(), data.len() - taken.len()));
                }
                self.writes += 1;
                self.bytes += taken.len() as u64;
                Vec::new()
            }
            _ => {
                self.raise(Exception::InvalidActivate);
                Vec::new()
            }
        }
    }

    /// An exception (3.5.1.1.1.5): the queue is emptied, and what waited for an Activate is lost.
    fn raise(&mut self, e: Exception) {
        if self.exception.is_none() {
            self.exception = Some(e);
        }
        self.waiting = None;
    }

    /// A queue load: the commands of one message, each with its data frame if it takes one.
    fn queue_load(&mut self, message: &[Frame]) {
        if message.len() > QUEUE {
            self.raise(Exception::Overrun);
            return;
        }
        let mut i = 0;
        while i < message.len() {
            let command = Command::decode(message[i].byte());
            i += 1;
            // with an exception standing only Poll, Set Mode (after power on), Reset and Write
            // Control Data (not after power on) are processed (3.5.1.1.1.5)
            let allowed = match (self.exception, command) {
                (None, _) | (Some(_), Command::Reset) => true,
                (Some(Exception::PowerOn), Command::SetMode) => true,
                (Some(e), Command::WriteControlData) => e != Exception::PowerOn,
                (Some(_), _) => false,
            };
            let data = matches!(command, Command::SetMode | Command::WriteControlData).then(|| message.get(i).map(|f| f.byte())).flatten();
            if data.is_some() {
                i += 1;
            }
            if !allowed {
                continue;
            }
            if self.waiting.is_some() && !matches!(command, Command::EndOfQueue | Command::Reset) {
                // only End of Queue may stand between a block transfer command and its Activate
                self.raise(Exception::InvalidCommand);
                return;
            }
            match command {
                Command::Reset => self.reset(),
                Command::SetMode => {
                    let Some(d) = data else {
                        self.raise(Exception::InvalidCommand);
                        return;
                    };
                    self.fill = d >> 3;
                    self.two_frames = true;
                    if self.exception == Some(Exception::PowerOn) {
                        self.exception = None;
                    }
                }
                Command::WriteControlData => {
                    // bit 12 resets the exception status, bit 13 the outstanding status (3.5.4.1)
                    if data.is_some_and(|d| d & 0x04 != 0) {
                        self.exception = None;
                    }
                }
                Command::Clear => {
                    self.data.clear();
                    self.print_complete = true;
                }
                Command::EndOfQueue => {
                    self.after_eoq = true;
                    return;
                }
                Command::WriteData => self.waiting = Some(Waiting::Write),
                Command::ReadStatus => self.waiting = Some(Waiting::Status),
                Command::ReadDeviceId(device) => self.waiting = Some(Waiting::DeviceId(device)),
                // the 4224's alone (3.5.10)
                Command::ReadMultibyte | Command::Unknown(_) | Command::Poll { .. } | Command::ActivateRead | Command::ActivateWrite => {
                    self.raise(Exception::InvalidCommand);
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(at: u8, bytes: &[u8]) -> Vec<Frame> {
        let n = bytes.len();
        bytes.iter().enumerate().map(|(i, &b)| if n > 1 && i + 1 == n { Frame::last(b) } else { Frame::new(at, b) }).collect()
    }

    fn bytes(f: Vec<Frame>) -> Vec<u8> {
        f.iter().map(|f| f.byte()).collect()
    }

    /// Power on answers one frame with the power-on exception; Set Mode makes it two, the second
    /// print complete; the device ID after its Activate Read is the 5225's.
    #[test]
    fn a_printer_is_brought_up_as_the_book_gives_it() {
        let mut p = TwinaxPrinter::new(lookup("5225", "0001").unwrap(), 3);
        assert_eq!(bytes(p.receive(&msg(3, &[0x10]))), [0x0E], "power-on transition, one frame");
        assert!(p.receive(&msg(2, &[0x10])).is_empty(), "another station's poll");
        p.receive(&msg(3, &[0x13, 0x10]));
        assert_eq!((p.mode(), p.exception()), (Some(2), None));
        assert_eq!(bytes(p.receive(&msg(3, &[0x10]))), [0x00, 0x10], "two frames, print complete");
        p.receive(&msg(3, &[0x0C]));
        assert_eq!(bytes(p.receive(&msg(3, &[0x00]))), [0x28], "model 1, a printer, the 5225");
        assert_eq!(bytes(p.receive(&msg(3, &[0x10]))), [0x80, 0x10], "busy to one poll after the Activate");
        assert_eq!(bytes(p.receive(&msg(3, &[0x10]))), [0x00, 0x10]);
        assert_eq!(lookup("5225", "3").unwrap().id, 0xA8);
    }

    /// Write Data, a poll, Activate Write with the data: the bytes are kept in order; print
    /// complete goes off for the busy poll and comes back.
    #[test]
    fn write_data_is_taken_at_its_activate() {
        let mut p = TwinaxPrinter::new(&TWINAX_PRINTERS[0], 0);
        p.receive(&msg(0, &[0x13, 0x00]));
        p.receive(&msg(0, &[0x1E]));
        assert_eq!(bytes(p.receive(&msg(0, &[0x10]))), [0x00, 0x10]);
        assert!(p.receive(&msg(0, &[0x01, 0xC8, 0xC9, 0x15])).is_empty());
        assert_eq!(bytes(p.receive(&msg(0, &[0x10]))), [0x80, 0x00], "busy, printing");
        assert_eq!(bytes(p.receive(&msg(0, &[0x10]))), [0x00, 0x10]);
        p.receive(&msg(0, &[0x1E]));
        p.receive(&msg(0, &[0x01, 0x0C]));
        assert_eq!((p.take_data(), p.writes, p.bytes), (vec![0xC8, 0xC9, 0x15, 0x0C], 2, 4));
        assert!(p.take_data().is_empty());
        // more than the input buffer: the overrun is not stored, and where it was lost is told
        p.receive(&msg(0, &[0x1E]));
        p.receive(&msg(0, &[0x01, 0x40]));
        p.receive(&msg(0, &[0x1E]));
        p.receive(&msg(0, &[&[0x01][..], &[0x40; INPUT_BUFFER + 3][..]].concat()));
        assert_eq!((p.take_data().len(), p.take_lost(), p.exception()), (1 + INPUT_BUFFER, vec![(1 + INPUT_BUFFER, 3)], Some(Exception::Overrun)));
    }

    /// An Activate with nothing waiting, and the wrong one, are the invalid activate exception;
    /// Write Control Data bit 12 resets it, and nothing else runs meanwhile.
    #[test]
    fn exceptions_stand_until_write_control_data_resets_them() {
        let mut p = TwinaxPrinter::new(&TWINAX_PRINTERS[0], 1);
        p.receive(&msg(1, &[0x1E]));
        assert_eq!(p.exception(), Some(Exception::PowerOn), "before Set Mode only Poll, Reset and Set Mode");
        p.receive(&msg(1, &[0x13, 0x00]));
        p.receive(&msg(1, &[0x01, 0x40]));
        assert_eq!(p.exception(), Some(Exception::InvalidActivate));
        p.receive(&msg(1, &[0x1E]));
        p.receive(&msg(1, &[0x01, 0x40]));
        assert!(p.take_data().is_empty(), "no data is accepted with an exception standing");
        p.receive(&msg(1, &[0x05, 0x04]));
        assert_eq!(bytes(p.receive(&msg(1, &[0x10]))), [0x00, 0x10]);
        p.receive(&msg(1, &[0x88]));
        p.receive(&msg(1, &[0x01, 0x40]));
        assert_eq!(p.exception(), Some(Exception::InvalidActivate), "Activate Write after Read Status");
        p.receive(&msg(1, &[0x02]));
        assert_eq!((p.exception(), p.mode()), (Some(Exception::PowerOn), None), "Reset is power on again");
    }
}
