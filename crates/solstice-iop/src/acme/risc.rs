//! The 2617 LAN IOP on the RISC machine's bus: an IOP of its own beside the IOP the load source
//! is behind (`solstice_bus::bus::CardIop`), its controller this one.
//!
//! The system drives the card as the CISC system does, over its own connections: the IOP's
//! control connection (`0005/0005`) for its Resource Scan Table, its vital product data and the
//! Activate of the LLC program, and connections opened to the activations of the LLC and the
//! MAC.  The port behind them is the CISC machine's ([`AcmePort`]); what differs is the bus.  A
//! request the port sends goes up as an IOP-originated record on the connection it names, an
//! answer the system writes comes back through [`Ioa::inbound_taken`], a command the port holds
//! (a link station's) is answered [`Outcome::Pending`] and completed through
//! [`Ioa::completions`].

use std::collections::BTreeMap;

use solstice_bus::declared::{Declared, STATUS_COMPLETED};
use solstice_bus::ioa::{Command, Completion, InboundRecord, Ioa, Note, Outcome, Taken};
use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::rrcb::DataIn;
use solstice_devices::ethernet::EthernetPort;

use super::port::{AcmePort, CiscCompletion, UpCall, UpKind, UpOn};
use crate::control::{code, IopControlIoa, AUTOSEND_BLOCK_AT};
use crate::lan::{up_record, up_request, WIRE_BACKLOG_MAX};

/// The LID the card's GLD names: the communications IOP's base program, the first load of the
/// m68k IOP family in the licensed internal code's directory.  The modelled card runs no code;
/// the system needs only a LID it has.
pub const CARD_LID: Declared<u32> = Declared::new(
    0xa100_0000,
    "declared — the LID the 2617's GLD names: the m68k communications IOP's base program; the card loads nothing, the system needs a LID its directory holds",
);

/// The card's type in its BUIP, `2617` in EBCDIC: the type the system builds the IOP's
/// hardware object by.
pub const CARD_TYPE: Declared<u32> = Declared::new(
    0xf2f6_f1f7,
    "required — the 2617's type, EBCDIC \"2617\", which its BUIP reports; the system makes the IOP's object by it",
);

/// Guest steps between the port's looks at a quiet wire while a SAP takes frames or a station
/// is up; a look that finds frames looks again at once.
pub const WIRE_LOOK: Declared<u64> = Declared::new(
    20_000,
    "declared — guest steps between the 2617's looks at a quiet wire while a line takes frames",
);

/// What a connection of the card is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Control,
    /// A connection opened to an activation of the port's (the LLC's or the MAC's).
    Port,
}

/// A request up the system has not taken yet: what it is, its block (the answer is matched by
/// it), and the step it may go.
#[derive(Clone, Debug)]
struct Up {
    kind: UpKind,
    block: Vec<u8>,
}

/// The 2617's controller on the RISC bus: its control connection, its port, and the wire.
pub struct Lan2617Ioa {
    card: u8,
    control: IopControlIoa,
    pub port: AcmePort,
    wire: Option<Box<dyn EthernetPort>>,
    conns: BTreeMap<u32, Role>,
    /// Requests up not yet handed to the bus, each with the step it goes at.
    queued: Vec<(u64, InboundRecord, Up)>,
    /// Requests up handed to the bus whose answer the port waits for, each by its connection.
    asked: Vec<(u32, Up)>,
    step: u64,
    next_look: Option<u64>,
    notes: Vec<Note>,
    wire_ended: Option<String>,
    /// Why the wire's link is down, as last looked at; `None` while it is up.
    link_down: Option<String>,
    /// The wire's link has been up since the wire was attached: a link down before it never
    /// was up is not a loss (not saved: the wire is attached again).
    link_seen: bool,
    /// The records the bus holds of the card's, not yet posted, as it last said
    /// ([`Ioa::inbound_queued`]): set before every tick, so not kept in the state.
    bus_queued: usize,
}

impl Lan2617Ioa {
    /// The card at bus card position `card`, its resources `control`'s topology, its adapter's
    /// burned-in address `mac`.
    pub fn new(card: u8, control: IopControlIoa, mac: [u8; 6]) -> Lan2617Ioa {
        Lan2617Ioa {
            card,
            control,
            port: AcmePort::new(mac, super::MEDIA_BYTE.value()),
            wire: None,
            conns: BTreeMap::new(),
            queued: Vec::new(),
            asked: Vec::new(),
            step: 0,
            next_look: None,
            notes: Vec::new(),
            wire_ended: None,
            link_down: None,
            link_seen: false,
            bus_queued: 0,
        }
    }

    pub fn with_wire(mut self, wire: Box<dyn EthernetPort>) -> Lan2617Ioa {
        self.wire = Some(wire);
        self.link_seen = false;
        self
    }

    /// The wire's description, for the end-of-run report.
    pub fn wire_description(&self) -> String {
        let wire = self.wire.as_ref().map_or("no wire".to_string(), |w| w.describe());
        match &self.wire_ended {
            Some(why) => format!("{wire}; its reader ended: {why}"),
            None => wire,
        }
    }

    /// The port's counters for the end-of-run report.
    pub fn report(&self) -> Vec<(&'static str, u64)> {
        let mut r = self.port.report();
        r.push(("wire_ended", u64::from(self.wire_ended.is_some())));
        r.push(("wire_overflowed", self.wire.as_ref().map_or(0, |w| w.overflowed())));
        r
    }

    /// `(frames in, frames out)`, for the panel's LAN meters.
    pub fn frames(&self) -> (u64, u64) {
        (self.port.counts.frames_in, self.port.counts.frames_out)
    }

    /// Whether the port looks at the wire: there is one, and a SAP is open (a remote may call
    /// in on it, its TEST and XID are the port's to answer, its unit data may go up) or a link
    /// station is up.  A line with no SAP open is not looked at.
    fn wire_wanted(&self) -> bool {
        self.wire.is_some() && (!self.port.saps.is_empty() || !self.port.stations.list.is_empty() || self.port.ip.running())
    }

    /// The control connection, once the system has opened it.
    fn control_conn(&self) -> Option<u32> {
        self.conns.iter().find(|(_, r)| **r == Role::Control).map(|(c, _)| *c)
    }

    /// The port's requests up, queued as the bus's records, each on the connection it names:
    /// one that names the control connection before it is open waits.
    fn take_up(&mut self) {
        let control = self.control_conn();
        let (ready, waiting): (Vec<UpCall>, Vec<UpCall>) = std::mem::take(&mut self.port.up).into_iter().partition(|u| !(u.on == UpOn::Control && control.is_none()));
        self.port.up = waiting;
        for u in ready {
            let conn = match u.on {
                UpOn::Control => control.unwrap_or_default(),
                // the system's id of a connection is the card's own on this bus
                UpOn::Llc(c) | UpOn::Mac(c) | UpOn::Conn(c) => c,
            };
            let why = format!("the 2617's {:?}", u.kind);
            let rec = match u.kind {
                UpKind::LlcConfig | UpKind::LowerConfig => up_request(&u.block, &u.data, conn, why, Some(u.data_in)),
                UpKind::ActivateLower => up_request(&u.block, &u.data, conn, why, None),
                UpKind::Station(_) if u.data_in > 0 => up_request(&u.block, &u.data, conn, why, Some(u.data_in)),
                UpKind::Station(_) if is_connect_asked(&u.block) => up_request(&u.block, &u.data, conn, why, None),
                _ => up_record(&u.block, &u.data, conn, why),
            };
            self.queued.push((self.step + u.after, rec, Up { kind: u.kind, block: u.block }));
        }
    }

    /// The IP assist's ARP timer -- a held `0x0710`'s next request (or give-up), a next hop's, an
    /// entry's idle timeout -- looked for at its step, wire or none.
    fn arp_timer(&mut self, step: u64) {
        if let Some(t) = self.port.ip.next_due() {
            self.next_look = Some(self.next_look.map_or(t, |n| n.min(t)).max(step + 1));
        }
    }

    /// The port's notes and its controller's trace into the trace; the frames the system sent
    /// onto the wire; its requests up queued.
    fn drain_port(&mut self, step: u64) {
        let lines = self.port.drain();
        self.notes.extend(lines.into_iter().map(Note::Line));
        for f in std::mem::take(&mut self.port.tx) {
            let p = &mut self.port;
            let Some(w) = self.wire.as_mut() else {
                p.counts.frames_dropped += 1;
                continue;
            };
            match w.send(&f) {
                Ok(()) => {
                    if f.len() >= 14 {
                        p.mib.interface.sent(f.len(), &f[0..6]);
                    }
                    p.counts.frames_out += 1;
                    p.sent(&f, step);
                    self.next_look = Some(step + 1);
                }
                Err(e) => {
                    p.mib.interface.out_discard();
                    p.counts.frames_dropped += 1;
                    self.notes.push(Note::Line(format!("ACME| ! the wire refused a frame of {} bytes: {e}", f.len())));
                }
            }
        }
        let lines = self.port.drain();
        self.notes.extend(lines.into_iter().map(Note::Line));
        self.take_up();
    }

    /// Look at the wire's link, and tell the port of each change.
    fn watch_link(&mut self, step: u64) {
        let Some(w) = self.wire.as_ref() else { return };
        let now = w.link_down();
        if !self.link_seen {
            // as the CISC machine's 2617: no loss before the link was first up
            match &now {
                Some(why) if self.link_down.as_ref() != Some(why) => {
                    self.notes.push(Note::Line(format!("LAN| step {step} the link is not up yet: {why}; the adapter waits for it")));
                }
                Some(_) => {}
                None => {
                    self.link_seen = true;
                    if self.link_down.is_some() {
                        self.notes.push(Note::Line(format!("LAN| step {step} the link is up")));
                    }
                    if self.port.link_down {
                        self.port.link_changed(false, step);
                    }
                }
            }
            self.link_down = now;
            return;
        }
        if now == self.link_down {
            return;
        }
        self.notes.push(Note::Line(match &now {
            Some(why) => format!("LAN| ! step {step} the link is down: {why}"),
            None => format!("LAN| step {step} the link is up again"),
        }));
        self.port.link_changed(now.is_some(), step);
        self.link_down = now;
    }

