//! The outbox and the clock.
//!
//! **The bus never calls up.**  Every effect other than a DMA write is an event
//! the machine drains after the call, and every latency is a deadline in guest
//! STEPS, never wall clock.  That is what keeps the bus testable with no
//! machine, and what keeps a run deterministic.

/// Why the run must stop.  A request we cannot identify, and an unimplemented
/// IOMMU fault, halt rather than being absorbed: a decline is silent and reads
/// exactly like the guest never asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Halt {
    pub what: String,
    /// The wire bytes, so the STOP block names the request rather than the site.
    pub wire: Option<[u8; 12]>,
    pub command: Option<u16>,
    pub block: Vec<u8>,
}

impl Halt {
    pub fn new(what: impl Into<String>) -> Halt {
        Halt { what: what.into(), wire: None, command: None, block: Vec::new() }
    }
}

/// A message we refuse to answer, with the reason.  Counted AND reported: a
/// silent decline turns "the boot stops" into a mystery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decline {
    pub reason: String,
    pub wire: Option<[u8; 12]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Raise the external line with this interrupt source.  The machine owns
    /// the ICP, the XISR and the delivery.
    RaiseExternal { xirr: u32 },
    /// Set `bits` in the bus register the guest reads at effective address `ea`: the bus status
    /// register on a bus time-out.  The machine's direct-store service answers that read, so
    /// the bus hands the bits to it.
    RegisterSet { ea: u64, bits: u64 },
    /// One record reached the ring.  It carries the bytes as written: the host
    /// never needs to read them back, so nothing outside this crate acquires a
    /// reason to name a guest address.
    Posted {
        slot: u64,
        kind: &'static str,
        request_id: u32,
        status: u32,
        record: Vec<u8>,
    },
    Declined(Decline),
    Halt(Halt),
    /// DATA-IN a controller handed the guest: how much, and a digest of it, so
    /// two runs' reply bytes can be compared.
    Filled { code: u16, bytes: u64, digest: u64, head: Vec<u8> },
    /// A line for the trace; the machine decides where it goes.
    Trace(String),
    /// A console event a workstation controller reported; the machine acts on it.
    Console(crate::ioa::ConsoleEvent),
    /// The service processor took the machine on CE message `message`: the run's IPL ends here.
    ServiceProcessorTakes { message: u32, takes: crate::spunit::SpTakes },
    /// A counter the telemetry crate publishes (`ACT|`).
    Metric { id: &'static str, delta: u64 },
    /// What a host debugger's display trace correlates, only while a unit reports it
    /// ([`crate::bus::Iop::provenance`]).
    Provenance(Provenance),
}

/// Where a command's bytes came from and where its answers went, for a host debugger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provenance {
    /// A command taken from the guest: its code, connection, RRCB request id and the bus's
    /// step, the request block, and where each DATA-OUT descriptor's bytes lay.
    Command { code: u16, conn: u32, request_id: u32, step: u64, block: Vec<u8>, sources: Vec<crate::rrcb::DataSource> },
    /// An inbound record posted for connection `conn`: the unit's post number, the ring slot,
    /// the bus's step, and the controller's account of it.
    Inbound { seq: u64, slot: u64, conn: u32, step: u64, why: String },
}

/// Everything the bus wants done, in order.
#[derive(Debug, Default)]
pub struct Outbox {
    pub events: Vec<Event>,
}

impl Outbox {
    pub fn new() -> Self {
        Outbox::default()
    }
    pub fn push(&mut self, e: Event) {
        self.events.push(e);
    }
    pub fn trace(&mut self, s: impl Into<String>) {
        self.events.push(Event::Trace(s.into()));
    }
    /// A controller's note: a trace line or a console event.
    pub fn note(&mut self, n: crate::ioa::Note) {
        match n {
            crate::ioa::Note::Line(s) => self.trace(s),
            crate::ioa::Note::Console(c) => self.push(Event::Console(c)),
        }
    }
    pub fn metric(&mut self, id: &'static str, delta: u64) {
        self.events.push(Event::Metric { id, delta });
    }
    pub fn drain(&mut self) -> Vec<Event> {
        core::mem::take(&mut self.events)
    }
    pub fn halted(&self) -> Option<&Halt> {
        self.events.iter().find_map(|e| match e {
            Event::Halt(h) => Some(h),
            _ => None,
        })
    }
    pub fn declines(&self) -> impl Iterator<Item = &Decline> {
        self.events.iter().filter_map(|e| match e {
            Event::Declined(d) => Some(d),
            _ => None,
        })
    }
}

