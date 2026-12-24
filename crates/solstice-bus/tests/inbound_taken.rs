//! The guest's response to an inbound record reaches the controller that composed it
//! (`Ioa::inbound_taken`), with the record's buffer as the guest left it -- and, for a record
//! that asks for an answer, the extended status and reply data the guest stored where the
//! record's header and reply-area descriptor pointed.  A controller that does not listen is
//! unaffected.

use std::cell::RefCell;
use std::rc::Rc;

use solstice_bus::ioa::{Answer, Command, InboundRecord, Ioa, Outcome, Taken};
use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::mem::FlatMemory;
use solstice_bus::rrcb::DataIn;
use solstice_bus::sink::{Event, Outbox};
use solstice_bus::wire::{self, VioAddress};
use solstice_bus::{Declared, Iop, SpdBus, Window};

#[derive(Debug, Clone)]
struct Heard {
    conn: u32,
    wire: [u8; 12],
    buffer: Vec<u8>,
    ext: Option<[u8; 16]>,
    reply: Vec<u8>,
}

type Ear = Rc<RefCell<Vec<Heard>>>;

/// Posts one record with a buffer on its first tick (asking for an answer when `ask`);
/// records what it hears back.
struct Speaker {
    say: bool,
    ask: bool,
    heard: Option<Ear>,
}

/// The page the bus's IOMMU window gives the first inbound buffer.
const PAGE: u64 = 0x01f6_0000;

impl Ioa for Speaker {
    fn name(&self) -> String {
        "speaker".into()
    }
    fn accepts(&self, _s: ServiceSelector) -> bool {
        false
    }
    fn command(&mut self, _c: &Command<'_>, _d: &mut DataIn<'_>) -> Outcome {
        Outcome::Complete { status: 0 }
    }
    fn tick(&mut self, _step: u64) -> Vec<InboundRecord> {
        if !std::mem::take(&mut self.say) {
            return Vec::new();
        }
        let mut buffer = vec![0x5a; 0x20];
        let mut answer = None;
        if self.ask {
            buffer[..0x18].fill(0);
            buffer.extend_from_slice(&[0x48, 0x00, 0x01, 0x24, 0, 0, 0, 0]);
            answer = Some(Answer { reply_desc_at: Some(0x20) });
        }
        vec![InboundRecord {
            class: 0xc0,
            mtype: 0x81,
            msgdata: vec![0u8; 12],
            buffer,
            conn: 7,
            why: "a test record".into(),
            spill: Vec::new(),
            from_unit: None,
            answer,
        }]
    }
    fn inbound_taken(&mut self, t: &Taken<'_>) {
        if let Some(h) = &self.heard {
            h.borrow_mut().push(Heard { conn: t.conn, wire: *t.wire, buffer: t.buffer.to_vec(), ext: t.ext, reply: t.reply.to_vec() });
        }
    }
}

fn bus_with(speakers: Vec<Speaker>) -> (SpdBus, FlatMemory, Outbox) {
    let base = 0x2ba6000u64;
    let table = 0x2800000u64;
    let mut mem = FlatMemory::new();
    for i in 0..64u64 {
        mem.place(base + i * 0x40, &[solstice_bus::ring::FREE]);
    }
    mem.place(table + 17 * 8, &[0x00, 0x00, 0x00, 0x00, 0x01, 0xf6, 0x0c, 0x01]);
    mem.place(PAGE, &[0u8; 0x1000]);
    let mut iop = Iop::new(1, solstice_bus::BusUnit::new(1).unwrap(), Declared::new(0, "test"));
    for s in speakers {
        iop.ioas.push(Box::new(s));
    }
    iop.iommu.program(0, Window { table, start: 0, size: 1 });
    // No storage-list exchange here: the unit takes a page of its window.
    iop.storage = solstice_bus::bus::Storage::Scanning;
    iop.ring.program_base(base);
    iop.conns.open(0x0001_c005, ServiceSelector::WORKSTATION, Some(0), 1);
    (SpdBus::new(1).with_unit(iop), mem, Outbox::new())
}

/// The guest's form-0x02 response doorbell: `flags` at wire +2, the exchange id at +4.
fn respond(bus: &mut SpdBus, mem: &mut FlatMemory, sink: &mut Outbox, step: u64, flags: u8, id: u32) {
    let ea = VioAddress::compose(1, wire::reg::DOORBELL);
    bus.store(ea, 0x0600_0000_0000_0002 | (flags as u64) << 8, step, mem, sink);
    bus.store(ea + 8, (id as u64) << 32, step, mem, sink);
}