    /// The frames the wire delivered, to the port; whether any came.  Never so many that the
    /// card and the bus would hold more than [`WIRE_BACKLOG_MAX`] records the guest has not
    /// taken: past that the frames wait in the host's bounded queue, as the RISC port leaves
    /// them.
    fn look(&mut self, step: u64) -> bool {
        let Some(w) = self.wire.as_mut() else { return false };
        self.port.counts.looks += 1;
        let mut any = false;
        while self.queued.len() + self.port.up.len() + self.bus_queued < WIRE_BACKLOG_MAX.value() {
            let Some(f) = w.recv() else { break };
            any = true;
            self.port.receive(&f, step);
        }
        self.port.counts.looks_active += u64::from(any);
        if self.wire_ended.is_none() {
            if let Some(why) = w.ended() {
                self.notes.push(Note::Line(format!("LAN| ! step {step} the wire's reader ended: {why}: no frame arrives from it now ({})", w.describe())));
                self.wire_ended = Some(why);
            }
        }
        any
    }
}

/// A link station's request the system answers without data: the port's ask to connect
/// (`0x4d00`).
fn is_connect_asked(block: &[u8]) -> bool {
    block.get(2..4) == Some(&crate::lan::stations::CONNECT_ASKED.value().to_be_bytes()[..])
}

impl Ioa for Lan2617Ioa {
    /// The control connection's state, the port's, the card's connections and its requests up;
    /// the wire is the host's and is attached again.
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        let mut sub = solstice_formats::state::Writer::new();
        self.control.save_state(&mut sub)?;
        w.bytes(&sub.into_bytes());
        w.put(&self.port);
        w.put(&self.conns);
        w.put(&self.queued);
        w.put(&self.asked);
        w.u64(self.step);
        w.put(&self.next_look);
        w.put(&self.wire_ended);
        w.put(&self.link_down);
        Ok(())
    }

    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let control = r.bytes()?;
        self.control.load_state(&mut solstice_formats::state::Reader::new(control, "the 2617's control connection"))?;
        self.port = r.get()?;
        self.conns = r.get()?;
        self.queued = r.get()?;
        self.asked = r.get()?;
        self.step = r.u64()?;
        self.next_look = r.get()?;
        self.wire_ended = r.get()?;
        self.link_down = r.get()?;
        Ok(())
    }

    fn name(&self) -> String {
        format!("2617 LAN IOP (card {})", self.card)
    }

    fn card(&self) -> Option<u8> {
        Some(self.card)
    }

    fn accepts(&self, selector: ServiceSelector) -> bool {
        selector == ServiceSelector::IOP_CONTROL
    }

    /// The card's own connection, and every connection opened to an activation the port gave.
    fn accepts_open(&self, selector: ServiceSelector, activation: u32) -> bool {
        self.accepts(selector) || self.port.activation.as_ref().is_some_and(|(id, _)| *id == activation) || self.port.mac_activation.as_ref().is_some_and(|(id, _)| *id == activation)
    }

    fn activation_opened(&mut self, conn: u32, selector: ServiceSelector, activation: u32, step: u64) {
        self.step = step;
        self.conns.insert(conn, Role::Port);
        if let Err(why) = self.port.connection_opened(conn, conn, activation, selector.service, step, 0) {
            self.notes.push(Note::Line(format!("ACME| ! step {step} connection {conn} to activation {activation:#010x}: {why}")));
        }
        self.drain_port(step);
    }

    fn connection_opened(&mut self, conn: u32, selector: ServiceSelector, unit: Option<u16>) -> Option<String> {
        self.conns.insert(conn, Role::Control);
        let note = self.control.connection_opened(conn, selector, unit);
        // a request that waited for the control connection goes now
        self.take_up();
        note
    }

    fn connection_closed(&mut self, conn: u32) {
        // the bus drops the commands held on it; those on the card's other connections are the
        // port's to complete
        self.port.ip.connection_closed(conn);
        match self.conns.remove(&conn) {
            Some(Role::Port) if self.port.llc_conn.is_some_and(|(c, _)| c == conn) => {
                self.port.llc_closed(self.step);
                self.drain_port(self.step);
            }
            Some(Role::Control) => self.control.connection_closed(conn),
            _ => {}
        }
        // the requests up on it, queued or handed to the bus, are no longer answered
        self.queued.retain(|(_, r, _)| r.conn != conn);
        self.asked.retain(|(c, _)| *c != conn);
    }

    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.step = cmd.step;
        let o = match self.conns.get(&cmd.conn) {
            Some(Role::Control) if cmd.code == code::ACTIVATE => self.port.activate(cmd),
            Some(Role::Control) if cmd.code == code::DEACTIVATE => {
                self.port.deactivate(cmd.step);
                Outcome::Complete { status: STATUS_COMPLETED.value() }
            }
            Some(Role::Control) => self.control.command(cmd, data_in),
            Some(Role::Port) => self.port.command(cmd, data_in),
            None => Outcome::Halt(format!("the 2617: a command on connection {}, which it did not open: {}", cmd.conn, cmd.dump())),
        };
        self.drain_port(cmd.step);
        self.arp_timer(cmd.step);
        o
    }

    fn tick(&mut self, step: u64) -> Vec<InboundRecord> {
        self.step = step;
        self.watch_link(step);
        let any = self.wire_wanted() && self.look(step);
        self.port.tick(step);
        self.drain_port(step);
        self.next_look = self.wire_wanted().then(|| step + if any { 1 } else { WIRE_LOOK.value() });
        self.arp_timer(step);
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.queued).into_iter().partition(|(at, _, _)| *at <= step);
        self.queued = later;
        let mut out = Vec::new();
        for (_, rec, up) in due {
            self.asked.push((rec.conn, up));
            out.push(rec);
        }
        out
    }

    fn next_deadline(&self) -> Option<u64> {
        self.queued.iter().map(|(at, _, _)| *at).min()
    }

    fn next_poll(&self) -> Option<u64> {
        self.next_look
    }

    fn inbound_queued(&mut self, queued: usize) {
        self.bus_queued = queued;
    }

    fn completions(&mut self) -> Vec<Completion> {
        self.port.completions()
    }

    /// The system's answer to a request up, to the port: matched by the request's block.
    fn inbound_taken(&mut self, t: &Taken<'_>) {
        self.step = t.step;
        let at = AUTOSEND_BLOCK_AT;
        let len = t.buffer.get(at..at + 2).map_or(0, |h| u16::from_be_bytes([h[0], h[1]]) as usize);
        let block = t.buffer.get(at..at + len).unwrap_or(&[]);
        let Some(i) = self.asked.iter().position(|(_, u)| u.block == block) else {
            return;
        };
        let (_, up) = self.asked.remove(i);
        let c = CiscCompletion { wire: *t.wire, reply: t.ext.map_or(Vec::new(), |e| e.to_vec()), data_in: t.reply.to_vec() };
        match up.kind {
            UpKind::Station(conn) => self.port.station_answered(conn, &up.block, &c, t.step),
            kind => self.port.config_answered(kind, &c, t.step),
        }
        self.drain_port(t.step);
    }

    fn drain_notes(&mut self) -> Vec<Note> {
        let mut v = self.control.drain_notes();
        v.append(&mut self.notes);
        v
    }
}

// -- the state file (`solstice_formats::state`)
solstice_formats::state_enum!(Role { Control, Port });
solstice_formats::state_struct!(Up { kind, block });