/// Deadlines in guest steps.  The machine takes the minimum of this and its own
/// and writes it through to the CPU.
///
/// Two kinds: WORK ([`Scheduler::at`]) -- something the bus owes or is in the middle of,
/// which makes the bus busy -- and POLLS ([`Scheduler::at_poll`]) -- a controller looking
/// at something outside the machine (a wire) on the chance it has something.  Both are
/// ticked at ([`Scheduler::next_deadline`]); only work is the bus being busy
/// ([`Scheduler::work_deadline`]), so a poll that recurs for as long as a line is up does not
/// keep the machine's idle throttle off.
#[derive(Debug, Default, Clone)]
pub struct Scheduler {
    next: Option<u64>,
    poll: Option<u64>,
}

impl Scheduler {
    pub fn new() -> Self {
        Scheduler::default()
    }
    pub fn at(&mut self, step: u64) {
        self.next = Some(match self.next {
            Some(n) => n.min(step),
            None => step,
        });
    }
    /// A poll: ticked at, not work.
    pub fn at_poll(&mut self, step: u64) {
        self.poll = Some(self.poll.map_or(step, |n| n.min(step)));
    }
    /// The earliest deadline of either kind: when the bus must be ticked.
    pub fn next_deadline(&self) -> Option<u64> {
        match (self.next, self.poll) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    /// The earliest deadline that is work, not a poll.
    pub fn work_deadline(&self) -> Option<u64> {
        self.next
    }
    pub fn clear(&mut self) {
        self.next = None;
        self.poll = None;
    }
}


// -- the state file (`solstice_formats::state`)
use solstice_formats::state::{Reader, State, StateError, Writer};

solstice_formats::state_struct!(Halt { what, wire, command, block });
solstice_formats::state_struct!(Decline { reason, wire });
solstice_formats::state_struct!(Scheduler { next, poll });

impl State for Event {
    fn put(&self, w: &mut Writer) {
        match self {
            Event::RaiseExternal { xirr } => {
                w.u8(0);
                w.u32(*xirr);
            }
            Event::Posted { slot, kind, request_id, status, record } => {
                w.u8(1);
                w.u64(*slot);
                w.put(kind);
                w.u32(*request_id);
                w.u32(*status);
                w.bytes(record);
            }
            Event::Declined(d) => {
                w.u8(2);
                w.put(d);
            }
            Event::Halt(h) => {
                w.u8(3);
                w.put(h);
            }
            Event::Filled { code, bytes, digest, head } => {
                w.u8(4);
                w.u16(*code);
                w.u64(*bytes);
                w.u64(*digest);
                w.bytes(head);
            }
            Event::Trace(s) => {
                w.u8(5);
                w.str(s);
            }
            Event::Console(c) => {
                w.u8(6);
                w.put(c);
            }
            Event::Metric { id, delta } => {
                w.u8(7);
                w.put(id);
                w.u64(*delta);
            }
            Event::ServiceProcessorTakes { message, takes } => {
                w.u8(8);
                w.u32(*message);
                w.u8(match takes {
                    crate::spunit::SpTakes::PowerOff => 0,
                    crate::spunit::SpTakes::Ipl => 1,
                });
            }
            Event::Provenance(p) => {
                w.u8(9);
                w.put(p);
            }
            Event::RegisterSet { ea, bits } => {
                w.u8(10);
                w.u64(*ea);
                w.u64(*bits);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(match r.u8()? {
            0 => Event::RaiseExternal { xirr: r.u32()? },
            1 => Event::Posted { slot: r.u64()?, kind: r.get()?, request_id: r.u32()?, status: r.u32()?, record: r.bytes()?.to_vec() },
            2 => Event::Declined(r.get()?),
            3 => Event::Halt(r.get()?),
            4 => Event::Filled { code: r.u16()?, bytes: r.u64()?, digest: r.u64()?, head: r.bytes()?.to_vec() },
            5 => Event::Trace(r.str()?),
            6 => Event::Console(r.get()?),
            7 => Event::Metric { id: r.get()?, delta: r.u64()? },
            8 => Event::ServiceProcessorTakes {
                message: r.u32()?,
                takes: match r.u8()? {
                    0 => crate::spunit::SpTakes::PowerOff,
                    1 => crate::spunit::SpTakes::Ipl,
                    _ => return Err(r.error("not a service processor's taking")),
                },
            },
            9 => Event::Provenance(r.get()?),
            10 => Event::RegisterSet { ea: r.u64()?, bits: r.u64()? },
            _ => return Err(r.error("not a bus event")),
        })
    }
}

impl State for Outbox {
    /// The pending events, a host debugger's [`Event::Provenance`] left out: host-only, it is
    /// not machine state, and the saved outbox keeps the shape of state version 2.
    fn put(&self, w: &mut Writer) {
        if self.events.iter().any(|e| matches!(e, Event::Provenance(_))) {
            let kept: Vec<Event> = self.events.iter().filter(|e| !matches!(e, Event::Provenance(_))).cloned().collect();
            w.put(&kept);
        } else {
            w.put(&self.events);
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(Outbox { events: r.get()? })
    }
}

impl State for Provenance {
    fn put(&self, w: &mut Writer) {
        match self {
            Provenance::Command { code, conn, request_id, step, block, sources } => {
                w.u8(0);
                w.u16(*code);
                w.u32(*conn);
                w.u32(*request_id);
                w.u64(*step);
                w.bytes(block);
                w.put(sources);
            }
            Provenance::Inbound { seq, slot, conn, step, why } => {
                w.u8(1);
                w.u64(*seq);
                w.u64(*slot);
                w.u32(*conn);
                w.u64(*step);
                w.str(why);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(match r.u8()? {
            0 => Provenance::Command {
                code: r.u16()?,
                conn: r.u32()?,
                request_id: r.u32()?,
                step: r.u64()?,
                block: r.bytes()?.to_vec(),
                sources: r.get()?,
            },
            1 => Provenance::Inbound { seq: r.u64()?, slot: r.u64()?, conn: r.u32()?, step: r.u64()?, why: r.str()? },
            _ => return Err(r.error("not a provenance event")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scheduler_keeps_the_earliest_deadline() {
        let mut s = Scheduler::new();
        assert_eq!(s.next_deadline(), None);
        s.at(6000);
        s.at(500);
        s.at(9000);
        assert_eq!(s.next_deadline(), Some(500));
        s.clear();
        assert_eq!(s.next_deadline(), None);
    }

    #[test]
    fn a_poll_is_ticked_at_but_is_not_work() {
        let mut s = Scheduler::new();
        s.at_poll(400);
        assert_eq!((s.next_deadline(), s.work_deadline()), (Some(400), None));
        s.at(900);
        s.at_poll(300);
        assert_eq!((s.next_deadline(), s.work_deadline()), (Some(300), Some(900)));
        s.at(100);
        assert_eq!(s.next_deadline(), Some(100));
        s.clear();
        assert_eq!((s.next_deadline(), s.work_deadline()), (None, None));
    }

    #[test]
    fn the_sink_keeps_order_and_finds_a_halt() {
        let mut k = Outbox::new();
        k.trace("one");
        k.push(Event::Halt(Halt::new("undecoded command 0x1234")));
        k.push(Event::RaiseExternal { xirr: 0x100010 });
        assert_eq!(k.events.len(), 3);
        assert!(k.halted().unwrap().what.contains("0x1234"));
        assert_eq!(k.drain().len(), 3);
        assert!(k.halted().is_none());
    }

    /// A pending provenance event is not saved: the saved outbox is byte for byte the one
    /// without it, read back by version 2's decoding.
    #[test]
    fn the_saved_outbox_leaves_provenance_out() {
        let mut with = Outbox::new();
        with.trace("one");
        with.push(Event::Provenance(Provenance::Inbound { seq: 1, slot: 2, conn: 3, step: 4, why: "posted".into() }));
        with.push(Event::RaiseExternal { xirr: 0x100010 });
        let mut without = Outbox::new();
        without.trace("one");
        without.push(Event::RaiseExternal { xirr: 0x100010 });
        let bytes = |o: &Outbox| {
            let mut w = Writer::new();
            o.put(&mut w);
            w.into_bytes()
        };
        assert_eq!(bytes(&with), bytes(&without));
        let saved = bytes(&with);
        let back = Outbox::get(&mut Reader::new(&saved, "outbox")).unwrap();
        assert_eq!(back.events, without.events);
    }
}
