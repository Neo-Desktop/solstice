//! The controller boundary: what an I/O adapter is, from the bus's side.
//!
//! **A controller never sees the wire**: it is handed a decoded [`Command`] — the code, the request block,
//! the DATA-OUT bytes — and a [`DataIn`] sink, and it answers with an
//! [`Outcome`].  It cannot name a guest address, cannot reach the ring, and
//! cannot see an RRCB.  A device sees less still: the controller decodes the
//! command block into a typed request for it.

use crate::ipcf::ServiceSelector;
use crate::rrcb::DataIn;

/// One decoded command, as a controller sees it.
#[derive(Debug)]
pub struct Command<'a> {
    /// `block+0x02`, the CCIOA command.
    pub code: u16,
    /// The whole REQUEST block, in line, as the guest wrote it.
    pub block: &'a [u8],
    /// Every DATA-OUT byte, in descriptor order.
    pub data_out: &'a [u8],
    /// The IPCF connection this arrived on, and the service it was opened for.
    pub conn: u32,
    pub selector: ServiceSelector,
    /// The activation the connection was opened to (`ipcf::open_block::ACTIVATION`).
    pub activation: u32,
    /// `RRCB+0x0c`.
    pub request_id: u32,
    /// The guest step at which the doorbell rang.
    pub step: u64,
}

