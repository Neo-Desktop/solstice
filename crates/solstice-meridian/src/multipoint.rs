//! A multipoint line: one machine line (one pseudowire) with several secondary stations on it,
//! each its own converter.
//!
//! Lines of the configuration that name the same `machine` are the stations of one multipoint
//! line: the machine is its primary and polls each by its address in turn, as an SDLC line with
//! several controllers (`CRTLINSDLC CNN(*MP)`) does.  Each station has its converter, its link on
//! the LAN (its TAP, DLSw or snusnu circuit) and its log; the wire is opened once and shared:
//! - what the machine sends goes to every station's converter, which takes the frames to its own
//!   address (and to all stations) and leaves the rest -- the leads are the line's, every
//!   station's to see;
//! - what a station sends goes on the wire as it sends it; the stations speak one at a time, each
//!   when polled;
//! - the carrier shown the machine (this end's request to send) is up while any station's is.
//!
//! A station whose converter has stopped (its thread gone, or panicked holding the wire) takes
//! no other station with it: the wire is taken back from a panic, and an inbox nobody reads is
//! emptied once it holds [`INBOX_LIMIT`] bytes, its station told the wire started again.

use solstice_host::net::pseudowire::Line;
use solstice_lan_iop::line::{Reader, Record, Signals};
use std::sync::{Arc, Mutex, MutexGuard};

/// The most bytes a station's inbox holds unread.
const INBOX_LIMIT: usize = 1 << 20;

struct Hub {
    wire: Box<dyn Line>,
    /// What has come and each station has not read.
    inboxes: Vec<Vec<u8>>,
    /// A read of the wire said "not there or started again" since the station last read: it is
    /// told once, as a station on its own wire would be.
    unseen: Vec<bool>,
    /// Each station's request to send.
    rts: Vec<bool>,
    /// The most bytes an inbox holds.
    limit: usize,
}

impl Hub {
    fn pump(&mut self) {
        let mut bytes = Vec::new();
        let there = self.wire.read(&mut bytes);
        if !there {
            self.unseen.iter_mut().for_each(|u| *u = true);
        }
        if !bytes.is_empty() {
            for (inbox, unseen) in self.inboxes.iter_mut().zip(&mut self.unseen) {
                if inbox.len() + bytes.len() > self.limit {
                    inbox.clear();
                    *unseen = true;
                }
                inbox.extend_from_slice(&bytes);
            }
        }
    }
}

/// One station's end of the shared wire.
pub struct Station {
    hub: Arc<Mutex<Hub>>,
    index: usize,
}

/// The machine line `wire`, shared by `stations` stations: a handle for each.
pub fn share(wire: Box<dyn Line>, stations: usize) -> Vec<Station> {
    let hub = Arc::new(Mutex::new(Hub {
        wire,
        inboxes: vec![Vec::new(); stations],
        unseen: vec![false; stations],
        rts: vec![false; stations],
        limit: INBOX_LIMIT,
    }));
    (0..stations)
        .map(|index| Station {
            hub: hub.clone(),
            index,
        })
        .collect()
}

impl Station {
    /// The wire, taken back from a station that panicked holding it (what it holds stays
    /// whole: each change to it is one step).
    fn hub(&self) -> MutexGuard<'_, Hub> {
        self.hub.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Line for Station {
    fn read(&mut self, into: &mut Vec<u8>) -> bool {
        let mut hub = self.hub();
        hub.pump();
        into.append(&mut hub.inboxes[self.index]);
        !std::mem::take(&mut hub.unseen[self.index])
    }

    fn write(&mut self, records: &[u8]) -> bool {
        self.hub().wire.write(records)
    }

    /// A station's leads: its request to send, combined with the others'.
    fn write_state(&mut self, state: &[u8]) -> bool {
        let mut reader = Reader::default();
        reader.feed(state);
        let mut hub = self.hub();
        if let Some(Record::Signals(s)) = reader.record() {
            hub.rts[self.index] = s.rts;
        }
        let combined = Signals {
            dtr: true,
            rts: hub.rts.iter().any(|&r| r),
            cts_down: false,
        };
        hub.wire.write_state(&Record::Signals(combined).bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use solstice_host::net::pseudowire::{self, PairEnd};

    /// The two ends of a line: the one the stations share, and the machine's.
    fn pair() -> (Box<dyn Line>, PairEnd) {
        let (a, b) = pseudowire::pair();
        (Box::new(a), b)
    }

    fn wait(mut f: impl FnMut() -> bool) {
        for _ in 0..500 {
            if f() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("not in time");
    }

    #[test]
    fn every_station_hears_the_machine_and_the_carrier_is_up_while_any_sends() {
        let (wire, mut machine) = pair();
        let mut stations = share(wire, 2);
        // the machine sends one frame: both stations have it
        machine.write(&Record::Frame(vec![0x02, 0x11]).bytes());
        for s in &mut stations {
            let mut got = Vec::new();
            wait(|| {
                s.read(&mut got);
                !got.is_empty()
            });
            let mut r = Reader::default();
            r.feed(&got);
            assert_eq!(r.record(), Some(Record::Frame(vec![0x02, 0x11])));
        }
        let leads = |rts| {
            Record::Signals(Signals {
                dtr: true,
                rts,
                cts_down: false,
            })
            .bytes()
        };
        // the leads the machine end has last been sent, once what is in flight has come
        let heard_rts = |machine: &mut PairEnd| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let mut got = Vec::new();
            machine.read(&mut got);
            let mut r = Reader::default();
            r.feed(&got);
            let mut last = None;
            while let Some(rec) = r.record() {
                if let Record::Signals(s) = rec {
                    last = Some(s.rts);
                }
            }
            last.expect("leads heard")
        };
        // station 0 raises, station 1 raises and drops: still up, as station 0 sends
        stations[0].write_state(&leads(true));
        stations[1].write_state(&leads(true));
        stations[1].write_state(&leads(false));
        stations[1].write(&[]);
        assert!(heard_rts(&mut machine));
        stations[0].write_state(&leads(false));
        stations[0].write(&[]);
        assert!(!heard_rts(&mut machine));
    }

    #[test]
    fn a_station_that_panicked_or_stopped_reading_leaves_the_others_their_wire() {
        let (wire, mut machine) = pair();
        let mut stations = share(wire, 2);
        let hub = stations[0].hub.clone();
        let _ = std::thread::spawn(move || {
            let _held = hub.lock().unwrap();
            panic!("a converter fails");
        })
        .join();
        stations[1].hub().limit = 64;
        // station 0 reads no more: its inbox is emptied when full, station 1 has everything
        let mut got = Vec::new();
        let each = Record::Frame(vec![0; 20]).bytes().len();
        for n in 0..8u8 {
            machine.write(&Record::Frame(vec![n; 20]).bytes());
            wait(|| {
                stations[1].read(&mut got);
                got.len() >= (usize::from(n) + 1) * each
            });
        }
        let mut r = Reader::default();
        r.feed(&got);
        for n in 0..8u8 {
            assert_eq!(r.record(), Some(Record::Frame(vec![n; 20])));
        }
        assert!(stations[0].hub().inboxes[0].len() <= 64);
        // what station 0 reads at last starts afresh, and says so
        let mut late = Vec::new();
        assert!(!stations[0].read(&mut late));
    }
}
