//! A command a controller answers later (`Outcome::Pending`): no op-end until the controller
//! hands it back through `Ioa::completions`, then the op-end with its status, blob and DATA-IN;
//! and a controller that completes at once is unaffected.

use solstice_bus::ioa::{Command, Completion, Ioa, Outcome, Reply};
use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::rrcb::DataIn;
use solstice_bus::sink::Event;
use solstice_iop::testing::{block12, Bench, IN};

/// Holds command 0x1111 until it is ticked past step `release`; completes anything else at once.
struct Holder {
    held: Option<u64>,
    release: u64,
    done: Vec<Completion>,
}

impl Ioa for Holder {
    fn name(&self) -> String {
        "holder".into()
    }
    fn accepts(&self, _s: ServiceSelector) -> bool {
        true
    }
    fn command(&mut self, cmd: &Command<'_>, _d: &mut DataIn<'_>) -> Outcome {
        if cmd.code == 0x1111 {
            self.held = Some(42);
            return Outcome::Pending { ticket: 42 };
        }
        Outcome::Complete { status: 0 }
    }
    fn tick(&mut self, step: u64) -> Vec<solstice_bus::ioa::InboundRecord> {
        if step >= self.release {
            if let Some(t) = self.held.take() {
                let mut blob = [0u8; 16];
                blob[6] = 0xcc;
                self.done.push(Completion { ticket: t, status: 0, reply: Some(Reply::Blob(blob)), data_in: vec![9, 8, 7] });
            }
        }
        Vec::new()
    }
    fn next_deadline(&self) -> Option<u64> {
        self.held.map(|_| self.release)
    }
    fn completions(&mut self) -> Vec<Completion> {
        std::mem::take(&mut self.done)
    }
}

#[test]
fn a_held_command_is_answered_when_its_controller_completes_it() {
    let mut b = Bench::new(Box::new(Holder { held: None, release: u64::MAX, done: Vec::new() }));
    let conn = b.open(ServiceSelector::new(0x20, 0x20), 0x0001_c00a);
    // An ordinary command still completes at once.
    assert_eq!(b.ring(conn, &block12(0x2222, 0, 0), &[], &[]).completed(), 0);
    let a = b.ring(conn, &block12(0x1111, 0, 0), &[], &[(IN[0].0, 0x40)]);
    assert!(a.status.is_none() && a.halt.is_none() && a.declines.is_empty(), "no op-end yet");
    assert_eq!(b.bus.units[0].parked(), 1);
    // Owed nothing meanwhile: the bus is not busy on its account.
    assert!(b.bus.next_owed().is_none());
    b.sink.drain();
    let a = b.settle(b.step + 1_000_000);
    assert!(a.status.is_none(), "still held");
}

#[test]
fn the_completion_writes_data_in_and_posts_the_op_end_with_its_blob() {
    let mut b = Bench::new(Box::new(Holder { held: None, release: 0, done: Vec::new() }));
    let conn = b.open(ServiceSelector::new(0x20, 0x20), 0x0001_c00a);
    let a = b.ring(conn, &block12(0x1111, 0, 0), &[], &[(IN[0].0, 0x40)]);
    // Released on the first tick after the doorbell: the settle posts it.
    assert_eq!(a.completed(), 0);
    let rec = a.record.unwrap();
    use solstice_bus::ring::{OFF_REPLY_BLOB, OFF_REPLY_GATE, REPLY_GATE_VAL};
    assert_eq!(rec[OFF_REPLY_GATE], REPLY_GATE_VAL);
    assert_eq!(rec[OFF_REPLY_BLOB + 6], 0xcc);
    assert!(b.sink.events.iter().any(|e| matches!(e, Event::Filled { code: 0x1111, head, .. } if head[..3] == [9, 8, 7])));
    assert_eq!(b.bus.units[0].parked(), 0);
}

#[test]
fn a_held_command_is_dropped_unanswered_when_its_connection_closes() {
    // Held until step 50M: the connection closes long before.
    let mut b = Bench::new(Box::new(Holder { held: None, release: 50_000_000, done: Vec::new() }));
    let conn = b.open(ServiceSelector::new(0x20, 0x20), 0x0001_c00a);
    let a = b.ring(conn, &block12(0x1111, 0, 0), &[], &[(IN[0].0, 0x40)]);
    assert!(a.status.is_none() && a.halt.is_none(), "held");
    assert_eq!(b.bus.units[0].parked(), 1);
    b.close(conn);
    // The close's own op-end is the only thing posted: the held command gets none, and the
    // bus says so.
    assert_eq!(b.bus.units[0].parked(), 0, "gone with its connection");
    assert_eq!(b.sink.events.iter().filter(|e| matches!(e, Event::Posted { kind, .. } if *kind != "suopc")).count(), 1, "the close's op-end alone");
    assert!(b.sink.events.iter().any(|e| matches!(e, Event::Trace(t)
        if t.starts_with(&format!("1 held command(s) on connection {conn} dropped unanswered")))));
    // The controller's completion, when it comes, names nothing: dropped with a trace, no
    // op-end, no halt.
    b.sink.drain();
    let late = b.settle(60_000_000);
    assert!(late.status.is_none() && late.halt.is_none() && late.declines.is_empty(), "{:?} {:?} {:?}", late.status, late.halt, late.declines);
    assert!(b.sink.events.iter().any(|e| matches!(e, Event::Trace(t)
        if t.starts_with("a completion for ticket 42 names no held command"))));
    assert_eq!(b.bus.units[0].parked(), 0);
}