impl Command<'_> {
    /// A big-endian halfword of the request block, or `None` if it is short.
    pub fn u16_at(&self, off: usize) -> Option<u16> {
        self.block.get(off..off + 2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
    pub fn u32_at(&self, off: usize) -> Option<u32> {
        self.block
            .get(off..off + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub fn block_len(&self) -> Option<u16> {
        self.u16_at(0)
    }

    /// The request block and its DATA-OUT in hex, for a halt that must show what
    /// arrived: the DATA-OUT is cut at [`Command::DUMP_DATA_OUT`] bytes, its whole
    /// length named.
    pub fn dump(&self) -> String {
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let shown = &self.data_out[..self.data_out.len().min(Self::DUMP_DATA_OUT)];
        format!(
            "block {} data-out {:#x} bytes {}{}",
            hex(self.block),
            self.data_out.len(),
            hex(shown),
            if shown.len() < self.data_out.len() { " ..." } else { "" }
        )
    }

    /// How much of the DATA-OUT [`Command::dump`] shows.
    pub const DUMP_DATA_OUT: usize = 1024;
}

/// What a controller says about a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Answered.  The DATA-IN is already written; this is the op-end status.
    Complete { status: u32 },
    /// Answered, and the op-end carries a small reply the record itself gates —
    /// the twinax station id (`0x0c0a`), whose gate is `rec+0x0e` bit 0 and
    /// whose value rides at `rec+0x1e` (`ring::OFF_STNID`), or a storage
    /// command's reply blob (`Reply::Blob`).  A controller cannot compose a
    /// record, so it says what it wants said.
    CompleteWith { status: u32, reply: Reply },
    /// Answered, but the op-end is held for `steps` guest instructions — a long
    /// command on real hardware (`0x0f00` Initialize; DST estimates 16 minutes).
    /// Meanwhile a progress query reports it in flight.
    Defer { steps: u64, status: u32 },
    /// Taken, and answered when something outside the command happens -- a remote
    /// station's answer on a LAN link (an XID response, a UA, the acknowledgement of
    /// I-frames sent), which may take any time or never come.  The controller names the
    /// command `ticket` and later hands its op-end back through [`Ioa::completions`]; the
    /// guest's DATA-IN buffers are held for it meanwhile.  Nothing is owed until then: the
    /// bus is not busy on its account.
    Pending { ticket: u64 },
    /// We will not answer, and why.  Counted and reported, never silent.
    Decline(String),
    /// We do not know what this is: halt, with the bytes.
    Halt(String),
}

/// An I/O adapter — a controller, in OS/400's words.
///
/// One per function of an IOP: a storage IOA, a workstation IOA, later a
/// communications IOA.  Multiplicity is a property of the topology: the IOP
/// holds a list of these and routes by [`ServiceSelector`].
pub trait Ioa {
    /// For traces and the topology report.
    fn name(&self) -> String;

    /// The card position of the IOP of its own this controller belongs to
    /// (`crate::bus::CardIop`); `None`, the default, for the IOP the bus was built with.  Only
    /// an open rung to that IOP's unit reaches it.
    fn card(&self) -> Option<u8> {
        None
    }

    /// Does this controller serve the service an IPCF open asked for?
    fn accepts(&self, selector: ServiceSelector) -> bool;

    /// Does this controller serve an IPCF open, given the whole of what the open
    /// names: its `+0x08`/`+0x0a` pair and the activation it is opened to?  A
    /// controller whose connections are told apart by activation (a LAN port's
    /// task layers) answers here; every other one by [`Ioa::accepts`].
    fn accepts_open(&self, selector: ServiceSelector, _activation: u32) -> bool {
        self.accepts(selector)
    }

    /// An IPCF open this controller claimed by its activation (in [`Ioa::accepts_open`],
    /// not in [`Ioa::accepts`]) is now connection `conn`.  A controller that speaks first
    /// on a connection learns it here.
    fn activation_opened(&mut self, _conn: u32, _selector: ServiceSelector, _activation: u32, _step: u64) {}

    /// Answer one command.  `data_in` is the guest's `0x4800` buffers.
    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome;

    /// A deadline the controller asked for has arrived (a long command's
    /// progress, a device that owes an unsolicited record).  Returns records to
    /// post inbound, if any.  Storage never uses this; the 2746 lives on it.
    fn tick(&mut self, _step: u64) -> Vec<InboundRecord> {
        Vec::new()
    }

    /// The next step this controller wants to be ticked at.
    fn next_deadline(&self) -> Option<u64> {
        None
    }

    /// An IPCF connection was opened on this controller: `unit` is the open
    /// block's `+0x0e` halfword (the unit's Resource Scan Table key, high half),
    /// `None` when the block did not carry one.  A controller that keys state
    /// on the connection (a unit binding) may start it here.  Returns a note for
    /// the trace, if the controller has one.
    fn connection_opened(&mut self, _conn: u32, _selector: ServiceSelector, _unit: Option<u16>) -> Option<String> {
        None
    }

    /// An IPCF connection this controller served was closed (`0x2200` Close
    /// Complete).  Whatever the controller keyed on it -- a unit binding, a
    /// session -- is gone: a type-B IPL closes a storage connection and opens a
    /// new one whose first command is shared.
    fn connection_closed(&mut self, _conn: u32) {}

    /// The system opened the IOP's own control connection again: it is starting over with
    /// the IOP (a new IPL in the same process), and whatever a controller learned from the
    /// commands before -- activations, a line's state -- names nothing it will quote again.
    /// Called on every controller of the unit before the new connection is answered.  The
    /// default keeps everything.  (No supported IPL opens the control connection twice within
    /// one run, so no IPL calls this; its unit tests do.)
    fn reset(&mut self, _step: u64) {}

    /// The next step this controller wants to LOOK at something outside the machine (a
    /// wire), on the chance there is something there.  The bus ticks it then as at a
    /// deadline, but a poll is not work the bus owes: it does not make the bus busy
    /// ([`crate::SpdBus::busy`]), so a look that recurs for as long as a line is up leaves
    /// the machine's idle throttle alone.
    fn next_poll(&self) -> Option<u64> {
        None
    }

    /// How many inbound records the unit holds, not yet posted, as the bus is about to tick
    /// this controller: one that takes records from outside (a wire) can leave them there
    /// rather than queue more than the guest is taking.
    fn inbound_queued(&mut self, _queued: usize) {}

    /// Commands this controller answered [`Outcome::Pending`] whose op-ends are now due,
    /// drained by the bus after every `tick`.  A controller that has one asks to be ticked
    /// ([`Ioa::next_deadline`]).
    fn completions(&mut self) -> Vec<Completion> {
        Vec::new()
    }

    /// The guest took an inbound record this controller composed (its form-0x02 response):
    /// the connection it was on, the response's wire bytes, the record's buffer as the guest
    /// left it, and -- for a record that asked for an answer ([`InboundRecord::answer`]) --
    /// the answer: the 16-byte extended status and the reply area's bytes.
    fn inbound_taken(&mut self, _taken: &Taken<'_>) {}

    /// What the controller wants the machine to know, in order, drained by the
    /// bus after every `command`/`tick`: lines for the trace, and the console
    /// events the machine acts on (a write to show the operator, a read taken
    /// away, a repaint).  A controller cannot reach the sink (it never sees the
    /// wire), so this is how a console write or a queued response is NARRATED.
    fn drain_notes(&mut self) -> Vec<Note> {
        Vec::new()
    }

    /// The controller's state, for the machine's state file: everything it holds that a
    /// rebuilt controller would not (sessions, queues, held commands, its units' positions),
    /// not what a host holds (a socket, a thread).  A controller that does not say how is
    /// refused by name rather than left out: a saved machine is either whole or not saved.
    fn save_state(&self, _w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        Err(solstice_formats::state::StateError::new(format!("the controller '{}' cannot be saved", self.name())))
    }

    /// The state [`Ioa::save_state`] wrote, read over a controller built as the saved one was.
    fn load_state(&mut self, _r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        Err(solstice_formats::state::StateError::new(format!("the controller '{}' cannot be loaded", self.name())))
    }
}

/// A console event a workstation controller reports, typed: the machine acts on these (the
/// operator's copy of a panel, the held keystrokes a vanished read strands, a repaint, a
/// transition of the station's availability), so they cross as fields and bytes, not as a line
/// to be parsed.
///
/// A device is named by the station's `port` and its `lu`, the LU number of its sessions (the
/// low six bits of its LSIDs).  Every twinax device on a controller rides the one station the
/// system brings up, and the system tells them apart by that number alone: the device at twinax
/// port p, switch setting s is LU `7p + s`, the console (port 0, switch 0) LU 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsoleEvent {
    /// A 5250 write the controller took for the display `port`/`lu` over connection `conn`
    /// (LSID `lsid`).  `frame` is the TH, the RH and the datastream, as the display got it;
    /// `kind` what the write is; `definite` whether a +RSP is owed.
    Write { step: u64, conn: u32, port: u16, lu: u8, lsid: u8, kind: WriteKind, definite: bool, frame: Vec<u8> },
    /// The read on `port`/`lu` went away (a retract, a station-down, an UNBIND) and `records`
    /// queued operator records went with it.
    Discard { step: u64, port: u16, lu: u8, reason: String, records: usize },
    /// The display `port`/`lu` changed with no host write behind it: repaint the client.
    Repaint { step: u64, port: u16, lu: u8, why: String },
    /// A transition that can change whether the host can write the device `port`/`lu` -- a
    /// station up (`0x0c0a`) or down (`0x0c0b`), an ACTLU, a DACTLU, a BIND, an UNBIND, the
    /// connection closing -- named by `what`.  `system_available` is the device's state AFTER
    /// it: the station is up and the device's LU-LU session is bound.  The controller has
    /// already set the display's own "system available" state to the same value.
    Availability { step: u64, port: u16, lu: u8, system_available: bool, what: String },
    /// The display `port`/`lu` REJECTED the system's write of `step`: the controller sends the
    /// system the negative response carrying `sense` in place of any +RSP.  The write is not
    /// the client's (it was not sent it), so the client is repainted from the display; `why`
    /// is the display's own account of what it refused.
    Rejected { step: u64, port: u16, lu: u8, sense: u32, why: String },
}

impl ConsoleEvent {
    /// The step the event came at.
    pub fn step(&self) -> u64 {
        match self {
            ConsoleEvent::Write { step, .. }
            | ConsoleEvent::Discard { step, .. }
            | ConsoleEvent::Repaint { step, .. }
            | ConsoleEvent::Availability { step, .. }
            | ConsoleEvent::Rejected { step, .. } => *step,
        }
    }
}

/// What a write the controller took is: a display's write that arms no read, one that arms the
/// read its datastream ends in, or print data for a printer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    Display,
    Read(solstice_devices::display::ReadKind),
    Print,
}

impl WriteKind {
    /// The kind's name, as the trace spells it ("-" for a write that arms no read).
    pub const fn name(self) -> &'static str {
        match self {
            WriteKind::Display => "-",
            WriteKind::Read(k) => k.name(),
            WriteKind::Print => "Print",
        }
    }

    /// The kind `name` spells (`name`'s inverse; "" is a display's write too).
    pub fn named(name: &str) -> Option<WriteKind> {
        match name {
            "" | "-" => Some(WriteKind::Display),
            "Print" => Some(WriteKind::Print),
            n => solstice_devices::display::ReadKind::ALL.into_iter().find(|k| k.name() == n).map(WriteKind::Read),
        }
    }
}