#[cfg(test)]
mod hostile;
#[cfg(test)]
mod stations;

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::declarations::{Resource, Topology};
    use crate::testing::{Bench, IN};
    use solstice_bus::sink::Event;
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::super::port::{ACTIVATION_ID, LINK_FAILED, MAC_ACTIVATION_ID, MAC_OPERATIONAL, SAP_ENTRY_LEN};
    use super::super::{ETHERNET_MAC_PROGRAM, LLC_PROGRAM};

    pub(crate) const MAC: [u8; 6] = [0x02, 0x04, 0xac, 0x03, 0x26, 0x17];
    /// The Activate's DATA-OUT, the line's name and 12 bytes.
    const NAME: [u8; 20] = [0xc5, 0xe3, 0xc8, 0xd3, 0xd3, 0xc3, 0xc1, 0xc5, 0x00, 0x4d, 0xa6, 0x00, 0, 0, 1, 1, 0, 0, 0, 0];
    /// The selectors of the connections the system opens to the port's activations: the LLC's
    /// function (1/1) and data (80/80) connections, the MAC's data connection (3/3).
    pub(crate) const LLC_FUNCTION: ServiceSelector = ServiceSelector::new(0x01, 0x01);
    pub(crate) const LLC_DATA: ServiceSelector = ServiceSelector::new(0x80, 0x80);
    pub(crate) const MAC_DATA: ServiceSelector = ServiceSelector::new(0x03, 0x03);

    /// The card on the bench: the bench's IOP is its own, so the card is presented as the IOP's
    /// controller (the bus's routing to an IOP of its own is the bus's tests').
    struct OnBench(Rc<RefCell<Lan2617Ioa>>);

    impl Ioa for OnBench {
        fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
            self.0.borrow().save_state(w)
        }
        fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
            self.0.borrow_mut().load_state(r)
        }
        fn name(&self) -> String {
            self.0.borrow().name()
        }
        fn accepts(&self, selector: ServiceSelector) -> bool {
            self.0.borrow().accepts(selector)
        }
        fn accepts_open(&self, selector: ServiceSelector, activation: u32) -> bool {
            self.0.borrow().accepts_open(selector, activation)
        }
        fn activation_opened(&mut self, conn: u32, selector: ServiceSelector, activation: u32, step: u64) {
            self.0.borrow_mut().activation_opened(conn, selector, activation, step)
        }
        fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
            self.0.borrow_mut().command(cmd, data_in)
        }
        fn tick(&mut self, step: u64) -> Vec<InboundRecord> {
            self.0.borrow_mut().tick(step)
        }
        fn next_deadline(&self) -> Option<u64> {
            self.0.borrow().next_deadline()
        }
        fn next_poll(&self) -> Option<u64> {
            self.0.borrow().next_poll()
        }
        fn inbound_queued(&mut self, queued: usize) {
            self.0.borrow_mut().inbound_queued(queued)
        }
        fn connection_opened(&mut self, conn: u32, selector: ServiceSelector, unit: Option<u16>) -> Option<String> {
            self.0.borrow_mut().connection_opened(conn, selector, unit)
        }
        fn connection_closed(&mut self, conn: u32) {
            self.0.borrow_mut().connection_closed(conn)
        }
        fn completions(&mut self) -> Vec<Completion> {
            self.0.borrow_mut().completions()
        }
        fn inbound_taken(&mut self, taken: &Taken<'_>) {
            self.0.borrow_mut().inbound_taken(taken)
        }
        fn drain_notes(&mut self) -> Vec<Note> {
            self.0.borrow_mut().drain_notes()
        }
    }

    /// The LLC's configuration as the system answers it, naming the MAC below it.
    pub(crate) fn llc_config() -> Vec<u8> {
        let mut d = vec![0u8; 0x100];
        d[0x1e..0x20].copy_from_slice(&16u16.to_be_bytes());
        d[0x20..0x28].copy_from_slice(&[0xc5, 0xe3, 0xc8, 0xd4, 0xc1, 0xc3, 0xc1, 0xc5]);
        d[0x28..0x30].copy_from_slice(&[0x00, 0x4d, 0xa6, 0x00, 0, 0, 1, 1]);
        d
    }

    /// An Activate of `program`.
    fn activate_block(program: u32) -> Vec<u8> {
        let mut b = vec![0u8; 0x2c];
        b[0..2].copy_from_slice(&0x2cu16.to_be_bytes());
        b[2..4].copy_from_slice(&code::ACTIVATE.to_be_bytes());
        b[4] = 0x40;
        b[6..8].copy_from_slice(&0x14u16.to_be_bytes());
        b[0x18..0x1c].copy_from_slice(&program.to_be_bytes());
        b[0x24..0x28].copy_from_slice(&program.to_be_bytes());
        b
    }

    /// The bench with the card on it and its control connection open: the bench, the wire, the
    /// card, the control connection.
    pub(crate) fn card() -> (Bench, solstice_devices::FakePort, Rc<RefCell<Lan2617Ioa>>, u32) {
        let control = IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_FFFF, "2617", "001", "")]));
        let wire = solstice_devices::FakePort::new();
        let lan = Rc::new(RefCell::new(Lan2617Ioa::new(3, control, MAC).with_wire(Box::new(wire.clone()))));
        let mut b = Bench::new(Box::new(OnBench(lan.clone())));
        b.bus.units[0].ioas.push(Box::new(solstice_bus::ioa::LastResortIoa));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        (b, wire, lan, c)
    }

    /// Let the bench's clock run `steps` past its last exchange, the system answering what the
    /// card asks with the bench's queued answers.
    pub(crate) fn run(b: &mut Bench, steps: u64) {
        for _ in 0..4 {
            b.step += steps / 4 + 1;
            let at = b.step;
            b.settle(at);
        }
    }

    /// The line varied on as the RISC system does it: the MAC activated, then the LLC, their
    /// configurations answered, and the LLC's function and data connections and the MAC's data
    /// connection opened.  The bench, the wire, the card, the LLC's data connection.
    pub(crate) fn line_up() -> (Bench, solstice_devices::FakePort, Rc<RefCell<Lan2617Ioa>>, u32) {
        line_up_with(vec![0u8; 0x76])
    }

    /// [`line_up`] with the MAC's configuration `mac_config`.
    pub(crate) fn line_up_with(mac_config: Vec<u8>) -> (Bench, solstice_devices::FakePort, Rc<RefCell<Lan2617Ioa>>, u32) {
        let (mut b, wire, lan, c) = card();
        let mac_name: Vec<u8> = llc_config()[0x20..0x30].iter().copied().chain([0u8; 4]).collect();
        b.answers.push_back(([0; 16], mac_config));
        assert_eq!(b.ring(c, &activate_block(ETHERNET_MAC_PROGRAM), &mac_name, &[]).completed(), 0x0100_0000);
        run(&mut b, 1_000);
        b.answers.push_back(([0; 16], llc_config()));
        assert_eq!(b.ring(c, &activate_block(LLC_PROGRAM), &NAME, &[]).completed(), 0x0100_0000);
        run(&mut b, 1_000);
        assert!(lan.borrow().port.mac_config.is_some() && lan.borrow().port.llc_config.is_some(), "{:?}", lan.borrow().port.notes);
        b.open_to(LLC_FUNCTION, ACTIVATION_ID.value(), 0x0001_c008);
        let llc = b.open_to(LLC_DATA, ACTIVATION_ID.value(), 0x0001_c00a);
        b.open_to(MAC_DATA, MAC_ACTIVATION_ID.value(), 0x0001_c00c);
        run(&mut b, 10_000);
        (b, wire, lan, llc)
    }

    /// The SAPs a vary-on opens (`0x0c0d`): each `(sap, type, flags)`, correlators from 1.
    pub(crate) fn open_saps(b: &mut Bench, llc: u32, saps: &[(u8, u8, u16)]) -> u32 {
        let d: Vec<u8> = saps
            .iter()
            .enumerate()
            .flat_map(|(i, &(sap, kind, flags))| {
                let mut e = vec![0u8; SAP_ENTRY_LEN];
                e[0] = sap;
                e[1] = kind;
                e[2..4].copy_from_slice(&flags.to_be_bytes());
                e[4..8].copy_from_slice(&(i as u32 + 1).to_be_bytes());
                e
            })
            .collect();
        let mut blk = vec![0u8; 0x28];
        blk[0..4].copy_from_slice(&[0x00, 0x28, 0x0c, 0x0d]);
        blk[4..6].copy_from_slice(&(d.len() as u16).to_be_bytes());
        blk[6..8].copy_from_slice(&(saps.len() as u16).to_be_bytes());
        b.ring(llc, &blk, &d, &[(IN[0].0, 0x12c)]).completed()
    }

    /// A command's block: `+4 u16` the DATA-OUT length, `+6 u16` the count.
    pub(crate) fn counted(code: u16, len: usize, count: u16) -> Vec<u8> {
        let mut blk = vec![0u8; 8];
        blk[0..2].copy_from_slice(&8u16.to_be_bytes());
        blk[2..4].copy_from_slice(&code.to_be_bytes());
        blk[4..6].copy_from_slice(&(len as u16).to_be_bytes());
        blk[6..8].copy_from_slice(&count.to_be_bytes());
        blk
    }

    /// The SAPs a V3R2 vary-on opens: 04 for LLC type 2 (taking calls), 12, AA, C8 and 00.
    pub(crate) const VARY_ON_SAPS: [(u8, u8, u16); 5] = [(0x04, 0x03, 0x0140), (0x12, 0x01, 0), (0xaa, 0x01, 0), (0xc8, 0x01, 0x0220), (0x00, 0x01, 0x0300)];

    /// STRTCP's `0x0c0f`: SAPs AA and 00 registered for unit data (`reg`, 0xa0) or not (0x20)
    /// on the connection it comes on.
    pub(crate) fn register_ip_saps(b: &mut Bench, llc: u32, reg: u8) -> u32 {
        let entry = |sap: u8| {
            let mut e = vec![0u8; SAP_ENTRY_LEN];
            e[0] = 0x80;
            e[3] = reg;
            e[4..8].copy_from_slice(&(0xe2c1_d700u32 | sap as u32).to_be_bytes());
            e
        };
        let d = [entry(0xaa), entry(0x00)].concat();
        b.ring(llc, &counted(0x0c0f, d.len(), 2), &d, &[(IN[0].0, 0x100)]).completed()
    }

    /// One `0x0700` parameter.
    pub(crate) fn tlv(t: u16, v: &[u8]) -> Vec<u8> {
        [&(v.len() as u16).to_be_bytes()[..], &t.to_be_bytes()[..], v].concat()
    }

    /// STRTCP's `0x0700`: the IP assist on for `addr`/24, every checksum filled in.
    pub(crate) fn strtcp(b: &mut Bench, llc: u32, addr: [u8; 4]) -> u32 {
        let d = [
            tlv(0x00ff, &[0, 0]),
            tlv(0x0301, &[0, 1]),
            tlv(0x0302, &[0, 1]),
            tlv(0x0304, &[0, 1]),
            tlv(0x0501, &[0, 1]),
            tlv(0x0601, &[0, 1]),
            tlv(0x0309, &[addr[0], addr[1], addr[2], addr[3], 255, 255, 255, 0]),
        ]
        .concat();
        b.ring(llc, &counted(0x0700, d.len(), 7), &d, &[]).completed()
    }

    /// The block of a record the card handed the bus.
    pub(crate) fn block_of(r: &InboundRecord) -> &[u8] {
        let at = AUTOSEND_BLOCK_AT;
        let n = u16::from_be_bytes([r.buffer[at], r.buffer[at + 1]]) as usize;
        &r.buffer[at..at + n]
    }

    /// A frame for the port from `src`, type `tl`, `body` after it.
    pub(crate) fn frame(dst: [u8; 6], src: [u8; 6], tl: u16, body: &[u8]) -> Vec<u8> {
        [&dst[..], &src[..], &tl.to_be_bytes()[..], body].concat()
    }

    const HOST: [u8; 6] = [0x02, 0x00, 0x0a, 0x63, 0x00, 0x01];

    #[test]
    fn the_card_takes_the_opens_to_its_activations_and_no_other() {
        let (_b, _wire, lan, _llc) = line_up();
        let c = lan.borrow();
        assert!(c.accepts(ServiceSelector::IOP_CONTROL));
        assert!(c.accepts_open(LLC_DATA, ACTIVATION_ID.value()) && c.accepts_open(MAC_DATA, MAC_ACTIVATION_ID.value()));
        assert!(!c.accepts_open(LLC_DATA, 0x0001_0009), "an activation the card did not give");
        assert!(!c.accepts(LLC_DATA), "a connection that names no activation of its");
        let fresh = Lan2617Ioa::new(3, IopControlIoa::new(Topology::new(Vec::new())), MAC);
        assert!(!fresh.accepts_open(LLC_DATA, ACTIVATION_ID.value()), "nothing activated yet");
        assert_eq!((fresh.card(), fresh.name()), (Some(3), "2617 LAN IOP (card 3)".to_string()));
    }

    /// The port's status is due a while after the open; a connection closed before then takes
    /// it with it, and the bus is handed nothing for a connection that is gone.
    #[test]
    fn records_queued_for_a_connection_that_closes_are_not_posted() {
        let (_b, _wire, lan, _llc) = line_up();
        let mut c = lan.borrow_mut();
        c.activation_opened(40, LLC_DATA, ACTIVATION_ID.value(), 1_000);
        c.activation_opened(41, MAC_DATA, MAC_ACTIVATION_ID.value(), 1_000);
        assert!(c.next_deadline().is_some(), "the statuses wait for their step");
        c.connection_closed(40);
        c.connection_closed(41);
        assert_eq!(c.next_deadline(), None);
        assert!(c.tick(10_000_000).iter().all(|r| r.conn != 40 && r.conn != 41));
    }

    #[test]
    fn an_answer_the_system_offers_too_little_data_in_for_halts_and_changes_nothing() {
        let (mut b, _wire, lan, llc) = line_up();
        let mut e = vec![0u8; SAP_ENTRY_LEN];
        e[..8].copy_from_slice(&[0x04, 0x03, 0x01, 0x40, 0, 0, 0, 1]);
        let a = b.ring(llc, &counted(0x0c0d, e.len(), 1), &e, &[(IN[0].0, 4)]);
        assert!(a.halted().contains("0x0c0d") && a.halted().contains("DATA-IN"), "{}", a.halted());
        assert!(lan.borrow().port.saps.is_empty());
    }

    /// A line with no SAP open is not looked at; once the vary-on opens its SAPs it is (before
    /// STRTCP registers any for unit data): a remote may call in, and TEST and XID are the
    /// port's to answer.
    #[test]
    fn a_line_with_no_sap_open_is_not_looked_at_and_one_with_its_saps_is() {
        let (mut b, wire, lan, llc) = line_up();
        assert_eq!(lan.borrow().next_poll(), None, "no SAP open");
        wire.deliver(frame(MAC, HOST, 0x0806, &[0; 28]));
        run(&mut b, 1_000_000);
        assert_eq!(wire.inbound.borrow().len(), 1, "the frame waits on the wire");
        assert_eq!(lan.borrow().port.counts.looks, 0);
        open_saps(&mut b, llc, &VARY_ON_SAPS);
        assert!(lan.borrow().next_poll().is_some(), "the vary-on's SAPs open, none registered");
        run(&mut b, 2 * WIRE_LOOK.value());
        assert!(wire.inbound.borrow().is_empty());
        // a TEST to SAP 04 is answered
        wire.deliver(frame(MAC, HOST, 4, &[0x04, 0x04, 0xf3, 0x61]));
        run(&mut b, 2 * WIRE_LOOK.value());
        assert_eq!(&wire.sent.borrow().last().expect("the TEST response")[14..18], &[0x04, 0x05, 0xf3, 0x61]);
        // and a card with no wire never is
        let mut bare = Lan2617Ioa::new(3, IopControlIoa::new(Topology::new(Vec::new())), MAC);
        bare.port.saps = lan.borrow().port.saps.clone();
        bare.tick(1);
        assert_eq!(bare.next_poll(), None);
    }

    /// The RISC system's MAC configuration names the line's group addresses as V3R2's does
    /// (`+0x09` the count, `+0x0a` on; its `+0x08` is 0): unit data to a group the line joined
    /// goes up, to another group it is ignored.
    #[test]
    fn frames_to_the_lines_group_addresses_are_taken_and_other_groups_are_not() {
        let group = [0x03, 0, 0, 0, 0, 0x01];
        let mut cfg = vec![0u8; 0x76];
        cfg[0x09] = 1;
        cfg[0x0a..0x10].copy_from_slice(&group);
        let (mut b, wire, lan, llc) = line_up_with(cfg);
        assert_eq!(lan.borrow().port.groups(), vec![group]);
        open_saps(&mut b, llc, &VARY_ON_SAPS);
        register_ip_saps(&mut b, llc, 0xa0);
        let seen = |lan: &Rc<RefCell<Lan2617Ioa>>| {
            let c = &lan.borrow().port;
            (c.mib.interface.in_nucast, c.counts.frames_ignored, c.counts.frames_discarded)
        };
        wire.deliver(frame(group, HOST, 0x80d5, &[0x22; 46]));
        run(&mut b, 2 * WIRE_LOOK.value());
        assert_eq!(seen(&lan), (1, 0, 0), "the line's group: taken, up as unit data");
        wire.deliver(frame([0x03, 0, 0, 0, 0, 0x02], HOST, 0x80d5, &[0x22; 46]));
        run(&mut b, 2 * WIRE_LOOK.value());
        assert_eq!(seen(&lan), (1, 1, 0), "another group: ignored");
    }

    #[test]
    fn a_quiet_line_is_looked_at_every_interval_and_flowing_traffic_at_once() {
        let (mut b, wire, lan, llc) = line_up();
        open_saps(&mut b, llc, &VARY_ON_SAPS);
        register_ip_saps(&mut b, llc, 0xa0);
        let at = b.step + 7;
        let mut c = lan.borrow_mut();
        c.tick(at);
        let looks = c.port.counts.looks;
        assert_eq!(c.next_poll(), Some(at + WIRE_LOOK.value()), "a quiet line: the next look an interval on");
        wire.deliver(frame(MAC, HOST, 0x0806, &[0; 28]));
        c.tick(at + 10);
        assert_eq!(c.next_poll(), Some(at + 11), "a look that found frames looks again at once");
        assert_eq!((c.port.counts.looks - looks, c.port.counts.looks_active), (1, 1));
        c.tick(at + 11);
        assert_eq!(c.next_poll(), Some(at + 11 + WIRE_LOOK.value()));
        drop(c);
        // a look is no work the bus owes: a quiet line leaves it idle
        run(&mut b, 4 * WIRE_LOOK.value());
        let step = b.step;
        assert!(!b.bus.busy(step + 1_000_000, 1_000), "a line up and quiet leaves the bus not busy");
    }

    #[test]
    fn the_frames_the_system_sends_go_onto_the_wire_and_one_the_wire_refuses_is_counted() {
        let (mut b, wire, lan, llc) = line_up();
        open_saps(&mut b, llc, &VARY_ON_SAPS);
        // unit data on the type user: an ARP request, Ethernet II
        let mut e = vec![0u8; super::super::port::UNIT_DATA_ENTRY_LEN];
        e[0..4].copy_from_slice(&[0x00, 0x1a, 0x0d, 0x11]);
        e[4..6].copy_from_slice(&30u16.to_be_bytes());
        e[8..12].copy_from_slice(&0xe2c1_d700u32.to_be_bytes());
        e[0x0c..0x12].copy_from_slice(&[0xff; 6]);
        let d = [&[0x08, 0x06][..], &[0x11; 28][..]].concat();
        assert_eq!(b.ring(llc, &e, &d, &[]).completed(), 0);
        let sent = wire.sent.borrow().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(&sent[0][..14], &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, MAC[0], MAC[1], MAC[2], MAC[3], MAC[4], MAC[5], 0x08, 0x06]);
        assert_eq!(lan.borrow().port.counts.frames_out, 1);
        let i = lan.borrow().port.mib.interface;
        assert_eq!((i.out_octets, i.out_nucast), (42, 1), "the interface counts it out as the wire took it");
        // the cable pulled: the wire refuses the next, the port counts it dropped
        wire.link(Some("the cable is out"));
        assert_eq!(b.ring(llc, &e, &d, &[]).completed(), 0, "the send completes; the wire's refusal is the port's");
        let p = &lan.borrow().port;
        assert_eq!((p.counts.frames_out, p.counts.frames_dropped, p.mib.interface.out_discards), (1, 1, 1));
        assert_eq!(wire.sent.borrow().len(), 1);
    }

    /// A card with no wire sends nothing and counts what the system sent as dropped.
    #[test]
    fn with_no_wire_the_frames_the_system_sends_are_dropped_and_counted() {
        let mut c = Lan2617Ioa::new(3, IopControlIoa::new(Topology::new(Vec::new())), MAC);
        c.port.tx.push(frame([0xff; 6], MAC, 0x0806, &[0; 46]));
        c.tick(1);
        assert_eq!((c.port.counts.frames_out, c.port.counts.frames_dropped), (0, 1));
        assert_eq!(c.wire_description(), "no wire");
    }

    /// The link watched at each tick: down, the adapter fails on the MAC's data connection,
    /// once; back up, the card says nothing (the system's recovery opens the line again and the
    /// opens are answered as the link is).
    #[test]
    fn the_link_going_down_fails_the_adapter_on_the_macs_data_connection_once() {
        let (b, wire, lan, _llc) = line_up();
        let mac_conn = lan.borrow().port.mac_conn.expect("the MAC's data connection").1;
        let at = b.step + 1;
        wire.link(Some("the cable is out"));
        let mut c = lan.borrow_mut();
        let out = c.tick(at);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].conn, mac_conn);
        assert_eq!(&block_of(&out[0])[0x0c..0x10], &LINK_FAILED.value().to_be_bytes());
        assert!(c.port.restarting);
        assert!(c.tick(at + 1).is_empty(), "said once");
        let notes: Vec<String> = c.drain_notes().into_iter().map(|n| format!("{n:?}")).collect();
        assert!(notes.iter().any(|n| n.contains("the link is down: the cable is out")), "{notes:?}");
        wire.link(None);
        assert!(c.tick(at + 2).is_empty(), "the card says nothing of the link coming back");
        assert!(!c.port.link_down);
        // the recovery's open of the MAC's data connection finds it operational again
        c.activation_opened(50, MAC_DATA, MAC_ACTIVATION_ID.value(), at + 3);
        let out = c.tick(at + 3 + super::super::port::STATUS_AFTER.value());
        assert_eq!(out.iter().map(|r| block_of(r)[0x0c..0x10].to_vec()).collect::<Vec<_>>(), [MAC_OPERATIONAL.value().to_be_bytes().to_vec()]);
    }

    /// A link down when the wire is attached is no loss: the card waits for it and fails
    /// nothing; once the link has been up, its loss fails the adapter as before.
    #[test]
    fn a_link_not_up_at_the_attach_fails_nothing_until_it_was_up() {
        let (b, wire, lan, _llc) = line_up();
        let at = b.step + 1;
        let mut c = lan.borrow_mut();
        // the wire attached again with its link down (a resume onto a bridge port not up yet)
        c.link_seen = false;
        c.link_down = None;
        wire.link(Some("its bridge port is disabled (the bridge is down)"));
        assert!(c.tick(at).is_empty());
        assert!(c.tick(at + 1).is_empty());
        assert!(!c.port.link_down && !c.port.restarting);
        wire.link(None);
        assert!(c.tick(at + 2).is_empty());
        let notes: Vec<String> = c.drain_notes().into_iter().map(|n| format!("{n:?}")).collect();
        assert_eq!(notes.iter().filter(|n| n.contains("the link is not up yet")).count(), 1, "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("the link is up")), "{notes:?}");
        wire.link(Some("the cable is out"));
        let out = c.tick(at + 3);
        assert_eq!(out.len(), 1);
        assert_eq!(&block_of(&out[0])[0x0c..0x10], &LINK_FAILED.value().to_be_bytes());
    }

    /// Codes the CISC system never sends the 2617 (the port's statistics, the parameters read
    /// back, the ARP cache's dump) are not decoded: the run halts with each.
    #[test]
    fn what_the_port_does_not_decode_halts_with_its_record() {
        for code in [0x0442u16, 0x0701, 0x0712] {
            let (mut b, _wire, _lan, llc) = line_up();
            let a = b.ring(llc, &counted(code, 0, 0), &[], &[(IN[0].0, 0x100)]);
            assert!(a.halted().contains(&format!("{code:#06x} is not decoded")), "{code:#06x}: {}", a.halted());
        }
    }

    /// The trace lines the bench took.
    fn traced(b: &Bench) -> String {
        b.sink.events.iter().filter_map(|e| match e {
            solstice_bus::sink::Event::Trace(t) => Some(t.as_str()),
            _ => None,
        }).collect()
    }

    /// A one-variable `0x0731` as V3R2's SNMP agent sends it: the header, tree 1, the
    /// correlator 1 and `oid` (under mib-2).
    fn get_next(oid: &[u32]) -> Vec<u8> {
        let mut d = vec![0x02, 0x00, 0x38, 0x01, 0x00, 0x01];
        d.extend_from_slice(&((oid.len() * 4) as u16).to_be_bytes());
        d.extend_from_slice(&[0x00, 0x01]);
        for s in oid {
            d.extend_from_slice(&s.to_be_bytes());
        }
        d
    }

    /// The SNMP agent's get-next (`0x0731`, the RISC LAN IOP's record), as V3R2 sends it when
    /// a walk reaches the address translation table (`at`, 3.1.1.1 of interface 2), with the
    /// ARP cache empty: the header and the variable echoed, no such name, and the blob
    /// `{0xc731, the DATA-IN bytes, 1}`.
    #[test]
    fn the_snmp_agents_get_next_of_an_empty_arp_cache_finds_no_successor() {
        let (mut b, _wire, _lan, llc) = line_up();
        let d = crate::testing::block_of("020038010001001400010000000300000001000000010000000100000002");
        assert_eq!(d, get_next(&[3, 1, 1, 1, 2]));
        let a = b.ring(llc, &[0x00, 0x08, 0x07, 0x31, 0x00, 0x1e, 0x00, 0x01], &d, &[(IN[0].0, 0x100)]);
        assert_eq!(a.completed(), 0);
        assert_eq!(blob(&a), [0, 0, 0, 0, 0, 0, 0xc7, 0x31, 0, 0x26, 0, 1, 0, 0, 0, 0]);
        let out = b.snapshot(0, 0x26);
        assert_eq!(&out[..0x1e], &d[..], "the header and the variable echoed");
        assert_eq!(&out[0x1e..0x26], &[0x33, 0, 0x50, 0x02, 0, 0, 0, 0], "no such name");
        let notes = traced(&b);
        assert!(notes.contains("MIB get-next of 1 variable(s)") && notes.contains("1:3.1.1.1.2=none"), "{notes}");
    }

    /// The get-next walks the ARP cache's tables a column at a time, in address order: the
    /// successor's OID in the variable, then its value -- the interface's index (Integer), the
    /// station's address (OctetString), its IP address (IpAddress), ipNetToMediaType dynamic --
    /// and no such name past the last entry.
    #[test]
    fn the_snmp_agents_get_next_walks_the_arp_cache() {
        let (mut b, _wire, lan, llc) = line_up();
        let host = [0x2a, 0x9a, 0x6f, 0x80, 0xa4, 0xe5];
        {
            let arp = &mut lan.borrow_mut().port.ip.arp;
            arp.insert([10, 99, 4, 9], crate::lan::ArpEntry::new([2, 0, 0, 0, 0, 9], crate::lan::IpFraming::EthernetII, 0));
            arp.insert([10, 99, 4, 1], crate::lan::ArpEntry::new(host, crate::lan::IpFraming::EthernetII, 0));
        }
        let mut ask = |oid: &[u32]| -> Vec<u8> {
            let d = get_next(oid);
            let a = b.ring(llc, &counted(crate::lan::MIB_GET_NEXT, d.len(), 1), &d, &[(IN[0].0, 0x100)]);
            assert_eq!(a.completed(), 0);
            let n = u16::from_be_bytes(blob(&a)[8..10].try_into().unwrap()) as usize;
            b.snapshot(0, n)
        };
        // the answer: the header, {tree 1, the OID's length, correlator 1, the OID}, status 0,
        // {length, flag, type, value}
        let answer = |oid: &[u32], value: &[u8]| -> Vec<u8> {
            let mut r = get_next(oid);
            r.extend_from_slice(&[0; 4]);
            r.extend_from_slice(&value[..2]);
            r.extend_from_slice(&value[2..]);
            r
        };
        // at: the first entry of the column, then the next, then none
        assert_eq!(ask(&[3, 1, 1, 1, 2]), answer(&[3, 1, 1, 1, 2, 1, 10, 99, 4, 1], &[0, 4, 0, 2, 0, 0, 0, 2]));
        assert_eq!(ask(&[3, 1, 1, 1, 2, 1, 10, 99, 4, 1]), answer(&[3, 1, 1, 1, 2, 1, 10, 99, 4, 9], &[0, 4, 0, 2, 0, 0, 0, 2]));
        let past = ask(&[3, 1, 1, 1, 2, 1, 10, 99, 4, 9]);
        assert_eq!(&past[past.len() - 8..], &[0x33, 0, 0x50, 0x02, 0, 0, 0, 0], "past the last entry");
        assert_eq!(ask(&[3, 1, 1, 2, 2]), answer(&[3, 1, 1, 2, 2, 1, 10, 99, 4, 1], &[0, 6, 0, 4, 0x2a, 0x9a, 0x6f, 0x80, 0xa4, 0xe5]));
        assert_eq!(ask(&[3, 1, 1, 3, 2]), answer(&[3, 1, 1, 3, 2, 1, 10, 99, 4, 1], &[0, 4, 1, 0, 10, 99, 4, 1]));
        // ipNetToMediaTable: no address type in its instance, and a fourth column
        assert_eq!(ask(&[4, 22, 1, 1, 2]), answer(&[4, 22, 1, 1, 2, 10, 99, 4, 1], &[0, 4, 0, 2, 0, 0, 0, 2]));
        assert_eq!(ask(&[4, 22, 1, 2, 2, 10, 99, 4, 1]), answer(&[4, 22, 1, 2, 2, 10, 99, 4, 9], &[0, 6, 0, 4, 2, 0, 0, 0, 0, 9]));
        assert_eq!(ask(&[4, 22, 1, 4, 2]), answer(&[4, 22, 1, 4, 2, 10, 99, 4, 1], &[0, 4, 0, 2, 0, 0, 0, 3]));
        // a column the tables do not have, a variable that is no table's: none
        for oid in [&[3, 1, 1, 4, 2][..], &[4, 22, 1, 5, 2], &[2, 2, 1, 10, 2], &[3, 1, 1]] {
            let r = ask(oid);
            assert_eq!(&r[r.len() - 8..], &[0x33, 0, 0x50, 0x02, 0, 0, 0, 0], "{oid:?}");
        }
        ask(&[3, 1, 1, 2, 2]);
        let notes = traced(&b);
        assert!(notes.contains("1:3.1.1.2.2.1.10.99.4.1=2a9a6f80a4e5"), "{notes}");
    }

    /// The SNMP agent reads the dot3 statistics (tree 0x12) on the MAC's data connection, as
    /// the RISC port's MAC layer answers them: the index, the counters 0, and no such name for
    /// a column it does not have or on the LLC's connection.
    #[test]
    fn the_snmp_agents_dot3_get_on_the_mac_connection_answers_the_statistics() {
        let (mut b, _wire, lan, llc) = line_up();
        let mac = lan.borrow().port.mac_conn.expect("the MAC's data connection").0;
        let mut get = |conn: u32, column: u32| -> Vec<u8> {
            let mut d = vec![0x02, 0x00, 0x38, 0x01, 0x00, 0x12, 0x00, 0x10, 0x00, 0x01];
            for s in [2u32, 1, column, 2] {
                d.extend_from_slice(&s.to_be_bytes());
            }
            let a = b.ring(conn, &counted(crate::lan::MIB_GET, d.len(), 1), &d, &[(IN[0].0, 0x100)]);
            assert_eq!(a.completed(), 0);
            b.snapshot(0, 0x26)[0x1a..].to_vec()
        };
        assert_eq!(get(mac, 1), [0, 0, 0, 0, 0, 4, 0, 2, 0, 0, 0, 2], "dot3StatsIndex: the instance");
        assert_eq!(get(mac, 11), [0, 0, 0, 0, 0, 4, 1, 1, 0, 0, 0, 0], "dot3StatsCarrierSenseErrors");
        assert_eq!(&get(mac, 12)[..8], &[0x33, 0, 0x50, 0x02, 0, 0, 0, 0], "a column it does not have");
        assert_eq!(&get(llc, 2)[..8], &[0x33, 0, 0x50, 0x02, 0, 0, 0, 0], "not the LLC's");
    }

    /// The 18 counters ENDTCP reads (`0x0730`, the RISC LAN IOP's record) are the 2617's own: a
    /// frame the port takes counts in, one it sends counts out.
    #[test]
    fn endtcps_counters_are_the_frames_the_card_took_and_sent() {
        let (mut b, wire, _lan, llc) = line_up();
        open_saps(&mut b, llc, &VARY_ON_SAPS);
        register_ip_saps(&mut b, llc, 0xa0);
        let f = frame(MAC, HOST, 0x86dd, &[0x60; 66]);
        wire.deliver(f.clone());
        run(&mut b, 4 * WIRE_LOOK.value());
        let d = crate::testing::block_of(&[
            "01000a010001001400010000000200000002000000010000000a00000002000100140002000000020000000200000001",
            "0000000d000000020001001400030000000200000002000000010000000e000000020001001400040000000200000002",
            "00000001000000100000000200010014000500000002000000020000000100000011000000020001000c000600000004",
            "00000004000000000001000c00070000000400000005000000000001000c00080000000400000008000000000001000c",
            "0009000000040000000b000000000001000c000a000000040000000e000000000001000c000b000000040000000f0000",
            "00000001000c000c0000000400000010000000000001000c000d0000000400000011000000000001000c000e00000004",
            "00000012000000000001000c000f0000000400000013000000000001000c00100000000500000002000000000001000c",
            "0011000000060000000e000000000001000c0012000000070000000300000000",
        ]
        .concat());
        assert_eq!(b.ring(llc, &[0x00, 0x08, 0x07, 0x30, 0x01, 0x70, 0x00, 0x12], &d, &[(IN[0].0, 0x300)]).completed(), 0);
        let out = b.snapshot(0, 0x248);
        // the first variable's value record: {status 0, 0004, Counter} and ifInOctets
        let first = 4 + 6 + u16::from_be_bytes([d[6], d[7]]) as usize;
        assert_eq!(&out[first..first + 8], &[0, 0, 0, 0, 0, 4, 1, 1]);
        assert_eq!(u32::from_be_bytes(out[first + 8..first + 12].try_into().unwrap()), f.len() as u32, "ifInOctets");
    }

    /// A trace started on the LLC's data connection records what the card takes and sends;
    /// the stop sends its buffer up on that connection as a `0x4101`, and completes.
    #[test]
    fn the_communications_trace_records_the_cards_frames_and_its_buffer_goes_up_at_the_stop() {
        let (mut b, wire, lan, llc) = line_up();
        open_saps(&mut b, llc, &VARY_ON_SAPS);
        register_ip_saps(&mut b, llc, 0xa0);
        let start = crate::testing::block_of("00180101001800000000000000000300102c010005ea0000");
        assert_eq!(b.ring(llc, &start, &[0; 24], &[]).completed(), 0);
        assert!(lan.borrow().port.trace.running());
        wire.deliver(frame(MAC, HOST, 0x86dd, &[0x60; 46]));
        run(&mut b, 4 * WIRE_LOOK.value());
        assert_eq!(lan.borrow().port.trace.records, 1);
        let stop = crate::testing::block_of("000e01030000000000000000 0000");
        let a = b.ring(llc, &stop, &[], &[]);
        assert_eq!(a.completed(), crate::lan::STATUS_PORT_CLEAN.value());
        run(&mut b, 1_000);
        let c = lan.borrow();
        assert!(!c.port.trace.running());
        assert_eq!(c.port.trace.buffers_up, 1);
        // a trace stopped while none runs is the trace's to refuse, not the run's to halt on
        drop(c);
        let a = b.ring(llc, &stop, &[], &[]);
        assert!(a.halt.is_none(), "{:?}", a.halt);
    }

    /// A whole session as the RISC system runs it over the 2617: vary on, STRTCP, a PING out
    /// and its answer up, ENDTCP, vary off.  At the end the card is quiet: nothing queued,
    /// nothing looked at, nothing it waits for.
    #[test]
    fn a_vary_on_strtcp_ping_endtcp_vary_off_session_leaves_a_quiet_card() {
        let (mut b, wire, lan, llc) = line_up();
        assert_eq!(open_saps(&mut b, llc, &VARY_ON_SAPS), 0);
        // STRTCP: the IP SAPs registered, the IP assist on, the gratuitous ARP
        assert_eq!(register_ip_saps(&mut b, llc, 0xa0), 0);
        assert_eq!(strtcp(&mut b, llc, [10, 99, 1, 2]), 0);
        let arp = [0x00, 0x10, 0x07, 0x10, 0x01, 0x00, 0x00, 0x00, 10, 99, 1, 2, 10, 99, 1, 2];
        assert_eq!(b.ring(llc, &arp, &[], &[]).completed(), 0);
        assert_eq!(wire.sent.borrow().len(), 2, "a gratuitous ARP each way");
        // PING 10.99.1.1: the who-has goes first
        let mut d = vec![0x45, 0, 0, 28, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 1, 2, 10, 99, 1, 1];
        d.extend_from_slice(&[8, 0, 0, 0, 0, 1, 0, 1]);
        let mut e = vec![0u8; 0x14];
        e[0..4].copy_from_slice(&[0x00, 0x14, 0x07, 0x20]);
        e[6..10].copy_from_slice(&[0, 20, 0, 8]);
        e[0x0c..0x10].copy_from_slice(&[10, 99, 1, 1]);
        e[0x10..0x14].copy_from_slice(&[10, 99, 1, 2]);
        assert_eq!(b.ring(llc, &e, &d, &[]).completed(), 0);
        assert!(wire.sent.borrow().iter().rev().take(2).any(|f| f[12..14] == [0x08, 0x06]), "a who-has, Ethernet II (and SNAP)");
        // the host answers; the echo request goes to it; its reply goes up as 0x4720
        let reply = super::super::ip::arp_frame(crate::lan::IpFraming::EthernetII, 2, HOST, [10, 99, 1, 1], MAC, [10, 99, 1, 2], MAC);
        wire.deliver(reply);
        run(&mut b, 4 * WIRE_LOOK.value());
        let echo = wire.sent.borrow().last().unwrap().clone();
        assert_eq!((&echo[..6], &echo[12..14], echo[14 + 20]), (&HOST[..], &[0x08, 0x00][..], 8));
        let mut r = vec![0x45, 0, 0, 28, 0, 2, 0, 0, 64, 1, 0, 0, 10, 99, 1, 1, 10, 99, 1, 2, 0, 0, 0, 0, 0, 1, 0, 1];
        r.resize(46, 0);
        wire.deliver(frame(MAC, HOST, 0x0800, &r));
        b.sink.drain();
        run(&mut b, 4 * WIRE_LOOK.value());
        assert!(b.sink.events.iter().any(|e| matches!(e, Event::Posted { kind: "inbound", .. })), "the echo reply went up");
        // ENDTCP: the assist off and its interface deleted, the SAPs deregistered
        let d = [tlv(0x0301, &[0, 0]), tlv(0x0309, &[10, 99, 1, 2, 0, 0, 0, 0])].concat();
        assert_eq!(b.ring(llc, &counted(0x0700, d.len(), 2), &d, &[]).completed(), 0);
        assert_eq!(register_ip_saps(&mut b, llc, 0x20), 0);
        assert!(!lan.borrow().port.ip.running());
        // vary off: every SAP closed, the layers deactivated, the connections closed
        let a = b.ring(llc, &[0x00, 0x08, 0x0c, 0x0e, 0x00, 0x00, 0xff, 0xff], &[], &[(IN[0].0, 0x100)]);
        assert_eq!(a.completed(), 0);
        let conns: Vec<u32> = lan.borrow().conns.iter().filter(|(_, r)| **r == Role::Port).map(|(c, _)| *c).collect();
        for c in conns {
            b.close(c);
        }
        let ctl = lan.borrow().control_conn().unwrap();
        assert_eq!(b.ring(ctl, &crate::testing::block12(code::DEACTIVATE, 0, 0), &[], &[]).completed(), STATUS_COMPLETED.value());
        run(&mut b, 4 * WIRE_LOOK.value());
        let c = lan.borrow();
        assert!(c.port.saps.is_empty() && c.port.llc_conn.is_none() && !c.port.ip.running());
        assert_eq!((c.next_poll(), c.next_deadline()), (None, None), "a quiet card");
        assert!(c.queued.is_empty() && c.asked.is_empty(), "{:?}", c.asked.iter().map(|(_, u)| u.kind).collect::<Vec<_>>());
        assert!(c.port.failed.is_empty(), "{:?}", c.port.failed);
    }

    /// The MAC's configuration read (`0x0c31`) completes with its blob and the 0xb8-byte record;
    /// a read not as decoded is not taken.
    #[test]
    fn the_mac_configuration_read_completes_with_its_record_and_blob() {
        let (mut b, _wire, _lan, llc) = line_up();
        let blk = [0x00, 0x0c, 0x0c, 0x31, 0x00, 0xb8, 0, 0, 0, 0, 0, 0];
        let a = b.ring(llc, &blk, &[], &[(IN[0].0, 0x100)]);
        assert_eq!(a.completed(), 0);
        let rec = a.record.unwrap();
        use solstice_bus::ring::{OFF_REPLY_BLOB, OFF_REPLY_GATE, REPLY_GATE_VAL};
        assert_eq!(rec[OFF_REPLY_GATE], REPLY_GATE_VAL);
        assert_eq!(&rec[OFF_REPLY_BLOB + 6..OFF_REPLY_BLOB + 8], &[0xcc, 0x31]);
        let c = b.snapshot(0, 0xb8);
        assert_eq!((&c[0..6], &c[6..12], &c[0xb6..0xb8]), (&MAC[..], &MAC[..], &[0x00, 0x1e][..]));
        let short = [0x00, 0x0c, 0x0c, 0x31, 0x00, 0x40, 0, 0, 0, 0, 0, 0];
        assert!(b.ring(llc, &short, &[], &[(IN[0].0, 0x100)]).halted().contains("0x0c31 is not decoded"));
        let (mut b, _wire, _lan, llc) = line_up();
        assert!(b.ring(llc, &blk, &[], &[(IN[0].0, 0x40)]).halted().contains("DATA-IN"));
    }

    /// The last SAP closed ends the IP assist: the system's address is answered for no more.
    #[test]
    fn the_ip_assist_ends_when_the_last_sap_closes_and_answers_arp_no_more() {
        let (mut b, wire, lan, llc) = line_up();
        open_saps(&mut b, llc, &VARY_ON_SAPS);
        register_ip_saps(&mut b, llc, 0xa0);
        strtcp(&mut b, llc, [10, 99, 1, 2]);
        assert!(lan.borrow().port.ip.running());
        let a = b.ring(llc, &[0x00, 0x08, 0x0c, 0x0e, 0x00, 0x00, 0xff, 0xff], &[], &[(IN[0].0, 0x100)]);
        assert_eq!(a.completed(), 0);
        assert!(!lan.borrow().port.ip.running());
        let n = wire.sent.borrow().len();
        let ask = super::super::ip::arp_frame(crate::lan::IpFraming::EthernetII, 1, HOST, [10, 99, 1, 1], [0; 6], [10, 99, 1, 2], [0xff; 6]);
        lan.borrow_mut().port.receive(&ask, b.step);
        run(&mut b, 2 * WIRE_LOOK.value());
        assert_eq!(wire.sent.borrow().len(), n, "not answered");
    }

    /// A `0x0710` op `op` for `ip` from the system's 10.99.1.2.
    fn arp_block(op: u8, ip: [u8; 4]) -> Vec<u8> {
        [&[0x00, 0x10, 0x07, 0x10, 0x01, 0x00, 0x00, op][..], &ip[..], &[10, 99, 1, 2][..]].concat()
    }

    /// The line varied on and STRTCP's IP assist on for 10.99.1.2; the ARP timer's interval in
    /// steps and its requests (the defaults: STRTCP's helper sets neither).
    fn assist_up() -> (Bench, solstice_devices::FakePort, Rc<RefCell<Lan2617Ioa>>, u32, u64, u64) {
        let (mut b, wire, lan, llc) = line_up();
        open_saps(&mut b, llc, &VARY_ON_SAPS);
        register_ip_saps(&mut b, llc, 0xa0);
        assert_eq!(strtcp(&mut b, llc, [10, 99, 1, 2]), 0);
        let interval = super::super::ip::ARP_INTERVAL_DEFAULT as u64 * super::super::ip::ARP_TICK_STEPS.value();
        (b, wire, lan, llc, interval, super::super::ip::ARP_RETRIES_DEFAULT as u64 + 1)
    }

    /// The blob of the op-end `a` carried.
    fn blob(a: &crate::testing::Answer) -> Vec<u8> {
        let at = solstice_bus::ring::OFF_REPLY_BLOB;
        a.record.as_ref().expect("an op-end")[at..at + 16].to_vec()
    }

    /// A resolve of an address the cache does not hold is parked on the bus: who-has out, its
    /// op-end when the address answers, with the blob; unanswered, unresolved after the last
    /// request.
    #[test]
    fn an_arp_cache_resolve_waits_on_the_wires_answer_parked_on_the_bus() {
        let (mut b, wire, lan, llc, _, _) = assist_up();
        let n = wire.sent.borrow().len();
        let a = b.ring(llc, &arp_block(0, [10, 99, 1, 1]), &[], &[]);
        assert_eq!(a.status, None, "no op-end yet");
        assert_eq!(b.bus.units[0].parked(), 1);
        assert_eq!(wire.sent.borrow().len(), n + 2, "who-has, Ethernet II and SNAP");
        wire.deliver(super::super::ip::arp_frame(crate::lan::IpFraming::EthernetII, 2, HOST, [10, 99, 1, 1], MAC, [10, 99, 1, 2], MAC));
        let at = b.step + 2 * WIRE_LOOK.value();
        let a = b.settle(at);
        assert_eq!(a.completed(), 0);
        assert_eq!(&blob(&a)[6..12], &[0xc7, 0x10, 10, 99, 1, 1]);
        assert_eq!(b.bus.units[0].parked(), 0);
        assert_eq!(lan.borrow().port.ip.arp.get(&[10, 99, 1, 1]).map(|e| e.mac), Some(HOST));
        // nobody answers: given up after the last request
        let (mut b, wire, _lan, llc, interval, tries) = assist_up();
        assert_eq!(b.ring(llc, &arp_block(0, [10, 99, 1, 7]), &[], &[]).status, None);
        let (start, n) = (b.step, wire.sent.borrow().len());
        let mut last = None;
        for k in 1..=tries {
            last = b.settle(start + k * interval + 1).status;
        }
        assert_eq!(wire.sent.borrow().len(), n + 2 * (tries as usize - 1), "the retries, each way");
        assert_eq!(last, Some(crate::lan::ARP_CACHE_UNRESOLVED.value()));
        assert_eq!(b.bus.units[0].parked(), 0);
    }

    /// The system's re-verify of its gateway: asked though held, the entry in use meanwhile; the
    /// answer completes it 0, no answer deletes the entry and completes it unresolved; refused
    /// as a resolve is, at once.
    #[test]
    fn an_arp_cache_re_verify_asks_a_held_gateway_again_parked_on_the_bus() {
        let gw = [10, 99, 1, 1];
        let (mut b, wire, lan, llc, interval, tries) = assist_up();
        lan.borrow_mut().port.ip.arp.insert(gw, crate::lan::ArpEntry::new(HOST, crate::lan::IpFraming::EthernetII, 0));
        let n = wire.sent.borrow().len();
        assert_eq!(b.ring(llc, &arp_block(1, gw), &[], &[]).status, None, "held, but asked again");
        assert_eq!((b.bus.units[0].parked(), wire.sent.borrow().len()), (1, n + 2));
        assert!(lan.borrow().port.ip.arp.contains_key(&gw), "the entry stays in use meanwhile");
        wire.deliver(super::super::ip::arp_frame(crate::lan::IpFraming::EthernetII, 2, HOST, gw, MAC, [10, 99, 1, 2], MAC));
        let at = b.step + 2 * WIRE_LOOK.value();
        assert_eq!(b.settle(at).completed(), 0);
        // unanswered: the entry goes
        assert_eq!(b.ring(llc, &arp_block(1, gw), &[], &[]).status, None);
        let start = b.step;
        let mut last = None;
        for k in 1..=tries {
            last = b.settle(start + k * interval + 1).status;
        }
        assert_eq!(last, Some(crate::lan::ARP_CACHE_UNRESOLVED.value()));
        assert!(!lan.borrow().port.ip.arp.contains_key(&gw), "the unanswered entry is gone");
        // refused at once: the IP assist off
        let (mut b, _wire, _lan, llc) = line_up();
        assert_eq!(b.ring(llc, &arp_block(1, gw), &[], &[]).completed(), crate::lan::ARP_CACHE_ASSIST_OFF.value());
        assert_eq!(b.bus.units[0].parked(), 0);
    }

    /// The ARP timers `0x0102` (idle units of 150 ticks) and `0x0103` set on a running IP assist.
    fn arp_timers(b: &mut Bench, llc: u32, idle: u8, delete: u8) {
        let d = [tlv(0x0102, &[0, idle]), tlv(0x0103, &[0, delete])].concat();
        assert_eq!(b.ring(llc, &counted(0x0700, d.len(), 2), &d, &[]).completed(), 0);
    }

    /// The ARP requests for `ip` among the frames the card sent.
    fn who_has(wire: &solstice_devices::FakePort, ip: [u8; 4]) -> usize {
        let sent = wire.sent.borrow();
        sent.iter().filter(|f| crate::lan::IpFraming::parse(f).is_some_and(|(_, kind, a)| kind == 0x0806 && a[6..8] == [0, 1] && a[24..28] == ip)).count()
    }

    /// The entries the cache learns age on the card's own timer: with `0x0103` 1 an entry idle
    /// past its timeout is deleted, nothing asked; without it, asked for again each way while it
    /// stays in use, and an answer reloads it.
    #[test]
    fn an_arp_entry_idle_past_its_timeout_is_deleted_or_asked_for_again_on_the_cards_timer() {
        let gw = [10, 99, 1, 1];
        let answer = super::super::ip::arp_frame(crate::lan::IpFraming::EthernetII, 2, HOST, gw, MAC, [10, 99, 1, 2], MAC);
        let idle = 150 * super::super::ip::ARP_TICK_STEPS.value();
        for delete in [1, 0] {
            let (mut b, wire, lan, llc, interval, _) = assist_up();
            arp_timers(&mut b, llc, 1, delete);
            wire.deliver(answer.clone());
            let at = b.step + 2 * WIRE_LOOK.value();
            b.settle(at);
            let learned = lan.borrow().port.ip.arp.get(&gw).map(|e| e.learned).expect("learned");
            let asked = who_has(&wire, gw);
            // (the bench ticks on while the next deadline is the very next step)
            b.settle(learned + idle - 10);
            assert!(lan.borrow().port.ip.arp.contains_key(&gw) && who_has(&wire, gw) == asked, "{delete}: not yet");
            b.settle(learned + idle);
            if delete == 1 {
                assert!(!lan.borrow().port.ip.arp.contains_key(&gw), "deleted");
                assert_eq!(who_has(&wire, gw), asked, "deleted, not asked for");
                continue;
            }
            assert_eq!(who_has(&wire, gw), asked + 2, "asked for again, Ethernet II and SNAP");
            assert_eq!(lan.borrow().port.ip.arp.get(&gw).and_then(|e| e.refresh), Some((1, learned + idle + interval)));
            wire.deliver(answer.clone());
            let at = learned + idle + 2 * WIRE_LOOK.value();
            b.settle(at);
            assert_eq!(lan.borrow().port.ip.arp.get(&gw).map(|e| e.refresh), Some(None), "reloaded by the answer");
            b.settle(learned + idle + 3 * interval);
            assert_eq!(who_has(&wire, gw), asked + 2);
        }
    }

    /// A card saved with a `0x0710` held and loaded into a card built fresh holds it still: its
    /// address's answer completes it.
    #[test]
    fn a_held_arp_cache_command_round_trips_through_the_cards_state() {
        use solstice_formats::state::{Reader, Writer};
        let (mut b, _wire, lan, llc, _, _) = assist_up();
        assert_eq!(b.ring(llc, &arp_block(0, [10, 99, 1, 1]), &[], &[]).status, None);
        let mut w = Writer::new();
        lan.borrow().save_state(&mut w).unwrap();
        let bytes = w.into_bytes();
        let control = IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_FFFF, "2617", "001", "")]));
        let mut back = Lan2617Ioa::new(3, control, MAC);
        let mut r = Reader::new(&bytes, "the 2617");
        back.load_state(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(back.port.ip.asked, lan.borrow().port.ip.asked);
        let ticket = back.port.ip.asked[0].ticket;
        let answer = super::super::ip::arp_frame(crate::lan::IpFraming::EthernetII, 2, HOST, [10, 99, 1, 1], MAC, [10, 99, 1, 2], MAC);
        back.port.receive(&answer, b.step + 1);
        let c = back.completions();
        assert_eq!((c.len(), c[0].ticket, c[0].status), (1, ticket, 0));
    }

    /// With no wire, a held `0x0710` is still given up: its requests' timer runs on the card's
    /// looks all the same.
    #[test]
    fn a_held_arp_cache_command_is_given_up_with_no_wire() {
        let (mut b, _wire, lan, llc, interval, tries) = assist_up();
        assert_eq!(b.ring(llc, &arp_block(0, [10, 99, 1, 7]), &[], &[]).status, None);
        lan.borrow_mut().wire = None;
        let start = b.step;
        let mut last = None;
        for k in 1..=tries {
            last = b.settle(start + k * interval + 1).status;
        }
        assert_eq!(last, Some(crate::lan::ARP_CACHE_UNRESOLVED.value()));
        assert_eq!(lan.borrow().next_poll(), None, "quiet again");
    }

    /// A flood the guest does not keep up with: each look takes frames only while the card and
    /// the bus hold fewer than the backlog's bound of records not yet taken; the rest wait on
    /// the wire, and go once the guest takes what is queued.
    #[test]
    fn a_deep_queue_is_taken_but_never_past_the_backlog() {
        let (mut b, wire, lan, llc) = line_up();
        open_saps(&mut b, llc, &VARY_ON_SAPS);
        register_ip_saps(&mut b, llc, 0xa0);
        let n = 3 * WIRE_BACKLOG_MAX.value();
        for _ in 0..n {
            wire.deliver(frame(MAC, HOST, 0x86dd, &[0x60; 46]));
        }
        let at = b.step + 1;
        let mut c = lan.borrow_mut();
        c.inbound_queued(WIRE_BACKLOG_MAX.value() - 2);
        let up = c.tick(at);
        assert_eq!((up.len(), wire.inbound.borrow().len()), (2, n - 2), "two records of room: two frames taken");
        c.inbound_queued(WIRE_BACKLOG_MAX.value());
        assert!(c.tick(at + 1).is_empty(), "a full backlog takes nothing");
        assert_eq!(c.next_poll(), Some(at + 1 + WIRE_LOOK.value()));
        c.inbound_queued(0);
        assert_eq!(c.tick(at + 2).len(), WIRE_BACKLOG_MAX.value());
        assert_eq!(wire.inbound.borrow().len(), n - 2 - WIRE_BACKLOG_MAX.value());
    }

    /// STRTCP's MIB set (`0x0732`, the RISC record) is echoed with its blob; a MIB answer longer
    /// than the DATA-IN offered halts.
    #[test]
    fn strtcps_mib_set_is_echoed_and_a_mib_answer_with_too_little_data_in_halts() {
        let (mut b, _wire, _lan, llc) = line_up();
        let d = crate::testing::block_of("01000702ffff0010000100000008000000080000000800000000000000000004000200000002");
        let a = b.ring(llc, &[0x00, 0x08, 0x07, 0x32, 0x00, 0x26, 0x00, 0x01], &d, &[(IN[0].0, 0x100)]);
        assert_eq!(a.completed(), 0);
        assert_eq!(b.snapshot(0, d.len()), d, "status 0 already: the echo is the list itself");
        let get = crate::testing::block_of("01000a010001001400010000000200000002000000010000000a00000002");
        let a = b.ring(llc, &[0x00, 0x08, 0x07, 0x30, 0x00, get.len() as u8, 0x00, 0x01], &get, &[(IN[0].0, 0x10)]);
        assert!(a.halted().contains("0x0730") && a.halted().contains("DATA-IN"), "{}", a.halted());
    }

    /// A trace of the frames received keeps none the card sends, and one of those sent none
    /// it takes.
    #[test]
    fn a_trace_of_one_direction_keeps_that_side_only() {
        for (dir, kept) in [(crate::lan::trace::DIR_RECEIVED, "in"), (crate::lan::trace::DIR_SENT, "out")] {
            let (mut b, wire, lan, llc) = line_up();
            open_saps(&mut b, llc, &VARY_ON_SAPS);
            register_ip_saps(&mut b, llc, 0xa0);
            let mut start = crate::testing::block_of("00180101001800000000000000000300102c010005ea0000");
            start[0x0e] = dir;
            assert_eq!(b.ring(llc, &start, &[0; 24], &[]).completed(), 0);
            wire.deliver(frame(MAC, HOST, 0x86dd, &[0x60; 46]));
            run(&mut b, 4 * WIRE_LOOK.value());
            lan.borrow_mut().port.tx.push(frame(HOST, MAC, 0x86dd, &[0x60; 46]));
            run(&mut b, 4 * WIRE_LOOK.value());
            let c = lan.borrow();
            assert_eq!((c.port.counts.frames_out, c.port.trace.records), (1, 1), "the frame {kept} only");
        }
    }

    #[test]
    fn a_vary_on_activates_both_layers_and_each_says_it_is_operational_on_its_connection() {
        let (b, _wire, lan, _llc) = line_up();
        let p = &lan.borrow().port;
        assert_eq!(p.status_taken, Some(true), "the LLC's operational status taken: {:?}", p.notes);
        assert!(p.mac_status_sent, "the MAC's said on its data connection");
        assert!(p.failed.is_empty(), "{:?}", p.failed);
        assert_eq!(b.bus.units[0].counters.declined, 0);
    }
}