#[test]
fn the_owner_hears_the_response_with_its_buffer_as_the_guest_left_it() {
    let heard: Ear = Rc::default();
    let quiet = Speaker { say: false, ask: false, heard: None };
    let owner = Speaker { say: true, ask: false, heard: Some(heard.clone()) };
    let (mut bus, mut mem, mut sink) = bus_with(vec![quiet, owner]);
    bus.tick(10, &mut mem, &mut sink);
    assert!(sink.events.iter().any(|e| matches!(e, Event::Posted { kind, .. } if *kind == "inbound")));
    // The guest writes into the page before it responds: the owner sees that.
    mem.place(PAGE + 0x10, &[0x11, 0x22]);
    respond(&mut bus, &mut mem, &mut sink, 20, 0, 0);
    let h = heard.borrow();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].conn, 7);
    assert_eq!(&h[0].wire[..4], &[0x00, 0x00, 0x00, 0x02]);
    assert_eq!(h[0].buffer.len(), 0x20);
    assert_eq!(&h[0].buffer[0x10..0x12], &[0x11, 0x22]);
    assert_eq!((h[0].ext, h[0].reply.len()), (None, 0));
    drop(h);
    // A second response, with nothing posted, reaches no one.
    respond(&mut bus, &mut mem, &mut sink, 30, 0, 0);
    assert_eq!(heard.borrow().len(), 1);
}

#[test]
fn a_record_that_asks_for_an_answer_names_where_it_goes_and_hears_it() {
    let heard: Ear = Rc::default();
    let (mut bus, mut mem, mut sink) = bus_with(vec![Speaker { say: true, ask: true, heard: Some(heard.clone()) }]);
    bus.tick(10, &mut mem, &mut sink);
    // The header names an exchange (+0x0c) and the page's last 16 bytes for the extended
    // status (+0x14); the reply-area descriptor points at +0x800 of the same page.
    let page = mem.snapshot(PAGE, 0x28);
    let id = u32::from_be_bytes(page[0x0c..0x10].try_into().unwrap());
    let ext_at = u32::from_be_bytes(page[0x14..0x18].try_into().unwrap());
    let reply_at = u32::from_be_bytes(page[0x24..0x28].try_into().unwrap());
    assert_ne!(id, 0);
    assert_eq!((ext_at & 0xfff, reply_at & 0xfff), (0xff0, 0x800));
    assert_eq!(ext_at & !0xfff, reply_at & !0xfff);
    assert_eq!(&page[0x20..0x24], &[0x48, 0x00, 0x01, 0x24]);
    // The guest stores its answer there (the system's answer to 0x4c20, an XID3), and
    // responds naming the exchange with the extended-status flag.
    let ext = [0xd3, 0xe2, 0, 0, 0, 0x44, 0x8c, 0x20, 0, 0, 0, 0, 0, 0, 0, 0];
    mem.place(PAGE + 0xff0, &ext);
    mem.place(PAGE + 0x800, &[0x32; 0x44]);
    respond(&mut bus, &mut mem, &mut sink, 20, 0x80, id);
    let h = heard.borrow();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].ext, Some(ext));
    assert_eq!(h[0].reply.len(), 0x124);
    assert_eq!(&h[0].reply[..0x44], &[0x32; 0x44][..]);
    assert_eq!(bus.units[0].counters.taken, 1);
    assert!(sink.halted().is_none());
}

#[test]
fn a_response_without_the_flag_carries_no_extended_status() {
    let heard: Ear = Rc::default();
    let (mut bus, mut mem, mut sink) = bus_with(vec![Speaker { say: true, ask: true, heard: Some(heard.clone()) }]);
    bus.tick(10, &mut mem, &mut sink);
    let id = u32::from_be_bytes(mem.snapshot(PAGE + 0x0c, 4).try_into().unwrap());
    mem.place(PAGE + 0xff0, &[0xee; 16]);
    respond(&mut bus, &mut mem, &mut sink, 20, 0, id);
    assert_eq!(heard.borrow()[0].ext, None);
}

#[test]
fn a_controller_that_does_not_listen_is_unaffected() {
    // The default inbound_taken does nothing: the response is taken and counted as before.
    let (mut bus, mut mem, mut sink) = bus_with(vec![Speaker { say: true, ask: false, heard: None }]);
    bus.tick(10, &mut mem, &mut sink);
    respond(&mut bus, &mut mem, &mut sink, 20, 0x80, 0);
    assert_eq!(bus.units[0].counters.taken, 1);
    assert!(sink.halted().is_none());
}