/// A snapshot holds the kind as its name, absent for a display's write.
impl State for WriteKind {
    fn put(&self, w: &mut Writer) {
        let name = match self {
            WriteKind::Display => None,
            k => Some(k.name().to_string()),
        };
        w.put(&name);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let name: Option<String> = r.get()?;
        Ok(match name.as_deref() {
            None => WriteKind::Display,
            Some(n) => match WriteKind::named(n) {
                Some(k) => k,
                None => return Err(r.error(&format!("console write kind {n:?}"))),
            },
        })
    }
}

/// One thing a controller reports: a trace line, or a console event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    Line(String),
    Console(ConsoleEvent),
}

impl From<String> for Note {
    fn from(s: String) -> Note {
        Note::Line(s)
    }
}

impl From<ConsoleEvent> for Note {
    fn from(c: ConsoleEvent) -> Note {
        Note::Console(c)
    }
}

/// A controller's pending notes, in order.
#[derive(Debug, Clone, Default)]
pub struct Notes(pub Vec<Note>);

impl Notes {
    pub fn push(&mut self, n: impl Into<Note>) {
        self.0.push(n.into());
    }

    pub fn take(&mut self) -> Vec<Note> {
        std::mem::take(&mut self.0)
    }

    /// The trace lines, for a test.
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.0.iter().filter_map(|n| match n {
            Note::Line(s) => Some(s.as_str()),
            Note::Console(_) => None,
        })
    }
}

