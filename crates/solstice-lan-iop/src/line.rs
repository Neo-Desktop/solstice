//! A communications line as two machines share it (a 2666's, a 6152's): what crosses between
//! the two ends, and how it is written on a byte stream.
//!
//! Two things cross.  Frames, as the line hardware hands them over: address, control and
//! information, without flags, inserted zeros or the frame check (each end's controller makes
//! and takes those).  And the signals each end holds up: data terminal ready and request to
//! send, which each end's card shows as its own far end ([`Signals`]).
//!
//! The records keep the order of the sender's line: frames as they end, signals as they
//! change.  Each end keeps its own time, so only that order crosses; the far end puts a change
//! of signals on its line after the frames ahead of it are in ([`Schedule`]).
//!
//! On a stream a record is one byte of kind, two of length (high byte first) and the rest:
//! kind 1 a frame, kind 2 one byte of signals ([`Signals::byte`]).  A kind not known is
//! passed over by its length.

/// The signals one end of the line holds up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signals {
    /// Data terminal ready.
    pub dtr: bool,
    /// Request to send.
    pub rts: bool,
    /// Clear to send withheld: an end that is a modem can refuse the other end's request to
    /// send (a cable alone gives clear to send back with the request).
    pub cts_down: bool,
}

impl Signals {
    pub fn byte(self) -> u8 {
        u8::from(self.dtr) | u8::from(self.rts) << 1 | u8::from(self.cts_down) << 2
    }
    pub fn from_byte(b: u8) -> Signals {
        Signals { dtr: b & 1 != 0, rts: b & 2 != 0, cts_down: b & 4 != 0 }
    }
}

/// What crosses the line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    Frame(Vec<u8>),
    /// A frame its transmitter goes straight on from into another: the line is not idle
    /// after it.
    Followed(Vec<u8>),
    Signals(Signals),
}

const FRAME: u8 = 1;
const SIGNALS: u8 = 2;
const FOLLOWED: u8 = 3;

/// The longest frame a record carries.
pub const MAX_FRAME: usize = 0xFFFF;

impl Record {
    /// The record as its bytes on the stream; a frame longer than [`MAX_FRAME`] is cut there.
    pub fn bytes(&self) -> Vec<u8> {
        let signals;
        let (kind, rest): (u8, &[u8]) = match self {
            Record::Frame(f) => (FRAME, &f[..f.len().min(MAX_FRAME)]),
            Record::Followed(f) => (FOLLOWED, &f[..f.len().min(MAX_FRAME)]),
            Record::Signals(s) => {
                signals = [s.byte()];
                (SIGNALS, &signals)
            }
        };
        [&[kind][..], &(rest.len() as u16).to_be_bytes(), rest].concat()
    }
}

/// The records out of a stream's bytes, however the stream cuts them.
#[derive(Default)]
pub struct Reader {
    held: Vec<u8>,
}

impl Reader {
    /// More of the stream.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.held.extend_from_slice(bytes);
    }

    /// The next whole record, if the stream has brought one.
    pub fn record(&mut self) -> Option<Record> {
        loop {
            let [kind, high, low, rest @ ..] = &self.held[..] else { return None };
            let len = usize::from(u16::from_be_bytes([*high, *low]));
            if rest.len() < len {
                return None;
            }
            let record = match (*kind, len) {
                (FRAME, _) => Some(Record::Frame(rest[..len].to_vec())),
                (FOLLOWED, _) => Some(Record::Followed(rest[..len].to_vec())),
                (SIGNALS, 1..) => Some(Record::Signals(Signals::from_byte(rest[0]))),
                _ => None,
            };
            self.held.drain(..3 + len);
            if record.is_some() {
                return record;
            }
        }
    }
}

/// The far end's records, put on this end's line in their order: a frame as it comes, and
/// a change of signals only once the frames ahead of it are in.
#[derive(Default)]
pub struct Schedule {
    held: std::collections::VecDeque<Record>,
}

impl Schedule {
    /// A record from the far end.
    pub fn came(&mut self, record: Record) {
        self.held.push_back(record);
    }

    /// The next record to put on the line now: `receiving` says the frames given so far are
    /// still coming in.
    pub fn next(&mut self, receiving: bool) -> Option<Record> {
        if receiving && matches!(self.held.front(), Some(Record::Signals(_))) {
            return None;
        }
        self.held.pop_front()
    }

    /// The far end is gone: nothing it sent is kept.
    pub fn clear(&mut self) {
        self.held.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_of_signals_waits_for_the_frames_ahead_of_it() {
        let down = Signals { dtr: true, rts: false, cts_down: false };
        let mut s = Schedule::default();
        for r in [Record::Frame(vec![0; 500]), Record::Signals(down), Record::Frame(vec![1; 2])] {
            s.came(r);
        }
        assert_eq!(s.next(false), Some(Record::Frame(vec![0; 500])));
        assert_eq!(s.next(true), None, "the frame is still coming in");
        assert_eq!(s.next(false), Some(Record::Signals(down)));
        assert_eq!(s.next(true), Some(Record::Frame(vec![1; 2])), "a frame goes in behind the others");
    }

    #[test]
    fn records_come_out_of_a_stream_cut_anywhere() {
        let records = [Record::Frame(vec![0xFF, 0xBF, 1, 2, 3]), Record::Followed(vec![0xC1, 0x00, 7]), Record::Signals(Signals { dtr: true, rts: false, cts_down: false }), Record::Frame(Vec::new()), Record::Signals(Signals { dtr: true, rts: true, cts_down: true })];
        let mut stream: Vec<u8> = records.iter().flat_map(Record::bytes).collect();
        // a kind this reader does not know, in the middle
        stream.splice(8..8, [9, 0, 2, 0xAA, 0xBB]);
        for cut in 1..7 {
            let mut r = Reader::default();
            let mut got = Vec::new();
            for piece in stream.chunks(cut) {
                r.feed(piece);
                while let Some(record) = r.record() {
                    got.push(record);
                }
            }
            assert_eq!(got, records, "in pieces of {cut}");
        }
    }
}