/// Something the op-end record must carry beyond the status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// The station id the IOP assigned (`0x0c0a` station-up).
    StationId(u32),
    /// The whole 16-byte reply blob (`rec+0x18..0x27`, behind the `rec+0x0e`
    /// gate): what a storage command that did not complete cleanly says about
    /// why.  Its bytes 0 and 1 are the response code.
    Blob([u8; crate::ring::REPLY_BLOB_LEN]),
}

/// The op-end of a command answered [`Outcome::Pending`]: its ticket, its status, the
/// reply the record carries if any, and the bytes for the guest's DATA-IN buffers (written
/// as a command's are; more than the guest offered is cut and reported).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub ticket: u64,
    pub status: u32,
    pub reply: Option<Reply>,
    pub data_in: Vec<u8>,
}

/// An IOP-originated message — the direction a real controller speaks first in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboundRecord {
    pub class: u8,
    pub mtype: u8,
    /// The twelve-byte message.  A controller leaves its two ADDRESSING words
    /// (`+4` the page token, `+8` the connection key) zero: both are bus-level
    /// facts and the bus fills them — the token from its own IOMMU window, the
    /// key from its own connection table.
    pub msgdata: Vec<u8>,
    /// The buffer the record points at, if any.  The bus allocates a page of
    /// its window, writes this there, and puts that page's token in `msgdata`.
    pub buffer: Vec<u8>,
    /// Data that goes OUT OF LINE: bytes too many for the record's own page.  Empty for a
    /// record whose data rides in line in `buffer` (every record that fits its page).  For
    /// a record with spill the bus takes one page more per 4 KB of it, writes the spill
    /// there page-aligned (no piece crossing its page), appends to `buffer` one out-of-line
    /// data descriptor per page `{0x68, 0, u16 length, u32 I/O address}` -- so `buffer`
    /// ends with the records that go in line, data excepted -- and sets the message's
    /// buffer length to the whole ([`crate::bus::OUT_OF_LINE_DATA`]).
    pub spill: Vec<u8>,
    /// Which IPCF connection this belongs to; the bus turns it into the key.
    pub conn: u32,
    pub why: String,
    /// The unit the record names as its sender (`+0x08`), when it is not the adapter's
    /// declared inbound unit: the walked IOP's install answers (class `0xcf`) must name the
    /// IOP's own unit, which is where the system files the object that waits for them
    /// (`[bus+0x170+8*unit]`); a CE acknowledgement names the service processor's unit 0.
    pub from_unit: Option<crate::wire::BusUnit>,
    /// A request the system answers with data: where in `buffer` the controller put the
    /// reply-area descriptor the bus points at storage for the answer ([`Answer`]).  `None`
    /// for a record the guest only takes.
    pub answer: Option<Answer>,
}

/// An IOP-originated request the system answers (a bus-transport request whose buffer
/// header names where the answer goes).  The bus fills in the header's `+0x0c`
/// (an exchange id, echoed by the guest's response) and `+0x14` (the I/O address of 16 bytes
/// for the extended status).  A request that takes reply data also carries, after its
/// records, a reply-area descriptor `{u16 0x4800, u16 its length, u32 0}` at `reply_desc_at`,
/// whose address the bus fills in; all of it inside the record's own page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer {
    pub reply_desc_at: Option<usize>,
}

/// The guest's response to an inbound record, as its controller hears it.
#[derive(Debug, Clone, Copy)]
pub struct Taken<'a> {
    pub conn: u32,
    pub step: u64,
    /// The response doorbell's twelve wire bytes: `+2` flags (0x80: an extended status was
    /// stored), `+3` the status type (0x02 or 0x42 a completed response, 0xc2 an error
    /// completion: [`Taken::error`]), `+4` the exchange id, `+8` the status.
    pub wire: &'a [u8; 12],
    /// The record's buffer as the guest left it in its page.
    pub buffer: &'a [u8],
    /// The extended status the guest stored where the header's `+0x14` pointed, when the
    /// response says it stored one.
    pub ext: Option<[u8; 16]>,
    /// The reply area's bytes (the length its descriptor named), for a record that asked
    /// for an answer.
    pub reply: &'a [u8],
}

impl Taken<'_> {
    /// The response's status word (`+8`).
    pub fn status(&self) -> u32 {
        u32::from_be_bytes([self.wire[8], self.wire[9], self.wire[10], self.wire[11]])
    }

    /// Did the system end the record with an error completion (status type 0xc2)?  It then
    /// stored no extended status and no reply, whatever the status word says.
    pub fn error(&self) -> bool {
        self.wire[3] == 0xc2
    }
}

// ------------------------------------------------------- the last controller

/// The controller of LAST RESORT: it accepts every service and HALTS on the
/// first command, naming the service that reached it.
///
/// Never answer an I/O request we cannot answer correctly: a controller that
/// completed every command with no data would let an IPL load nothing and
/// cycle waiting for a console, with no line saying anything was wrong.  A
/// command that reaches the last controller means the topology is not what the
/// run declared, so it halts the bus with the bytes -- the second line of
/// defence behind the machine, which refuses to boot when a controller fails
/// to attach.
///
/// Note it still `accepts` everything: an IPCF OPEN that no real controller
/// claims must bind HERE rather than leave the connection controller-less, so
/// that the halt names the command and its block instead of the open.
pub struct LastResortIoa;

impl Ioa for LastResortIoa {
    fn name(&self) -> String {
        "NO controller attached (the last resort: it halts, it does not answer)".into()
    }

    fn accepts(&self, _s: ServiceSelector) -> bool {
        true
    }

    /// The last resort holds nothing.
    fn save_state(&self, _w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        Ok(())
    }

    fn load_state(&mut self, _r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        Ok(())
    }

    fn command(&mut self, cmd: &Command<'_>, _d: &mut DataIn<'_>) -> Outcome {
        Outcome::Halt(format!(
            "command {:#06x} on connection {} (service {:#06x}/{:#06x}) reached the LAST RESORT \
             controller: no real controller is attached for it, so the topology is not what the \
             run declared -- look for a `-- BUS: ... NOT attached` line at 0.5 s.  Answering it \
             would be a ghost IPL (standing policy: never answer an I/O request we cannot answer \
             correctly); {}",
            cmd.code, cmd.conn, cmd.selector.service, cmd.selector.qualifier, cmd.dump()
        ))
    }
}


// -- the state file (`solstice_formats::state`)
use solstice_formats::state::{Reader, State, StateError, Writer};

impl State for ConsoleEvent {
    fn put(&self, w: &mut Writer) {
        match self {
            ConsoleEvent::Write { step, conn, port, lu, lsid, kind, definite, frame } => {
                w.u8(0);
                w.put(&(*step, *conn, *port, *lu, *lsid));
                w.put(kind);
                w.bool(*definite);
                w.bytes(frame);
            }
            ConsoleEvent::Discard { step, port, lu, reason, records } => {
                w.u8(1);
                w.put(&(*step, *port, *lu));
                w.str(reason);
                w.put(records);
            }
            ConsoleEvent::Repaint { step, port, lu, why } => {
                w.u8(2);
                w.put(&(*step, *port, *lu));
                w.str(why);
            }
            ConsoleEvent::Availability { step, port, lu, system_available, what } => {
                w.u8(3);
                w.put(&(*step, *port, *lu));
                w.bool(*system_available);
                w.str(what);
            }
            ConsoleEvent::Rejected { step, port, lu, sense, why } => {
                w.u8(4);
                w.put(&(*step, *port, *lu));
                w.u32(*sense);
                w.str(why);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(match r.u8()? {
            0 => {
                let (step, conn, port, lu, lsid) = r.get()?;
                ConsoleEvent::Write { step, conn, port, lu, lsid, kind: r.get()?, definite: r.bool()?, frame: r.bytes()?.to_vec() }
            }
            1 => {
                let (step, port, lu) = r.get()?;
                ConsoleEvent::Discard { step, port, lu, reason: r.str()?, records: r.get()? }
            }
            2 => {
                let (step, port, lu) = r.get()?;
                ConsoleEvent::Repaint { step, port, lu, why: r.str()? }
            }
            3 => {
                let (step, port, lu) = r.get()?;
                ConsoleEvent::Availability { step, port, lu, system_available: r.bool()?, what: r.str()? }
            }
            4 => {
                let (step, port, lu) = r.get()?;
                ConsoleEvent::Rejected { step, port, lu, sense: r.u32()?, why: r.str()? }
            }
            _ => return Err(r.error("not a console event")),
        })
    }
}

impl State for Note {
    fn put(&self, w: &mut Writer) {
        match self {
            Note::Line(s) => {
                w.u8(0);
                w.str(s);
            }
            Note::Console(c) => {
                w.u8(1);
                w.put(c);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(match r.u8()? {
            0 => Note::Line(r.str()?),
            1 => Note::Console(r.get()?),
            _ => return Err(r.error("not a note")),
        })
    }
}

impl State for Notes {
    fn put(&self, w: &mut Writer) {
        w.put(&self.0);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(Notes(r.get()?))
    }
}

impl State for Reply {
    fn put(&self, w: &mut Writer) {
        match self {
            Reply::StationId(v) => {
                w.u8(0);
                w.u32(*v);
            }
            Reply::Blob(b) => {
                w.u8(1);
                w.raw(b);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(match r.u8()? {
            0 => Reply::StationId(r.u32()?),
            1 => Reply::Blob(r.get()?),
            _ => return Err(r.error("not a reply")),
        })
    }
}

solstice_formats::state_struct!(Completion { ticket, status, reply, data_in });
solstice_formats::state_struct!(Answer { reply_desc_at });
solstice_formats::state_struct!(InboundRecord { class, mtype, msgdata, buffer, spill, conn, why, from_unit, answer });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipcf::ServiceSelector;

    struct Nothing;
    impl Ioa for Nothing {
        fn name(&self) -> String {
            "nothing".into()
        }
        fn accepts(&self, _s: ServiceSelector) -> bool {
            false
        }
        fn command(&mut self, _c: &Command<'_>, _d: &mut DataIn<'_>) -> Outcome {
            Outcome::Halt("the null controller answers nothing".into())
        }
    }

    #[test]
    fn a_write_kind_is_kept_as_its_name_the_old_snapshots_spelling() {
        use solstice_devices::display::ReadKind;
        let kinds = [WriteKind::Display, WriteKind::Print, WriteKind::Read(ReadKind::Query), WriteKind::Read(ReadKind::MdtFields)];
        for k in kinds {
            let mut w = Writer::new();
            w.put(&k);
            let bytes = w.into_bytes();
            // the encoding an `Option<String>` of the name had
            let mut old = Writer::new();
            old.put(&match k {
                WriteKind::Display => None,
                k => Some(k.name().to_string()),
            });
            assert_eq!(bytes, old.into_bytes(), "{k:?}");
            let mut r = Reader::new(&bytes, "kind");
            assert_eq!(r.get::<WriteKind>().unwrap(), k);
        }
        let mut w = Writer::new();
        w.put(&Some("Sideways".to_string()));
        let bytes = w.into_bytes();
        assert!(Reader::new(&bytes, "kind").get::<WriteKind>().is_err(), "a name no kind has is refused");
    }

    #[test]
    fn a_command_reads_its_block_without_panicking_on_a_short_one() {
        let blk = [0x00u8, 0x28, 0x01, 0x00];
        let c = Command {
            code: 0x0100,
            block: &blk,
            data_out: &[],
            conn: 1,
            selector: ServiceSelector::new(5, 5),
            activation: 0,
            request_id: 0x1a000,
            step: 10,
        };
        assert_eq!(c.block_len(), Some(0x28));
        assert_eq!(c.u16_at(2), Some(0x0100));
        assert_eq!(c.u32_at(4), None);
    }

    #[test]
    fn the_default_controller_ticks_nothing() {
        let mut n = Nothing;
        assert!(n.tick(1).is_empty());
        assert_eq!(n.next_deadline(), None);
    }

    /// The controller that is reached when no real one is attached must HALT,
    /// naming the command, not complete it.  A completed command with no data is
    /// a ghost IPL.
    #[test]
    fn the_last_resort_controller_halts_on_the_first_command_instead_of_completing_it() {
        let mut last = LastResortIoa;
        // It still claims every service, so an unclaimed open binds here and the
        // halt can name the COMMAND rather than the open.
        assert!(last.accepts(ServiceSelector::new(4, 0)));
        assert!(last.accepts(ServiceSelector::new(0x28, 0x1234)));
        let blk = [0x00u8, 0x28, 0x11, 0x00];
        let cmd = Command {
            code: 0x1100, // Read DASD Parameters: the B IPL's first storage command
            block: &blk,
            data_out: &[],
            conn: 3,
            selector: ServiceSelector::new(8, 0),
            activation: 0,
            request_id: 0x1a000,
            step: 24_000_000,
        };
        let mut mem = crate::mem::FlatMemory::new();
        let mut sink = DataIn::new(Vec::new(), &mut mem);
        match last.command(&cmd, &mut sink) {
            Outcome::Halt(why) => {
                assert!(why.contains("0x1100"), "the halt must name the command: {why}");
                assert!(why.contains("LAST RESORT"), "{why}");
                assert!(why.contains("NOT attached"), "it must point at the attach line: {why}");
            }
            other => panic!("the last resort controller ANSWERED: {other:?}"),
        }
        assert_eq!(sink.written(), 0, "it writes nothing into the guest either");
    }
}
