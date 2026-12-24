//! The IOP's own control connection: the commands that are about the I/O
//! processor rather than about any unit hanging off it.
//!
//! `0x0332` Resource Scan Table, `0x0330` Read VPD, `0x07ff` and `0x0aa3`
//! **activate** all arrive on IPCF connection 1, whose open carried the service
//! selector `0x0005/0x0005`, and all complete with the same status.
//!
//! The activate is an IOP command, not a workstation one: both activates arrive on
//! the control connection and **the first arrives before the workstation connection
//! is opened at all**.  Nothing crosses from it into the station or session tables:
//! failing it deletes the guest's twinax line and station objects and every console
//! object.

use solstice_bus::declared::{Declared, STATUS_COMPLETED, STATUS_NACK};
use solstice_bus::ioa::{Command, Completion, InboundRecord, Ioa, Outcome, Reply};
use solstice_bus::ring::REPLY_BLOB_LEN;
use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::rrcb::DataIn;

use crate::declarations::{vpd_reply, Topology, RST_ENTRY};
use crate::workstation::{
    msgdata, BUFFER_DATA_IN_FLAGS, BUFFER_REQUEST_DESC, BUFFER_TOTAL_LEN, RECORD_CLASS, RECORD_TYPE,
};

pub mod code {
    /// Resource Scan Table — DMA'd rather than replied.
    pub const RST: u16 = 0x0332;
    /// Read VPD.
    pub const READ_VPD: u16 = 0x0330;
    /// `0x07ff`.  The block is not decoded (the `0x00410750` inside it is
    /// unexplained) and nothing is read back, so the honest answer is the status
    /// and no data.
    pub const AFP: u16 = 0x07ff;
    /// Activate — brings the twinax stack up, and each task layer of a LAN
    /// port.  Answered with an activation id (`Activation`).
    pub const ACTIVATE: u16 = 0x0aa3;
    /// Deactivate — `000c 0aa4 0000 0000 <activation id>`: the system ends an
    /// activation whose id it was answered with -- a LAN port's task layers as its
    /// line varies off.  The id is at block `+0x08`.  (The console's activations are
    /// answered without an id, and OS/400 sends no Deactivate for them.)
    pub const DEACTIVATE: u16 = 0x0aa4;
    /// StartMeas — the operating system's storage tuner asking the IOP to start
    /// its DASD measurements.  Answered NOT COMPLETED, so the guest takes its
    /// failed-start path and (V4R5) `0x0442` RetrieveMeas is never asked.
    pub const START_MEAS: u16 = 0x0441;
    /// RetrieveMeas — the measurement data, 204 bytes the licensed internal code
    /// never parses (its handler forwards the completion status to the requester).
    /// V3R6 asks it during the OS/400 install's storage-management recovery; it is
    /// answered NOT COMPLETED like StartMeas: this IOP keeps no measurements.
    pub const RETRIEVE_MEAS: u16 = 0x0442;
    /// StopMeas — the guest's cleanup after the failed StartMeas; its response
    /// handler reads only the two gates, and a completed status takes the clean
    /// branch.
    pub const STOP_MEAS: u16 = 0x0443;
    /// `0x0a11` -- OS/400 V1's stand-alone install sends a disk controller's microcode load
    /// (block `+0x0c` the load id, e.g. `82700281`; `+0x1c` the piece length, data-out
    /// `0x8000` bytes) to the IOP's control function.  Accepted and completed, the data
    /// dropped (solstice's disk controller runs no microcode).  Semantics from that use only.
    pub const LOAD_MICROCODE: u16 = 0x0a11;
}

/// One `0x0aa3` Activate the IOP answered.
///
/// The system reads the activation id from the op-end's reply blob, bytes 0..4
/// (gate `rec+0x0e` = `0x81`, as an open's reply), and later names the activation
/// by it: an IPCF open to a task layer carries it at open block `+0x0e`.  An id of
/// 0 -- what a completion with no blob gives -- names no activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activation {
    pub id: u32,
    /// Ended by a `0x0aa4` Deactivate.
    pub ended: bool,
    /// DATA-OUT `+0x0c`: the protocol the activated layer serves (9 on an
    /// Ethernet port's layers, 0 on the twinax ones).
    pub protocol: u8,
    /// DATA-OUT `+0x0d`: the task layer (4 the MAC, 1 the LLC on an Ethernet
    /// port).
    pub layer: u8,
    /// The connection the Activate came on: the IOP control connection, where the
    /// activated layer's own requests to the system go (a LAN port's MAC layer asks
    /// for its line's configuration there, `lan::config`).  `None` for an
    /// activation no connection carried (a test's).
    pub conn: Option<u32>,
    /// The system name the Activate carried (block `+6` its length: in the block at `+8`
    /// when 16 bytes or fewer, else the DATA-OUT: 0x14 bytes, bytes 0..8 the system's
    /// request, 12 the protocol, 13 the layer).  A GetConfig names the
    /// activation by it.
    pub name: Vec<u8>,
    /// The Activate's op-end is held until the activated layer has fetched its
    /// configuration ([`IopControlIoa::hold_for_config`]): `Some` while held, with the
    /// status to complete it with once the port says (`None` inside: not yet).
    pub held: Option<Option<u32>>,
}

/// Every activation the IOP answered, shared by the control connection (which
/// answers the activates) and the controllers whose connections are opened to
/// them (`Ioa::accepts_open`).
pub type ActivationLog = std::rc::Rc<std::cell::RefCell<Vec<Activation>>>;

/// A request a task layer of the IOP sends the system on the IOP's control connection (a task layer's
/// error notification, `0x0583`): its request block, its data (the DATA-IN record), and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpRequest {
    pub block: Vec<u8>,
    pub data: Vec<u8>,
    pub why: String,
}

/// The requests the controllers of the IOP's task layers queue for the control connection,
/// shared as the activations are; the control controller posts them at its next tick.
pub type UpRequests = std::rc::Rc<std::cell::RefCell<Vec<UpRequest>>>;

/// DATA-OUT offsets of the Activate.
pub mod activate_data_off {
    pub const PROTOCOL: usize = 0x0c;
    pub const LAYER: usize = 0x0d;
}

/// The op-end status of an Activate this IOP refuses: one naming a protocol it has no
/// task for (not the console's 0, not a LAN port's [`crate::lan::PROTOCOL_ETHERNET`]) --
/// IPX's assist task among them.  The IOP's error form: byte 0 = 3 (an error, the low
/// halfword the IOP's error-log id, 0 = none), byte 1 = the error class.  The system takes any
/// status whose byte 0 is not 1 as a failed activation (no activation id read), logs it, and
/// completes the request with `0xCC1003<class>`: class 1 gives `0xCC100301`, the same code it
/// gives an activate whose exchange failed.
pub const STATUS_ACTIVATE_REFUSED: Declared<u32> = Declared::new(
    0x0301_0000,
    "declared — an Activate for a protocol the IOP runs no task for is refused with the IOP's error form (byte 0 = 3, class 1, no error-log id); the system completes it as 0xCC100301, a failed activation, and opens nothing",
);

/// The first activation id this IOP hands out; each later one is the next.
/// Any nonzero value the IOP does not reuse will do (the control connection's
/// own open carries `0xffffffff`).
pub const FIRST_ACTIVATION_ID: u32 = 0x0001_0001;

// ------------------------------------------------- the auto-send direction
//
// The IOP speaks FIRST on its own connection too, not only the workstation's: an
// IOP-originated CCIOA request arrives the way a twinax PIU does (a type-`0x81`
// server-opstart record whose buffer holds a REQUEST record and a DATA-IN record)
// and the guest dispatches on the block's command halfword.  `0x0381` is Resource
// Alter: the guest reads `0x20` bytes of the request's data as a resource-table
// entry, tests the block's byte `+4` bit `0x80` for the REMOVE arm, and otherwise
// re-creates the resource -- which, for one that already exists, reaches the
// device's own resource-alter.  For the 6320 that copies the entry into the drive
// and, when the entry marks it operational, puts the drive in the state whose next
// action re-recognizes the volume (`0x0300` Continue, then the
// `0x0200`/`0x5c00`/`0x1001` recognition reads a vary-on issues).
//
// So on V4R4 to V5R1 a media change on a real 6320 reaches the optical volume table
// as a RESOURCE-STATUS ALTER from the IOP, not as anything on the optical connection.
// Without it they read a new disc through the old disc's directory until the device
// is varied off and on.  A release that polls the drive learns of the change from the
// drive's Report Status instead (`solstice_devices::optical`).

/// `block+0x02`: the Resource-Alter command, `0x0381`.
pub const RESALT_COMMAND: Declared<u16> = Declared::new(
    0x0381,
    "required — the Resource-Alter command halfword the guest's IOP-request dispatch switches on",
);

/// `block+0x00`: the ResAlt block is 12 bytes.
pub const RESALT_BLOCK_LEN: Declared<u16> =
    Declared::new(0x000c, "required — the Resource-Alter block's length, its first halfword");

/// `block+0x04` bit `0x80`: REMOVE the resource (else add / alter).
pub const RESALT_FLAG_REMOVE: Declared<u8> = Declared::new(
    0x80,
    "required — block+4 bit 0x80 selects the guest's remove arm; clear re-creates the resource",
);

/// How many bytes of DATA-IN the guest's resource-alter reads: one resource-table entry.
pub const RESALT_DATA_LEN: Declared<usize> = Declared::new(
    RST_ENTRY,
    "required — the guest's resource-alter reads 0x20 bytes of DATA-IN: one resource-table entry",
);

/// `block+0x08..0x0b`: the DATA LENGTH the IOP sends with the ResAlt.  The guest
/// keeps bytes 8..11 of the 12-byte block as the length of the data behind the
/// request (`> 0x20` -> `0x1014`; an offset past it -> `0xC00B`; a read wanting more
/// than it holds -> `0xC00D`, "short"), so with zeros there the 0x20-byte entry
/// read comes back short and the guest takes its error arm.  The block's three
/// fields are the flags, a halfword, and the data length.
pub const RESALT_BLOCK_DATA_LEN_OFF: usize = 0x08;

/// The ResAlt request block: `00 0c 03 81 FL 00 00 00 00 00 00 20`.
pub fn resalt_block(remove: bool) -> Vec<u8> {
    let mut b = vec![0u8; RESALT_BLOCK_LEN.value() as usize];
    b[0x00..0x02].copy_from_slice(&RESALT_BLOCK_LEN.value().to_be_bytes());
    b[0x02..0x04].copy_from_slice(&RESALT_COMMAND.value().to_be_bytes());
    if remove {
        b[0x04] |= RESALT_FLAG_REMOVE.value();
    }
    let n = RESALT_BLOCK_DATA_LEN_OFF;
    b[n..n + 4].copy_from_slice(&(RESALT_DATA_LEN.value() as u32).to_be_bytes());
    b
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn round_up8(n: usize) -> usize {
    (n + 7) & !7
}

/// An auto-send buffer's header, before its REQUEST record.
pub const AUTOSEND_HEADER_LEN: usize = 0x18;
/// Where the REQUEST record's block starts: after the header and the record's 4-byte descriptor.
pub const AUTOSEND_BLOCK_AT: usize = AUTOSEND_HEADER_LEN + 4;

/// The whole server-opstart buffer of an IOP auto-send: the buffer header, a
/// type-1 REQUEST record carrying `block`, then a type-3 DATA-IN record
/// carrying `data`.  The same walk the workstation's `compose_buffer` is
/// checked against (`0x18 -> 0x18+round_up(len+4,8) -> … == MLEN`); only
/// the block and the data differ.
pub fn compose_autosend(block: &[u8], data: &[u8]) -> Vec<u8> {
    let req = round_up8(block.len() + 4);
    let total = AUTOSEND_HEADER_LEN + req + round_up8(data.len() + 4);
    let mut b = vec![0u8; total];
    b[0x00..0x02].copy_from_slice(&BUFFER_TOTAL_LEN.value().to_be_bytes());
    // BASE+0x02..0x17 are skipped, not read.
    let mut desc = *BUFFER_REQUEST_DESC.get();
    desc[2..4].copy_from_slice(&(block.len() as u16).to_be_bytes());
    b[AUTOSEND_HEADER_LEN..AUTOSEND_BLOCK_AT].copy_from_slice(&desc);
    b[AUTOSEND_BLOCK_AT..AUTOSEND_BLOCK_AT + block.len()].copy_from_slice(block);
    let d = AUTOSEND_HEADER_LEN + req;
    b[d..d + 2].copy_from_slice(BUFFER_DATA_IN_FLAGS.get());
    b[d + 2..d + 4].copy_from_slice(&(data.len() as u16).to_be_bytes());
    b[d + 4..d + 4 + data.len()].copy_from_slice(data);
    b
}

/// The block and the data of a buffer [`compose_autosend`] made, for a port that sends the same
/// record up in another transport's envelope (the CISC 2617's); `None` when `buf` is not one.
pub fn autosend_parts(buf: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let be16 = |o: usize| buf.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize);
    let n = be16(AUTOSEND_HEADER_LEN + 2)?;
    let block = buf.get(AUTOSEND_BLOCK_AT..AUTOSEND_BLOCK_AT + n)?.to_vec();
    let d = AUTOSEND_HEADER_LEN + round_up8(n + 4);
    let m = be16(d + 2)?;
    let data = buf.get(d + 4..d + 4 + m)?.to_vec();
    Some((block, data))
}

/// The controller on the IOP's own connection.
pub struct IopControlIoa {
    topology: Topology,
    /// Whether Read VPD is ANSWERED WITH DATA.
    ///
    /// Default ON: the reply is the declared record (`vpd_reply`), every byte the
    /// controller has no value for zero.  Answering "completed" with nothing written
    /// leaves the system parsing whatever its reply buffer last held -- a display
    /// station's keyboard identification and capability flags among them -- so an
    /// empty completion is worse than a declared zero.  Off remains a choice.
    vpd_fill: bool,
    /// Blocks we answered without decoding, kept so a run can report them.
    unexplained: Vec<String>,
    pub activates: u32,
    /// Activates refused ([`STATUS_ACTIVATE_REFUSED`]).
    pub activates_refused: u32,
    /// Every activation answered, in order.
    activations: ActivationLog,
    pub rst_bytes: usize,
    pub vpd_bytes: usize,
    /// The IPCF connection the IOP's own commands arrive on -- the one an
    /// auto-send must go back out on.  Learned from the first command served
    /// (the guest opens it with `0x0005/0x0005` and its first command is the
    /// `0x0332` RST scan); cleared when that connection closes.
    conn: Option<u32>,
    /// Auto-sends composed and not yet handed to the bus.
    pending: Vec<InboundRecord>,
    notes: solstice_bus::ioa::Notes,
    /// Resource-Alter auto-sends handed to the bus, for the run report.
    pub resource_alters: u32,
    /// Requests the task layers queued ([`IopControlIoa::up_requests`]), and how many went up.
    up: UpRequests,
    pub requests_up: u32,
    /// Set by [`IopControlIoa::with_resalt_policy`]: `Some(f)` overrides
    /// entry[0x1c] of a media-change ResAlt entry (e.g. 0x80 to drop the load-source
    /// bit 0x10, which the guest clears itself before re-creating the resource).
    /// `None` = the unit's own flags.
    resalt_flags: Option<u8>,
    /// Hold a LAN port's MAC-layer activates until the port has fetched the line's
    /// configuration ([`IopControlIoa::hold_for_config`]).
    hold_for_config: bool,
    /// Activates held: their ticket and activation id.
    held: Vec<(u64, u32)>,
    /// Set by [`IopControlIoa::with_resalt_policy`]: send the resource-table entry
    /// IN the request record as well (length field 0x2c = the 12-byte header plus
    /// one entry); the guest asks for up to 0x2c bytes and logs a short read when it
    /// gets 12.  The default form is the 12-byte block with the entry as DATA-IN.
    resalt_inline_entry: bool,
}

impl IopControlIoa {
    pub fn new(topology: Topology) -> IopControlIoa {
        IopControlIoa {
            topology,
            vpd_fill: true,
            unexplained: Vec::new(),
            activates: 0,
            activates_refused: 0,
            activations: ActivationLog::default(),
            rst_bytes: 0,
            vpd_bytes: 0,
            conn: None,
            pending: Vec::new(),
            notes: solstice_bus::ioa::Notes::default(),
            resource_alters: 0,
            up: UpRequests::default(),
            requests_up: 0,
            resalt_flags: None,
            resalt_inline_entry: false,
            hold_for_config: false,
            held: Vec::new(),
        }
    }

    /// The held Activates are gone with their connection: their activations end unanswered.
    fn drop_held(&mut self) {
        let mut log = self.activations.borrow_mut();
        for (_, id) in self.held.drain(..) {
            if let Some(a) = log.iter_mut().find(|a| a.id == id) {
                a.held = None;
                a.ended = true;
            }
        }
    }

    /// A LAN port is attached whose MAC layer fetches its line's configuration (GetConfig,
    /// `lan::config`): hold each MAC-layer activate's op-end until the port says it has it --
    /// the system answers a GetConfig only while that activate is unanswered.  Without a
    /// port, an activate held would never be answered.
    pub fn hold_for_config(&mut self, on: bool) {
        self.hold_for_config = on;
    }

    /// The two ResAlt policy arms, handed in as typed arguments.
    /// See the fields.  Both are reported in the queued line either way.
    pub fn with_resalt_policy(mut self, flags: Option<u8>, inline_entry: bool) -> IopControlIoa {
        self.resalt_flags = flags;
        self.resalt_inline_entry = inline_entry;
        self
    }

    /// Arm the VPD data reply.  See the field.
    pub fn with_vpd_fill(mut self, on: bool) -> IopControlIoa {
        self.vpd_fill = on;
        self
    }

    pub fn topology(&self) -> &Topology {
        &self.topology
    }

    /// Request blocks answered without being decoded — `0x07ff`'s, and the
    /// activate's 44 bytes.  Nothing reads them back, so answering is safe;
    /// reporting them is how they stop being invisible.
    pub fn unexplained(&self) -> &[String] {
        &self.unexplained
    }

    /// The activations answered so far, in order -- the shared log.
    pub fn activations(&self) -> ActivationLog {
        self.activations.clone()
    }

    /// The queue a task layer's controller puts its requests to the system on.
    pub fn up_requests(&self) -> UpRequests {
        self.up.clone()
    }

    /// A queued request as the record that carries it up: a server-opstart record whose
    /// buffer is a REQUEST record with the block and a DATA-IN record with the data, as a
    /// ResAlt goes.
    fn request_record(conn: u32, r: UpRequest) -> InboundRecord {
        let buffer = compose_autosend(&r.block, &r.data);
        let mut m = vec![0u8; msgdata::LEN];
        m[msgdata::MLEN..msgdata::MLEN + 2].copy_from_slice(&(buffer.len() as u16).to_be_bytes());
        m[msgdata::TYPE] = RECORD_TYPE.value();
        InboundRecord {
            class: RECORD_CLASS.value(),
            mtype: RECORD_TYPE.value(),
            msgdata: m,
            buffer,
            conn,
            why: r.why,
            spill: Vec::new(),
            from_unit: None,
            answer: None,
        }
    }

    /// The IPCF connection the IOP's own commands have been arriving on.
    pub fn control_conn(&self) -> Option<u32> {
        self.conn
    }

    /// Report one resource ALTERED to the guest: queue a `0x0381` ResAlt auto-send
    /// carrying `entry` (a resource-table entry, the same 32 bytes the boot RST
    /// declared for it, with whatever status bits changed).  `remove` takes the
    /// resource-alter's other arm and deletes the resource instead.
    ///
    /// The record is posted at the bus's next tick (`tick`); `next_deadline`
    /// asks for one immediately.  Refused, never dropped, when no command has
    /// yet named the IOP-control connection: an auto-send needs a router key
    /// and there is none to give it.
    pub fn resource_alter(&mut self, entry: [u8; RST_ENTRY], remove: bool, why: &str) -> Result<String, String> {
        let Some(conn) = self.conn else {
            return Err(
                "no IOP-control connection has carried a command yet (the RST scan opens it): \
                 there is no connection to post a ResAlt auto-send on"
                    .into(),
            );
        };
        // The two policy arms (the `resalt_*` fields, set by `with_resalt_policy`),
        // both reported in the queued line.
        let mut entry = entry;
        if let Some(f) = self.resalt_flags {
            entry[0x1c] = f;
        }
        let inline_entry = self.resalt_inline_entry;
        let mut block = resalt_block(remove);
        if inline_entry {
            block.extend_from_slice(&entry);
            let n = block.len() as u16;
            block[0..2].copy_from_slice(&n.to_be_bytes());
        }
        let buffer = compose_autosend(&block, &entry);
        let mut m = vec![0u8; msgdata::LEN];
        m[msgdata::HEAD] = 0x00;
        m[msgdata::MLEN..msgdata::MLEN + 2].copy_from_slice(&(buffer.len() as u16).to_be_bytes());
        m[msgdata::TYPE] = RECORD_TYPE.value();
        let key = u32::from_be_bytes([entry[0], entry[1], entry[2], entry[3]]);
        let line = format!(
            "ResAlt auto-send queued on connection {conn}: {} resource {key:#010x} (entry[0x1c] = {:#04x}, request record {} bytes{}) -- {why}",
            if remove { "REMOVE" } else { "alter" },
            entry[0x1c],
            block.len(),
            if inline_entry { " with the entry in-line" } else { "" }
        );
        self.pending.push(InboundRecord {
            class: RECORD_CLASS.value(),
            mtype: RECORD_TYPE.value(),
            msgdata: m,
            buffer,
            conn,
            why: why.to_string(),
            spill: Vec::new(),
            from_unit: None,
            answer: None,
        });
        Ok(line)
    }

    #[cfg(test)]
    fn note_for_test(&mut self, code: u16) {
        self.unexplained.push(format!("{code:#06x} block (test)"));
    }

    fn note(&mut self, cmd: &Command<'_>) {
        if self.unexplained.len() < 32 {
            self.unexplained.push(format!(
                "{:#06x} block {}",
                cmd.code,
                cmd.block.iter().map(|b| format!("{b:02x}")).collect::<String>()
            ));
        }
    }
}

impl Ioa for IopControlIoa {
    /// The control connection's state, and the activation log and the requests up it shares
    /// with the LAN port (their contents, written once, here; the port keeps its handles).  The
    /// topology is the declaration's, rebuilt.
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        w.bool(self.vpd_fill);
        w.put(&self.unexplained);
        w.u32(self.activates);
        w.u32(self.activates_refused);
        w.put(&*self.activations.borrow());
        w.put(&self.rst_bytes);
        w.put(&self.vpd_bytes);
        w.put(&self.conn);
        w.put(&self.pending);
        w.put(&self.notes);
        w.u32(self.resource_alters);
        w.put(&*self.up.borrow());
        w.u32(self.requests_up);
        w.put(&self.resalt_flags);
        w.bool(self.hold_for_config);
        w.put(&self.held);
        w.bool(self.resalt_inline_entry);
        Ok(())
    }

    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.vpd_fill = r.bool()?;
        self.unexplained = r.get()?;
        self.activates = r.u32()?;
        self.activates_refused = r.u32()?;
        *self.activations.borrow_mut() = r.get()?;
        self.rst_bytes = r.get()?;
        self.vpd_bytes = r.get()?;
        self.conn = r.get()?;
        self.pending = r.get()?;
        self.notes = r.get()?;
        self.resource_alters = r.u32()?;
        *self.up.borrow_mut() = r.get()?;
        self.requests_up = r.u32()?;
        self.resalt_flags = r.get()?;
        self.hold_for_config = r.bool()?;
        self.held = r.get()?;
        self.resalt_inline_entry = r.bool()?;
        Ok(())
    }

    fn name(&self) -> String {
        "IOP control".into()
    }

    fn accepts(&self, selector: ServiceSelector) -> bool {
        selector == ServiceSelector::IOP_CONTROL
    }

    /// The IOP's own connection names the IOP (`0xffffffff`); the same pair opened to the
    /// console's activation is the workstation controller's (`WorkstationIoa::accepts_open`).
    fn accepts_open(&self, selector: ServiceSelector, activation: u32) -> bool {
        self.accepts(selector) && activation != solstice_bus::ipcf::CONSOLE_ACTIVATION
    }

    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.conn = Some(cmd.conn);
        match cmd.code {
            code::RST => match self.topology.write_rst(data_in) {
                Ok(n) => {
                    self.rst_bytes = n;
                    Outcome::Complete { status: STATUS_COMPLETED.value() }
                }
                Err(e) => Outcome::Decline(e.to_string()),
            },
            code::READ_VPD if !self.vpd_fill => {
                // Completed, no data: the declared choice with the fill off.
                self.notes.push(format!(
                    "IOP| step {} Read VPD (no data): block {}",
                    cmd.step,
                    cmd.block.iter().map(|b| format!("{b:02x}")).collect::<String>()
                ));
                Outcome::Complete { status: STATUS_COMPLETED.value() }
            }
            code::READ_VPD => {
                // The length asked for is block+0x10.  The reply RECORD's own
                // format is not decoded; `vpd_reply` carries that admission and
                // its `Declared` fields.
                let want = cmd.u32_at(0x10).unwrap_or(0) as usize;
                if want == 0 {
                    return Outcome::Decline("the Read VPD block asks for 0 bytes".into());
                }
                if data_in.capacity() < want {
                    return Outcome::Decline(format!(
                        "the VPD buffer holds {:#x} and the block asked for {want:#x}",
                        data_in.capacity()
                    ));
                }
                // The request's local name (block+0x08, 8 bytes) is what the guest
                // copied from the resource's RST entry +0x04: our key, in the low
                // word.  A name the topology does not declare -- the IOP's own
                // read, or a zero name -- gets the generic record.
                let name = cmd.u32_at(0x0c).unwrap_or(0);
                let unit = self.topology.unit_with_key(name);
                let kind = unit.map(|r| r.vpd).unwrap_or_default();
                self.vpd_bytes = data_in.put(&vpd_reply(want, kind));
                self.notes.push(format!(
                    "IOP| step {} Read VPD (declared record, {:?} for {}): block {}",
                    cmd.step,
                    kind,
                    match unit {
                        Some(r) => format!("key {name:#010x} {}", r.ccin),
                        None => format!("name {name:#010x}, no such resource"),
                    },
                    cmd.block.iter().map(|b| format!("{b:02x}")).collect::<String>()
                ));
                Outcome::Complete { status: STATUS_COMPLETED.value() }
            }
            code::ACTIVATE => {
                // The guest's activate response gates `[r31+0x34] == 0`,
                // `(status>>24)&0xff == 1` and `(status>>16)&0xff == 0` — which
                // the declared completed status satisfies — and takes the
                // activation id from the reply blob.
                self.activates += 1;
                self.note(cmd);
                let name_len = cmd.u16_at(6).unwrap_or(0) as usize;
                let name = if name_len <= 16 {
                    cmd.block.get(8..8 + name_len).unwrap_or(&[]).to_vec()
                } else {
                    cmd.data_out.get(..name_len).unwrap_or(cmd.data_out).to_vec()
                };
                let mut a = Activation {
                    id: FIRST_ACTIVATION_ID + self.activations.borrow().len() as u32,
                    ended: false,
                    protocol: cmd.data_out.get(activate_data_off::PROTOCOL).copied().unwrap_or(0),
                    layer: cmd.data_out.get(activate_data_off::LAYER).copied().unwrap_or(0),
                    conn: Some(cmd.conn),
                    name,
                    held: None,
                };
                // A protocol the IOP has no task for (the console's is 0, a LAN port's
                // layers 9): refused, no activation id -- nothing can be opened to it.  IPX's
                // assist task would be one; the system does not ask for it on its own
                // (lan::ipx), a guest that does gets the failed activation.
                if a.protocol != 0 && a.protocol != crate::lan::PROTOCOL_ETHERNET {
                    self.activates_refused += 1;
                    self.notes.push(format!(
                        "IOP| ! step {} activate REFUSED (protocol {}, layer {}): this IOP runs no task for \
                         that protocol -- completed {:#010x}, no activation id: {}",
                        cmd.step,
                        a.protocol,
                        a.layer,
                        STATUS_ACTIVATE_REFUSED.value(),
                        cmd.dump()
                    ));
                    return Outcome::Complete { status: STATUS_ACTIVATE_REFUSED.value() };
                }
                // The console's activates (protocol 0) come on every run and are
                // answered as they always were: no line for them.
                if a.protocol != 0 {
                    self.notes.push(format!(
                        "IOP| step {} activate -> activation id {:#010x} (protocol {}, layer {}): {}",
                        cmd.step,
                        a.id,
                        a.protocol,
                        a.layer,
                        cmd.dump()
                    ));
                }
                let mut blob = [0u8; REPLY_BLOB_LEN];
                blob[..4].copy_from_slice(&a.id.to_be_bytes());
                let a_protocol = a.protocol;
                // The MAC layer fetches its configuration before it answers its activate,
                // and the system gives it only while the activate is unanswered: held, and
                // answered when the port says the layer has it (`lan::config`).
                let hold = self.hold_for_config
                    && a.protocol == crate::lan::PROTOCOL_ETHERNET
                    && a.layer == crate::lan::LAYER_MAC;
                let ticket = a.id as u64;
                if hold {
                    a.held = Some(None);
                    self.held.push((ticket, a.id));
                }
                self.activations.borrow_mut().push(a);
                if hold {
                    return Outcome::Pending { ticket };
                }
                // Only an activation for a protocol (a LAN port's task layers) is
                // answered with its id.  The console's activations name none and are
                // answered with the status alone: the system's install IPL takes no id there.
                if a_protocol == 0 {
                    return Outcome::Complete { status: STATUS_COMPLETED.value() };
                }
                Outcome::CompleteWith {
                    status: STATUS_COMPLETED.value(),
                    reply: Reply::Blob(blob),
                }
            }
            code::DEACTIVATE => {
                // A block too short to name its activation is not a Deactivate this IOP decodes:
                // halted, as every command it cannot read is.
                let Some(id) = cmd.u32_at(0x08) else {
                    return Outcome::Halt(format!(
                        "IOP control: the Deactivate block is shorter than its activation id ({})",
                        cmd.dump()
                    ));
                };
                // The system takes any Deactivate completion with status byte 0 of 0 or 1 as
                // done and checks no id: a retried vary off naming an id that ended (or one
                // never given) is answered the same, with a note.
                let mut log = self.activations.borrow_mut();
                match log.iter_mut().find(|a| a.id == id && !a.ended) {
                    Some(a) => {
                        a.ended = true;
                        // Its Activate still held (the MAC layer's, its configuration not yet
                        // fetched): the system ended what it never saw answered, so the Activate
                        // is answered now, failed -- no id, nothing can be opened to it -- at the
                        // next tick (`completions`), after this Deactivate's own op-end.
                        let held = a.held.is_some();
                        if held {
                            a.held = Some(Some(STATUS_ACTIVATE_REFUSED.value()));
                        }
                        // As with the activate: the console's (protocol 0) get no line.
                        if a.protocol != 0 {
                            self.notes.push(format!(
                                "IOP| step {} deactivate activation {id:#010x} (protocol {}, layer {}){}",
                                cmd.step,
                                a.protocol,
                                a.layer,
                                if held { ": its Activate, still held, is answered failed" } else { "" }
                            ));
                        }
                    }
                    None => self.notes.push(format!(
                        "IOP| step {} deactivate activation {id:#010x}, which this IOP never answered or \
                         already ended: answered as done",
                        cmd.step
                    )),
                }
                Outcome::Complete { status: STATUS_COMPLETED.value() }
            }
            code::AFP => {
                self.note(cmd);
                Outcome::Complete { status: STATUS_COMPLETED.value() }
            }
            code::START_MEAS | code::RETRIEVE_MEAS => {
                self.note(cmd);
                Outcome::Complete { status: STATUS_NACK.value() }
            }
            code::STOP_MEAS => {
                self.note(cmd);
                Outcome::Complete { status: STATUS_COMPLETED.value() }
            }
            code::LOAD_MICROCODE => {
                self.note(cmd);
                Outcome::Complete { status: STATUS_COMPLETED.value() }
            }
            other => Outcome::Halt(format!(
                "IOP control: {other:#06x} is not decoded ({})",
                cmd.dump()
            )),
        }
    }

    fn tick(&mut self, step: u64) -> Vec<InboundRecord> {
        let mut out: Vec<InboundRecord> = std::mem::take(&mut self.pending);
        for r in &out {
            self.resource_alters += 1;
            self.notes.push(format!(
                "IOP| step {step} auto-send handed to the bus on connection {}: {} bytes  {}",
                r.conn,
                r.buffer.len(),
                r.why
            ));
        }
        let queued: Vec<UpRequest> = self.up.borrow_mut().drain(..).collect();
        for r in queued {
            let code = u16::from_be_bytes([r.block[2], r.block[3]]);
            let Some(conn) = self.conn else {
                self.notes.push(format!(
                    "IOP| step {step} request {code:#06x} not sent: no IOP-control connection is open -- {}",
                    r.why
                ));
                continue;
            };
            self.requests_up += 1;
            self.notes.push(format!(
                "IOP| step {step} request {code:#06x} to the system on connection {conn}: block {} data {} -- {}",
                hex(&r.block),
                hex(&r.data),
                r.why
            ));
            out.push(Self::request_record(conn, r));
        }
        out
    }

    /// Held activates the port has released: answered now, with their id when the layer
    /// took its configuration, or failed.
    fn completions(&mut self) -> Vec<Completion> {
        let mut out = Vec::new();
        let mut log = self.activations.borrow_mut();
        self.held.retain(|&(ticket, id)| {
            let Some(a) = log.iter_mut().find(|a| a.id == id) else { return false };
            let Some(Some(status)) = a.held else { return true };
            a.held = None;
            let reply = if status == STATUS_COMPLETED.value() {
                let mut blob = [0u8; REPLY_BLOB_LEN];
                blob[..4].copy_from_slice(&id.to_be_bytes());
                Some(Reply::Blob(blob))
            } else {
                // A failed activate names no activation: nothing can be opened to it.
                a.ended = true;
                None
            };
            self.notes.push(format!(
                "IOP| activate for activation {id:#010x} (protocol {}, layer {}) answered {status:#010x}: its layer {}",
                a.protocol,
                a.layer,
                if reply.is_some() { "has its configuration" } else { "failed" }
            ));
            out.push(Completion { ticket, status, reply, data_in: Vec::new() });
            false
        });
        out
    }

    fn next_deadline(&self) -> Option<u64> {
        // An auto-send is due the moment it exists: the disc is already in
        // the drive.  A past deadline is the bus's next tick.
        let released = self.activations.borrow().iter().any(|a| matches!(a.held, Some(Some(_))));
        (!self.pending.is_empty() || released || !self.up.borrow().is_empty()).then_some(0)
    }

    fn connection_closed(&mut self, conn: u32) {
        if self.conn == Some(conn) {
            self.conn = None;
            self.pending.retain(|r| r.conn != conn);
            // The bus drops the Activates held on it; so does the log.
            self.drop_held();
        }
    }

    /// The control connection opened again: every activation answered before ends -- the
    /// system starting over names none of them again, and a LAN port's connections are no
    /// longer opened to them.
    fn reset(&mut self, step: u64) {
        self.drop_held();
        let mut ended = Vec::new();
        for a in self.activations.borrow_mut().iter_mut().filter(|a| !a.ended) {
            a.ended = true;
            if a.protocol != 0 {
                ended.push(format!("{:#010x} (protocol {}, layer {})", a.id, a.protocol, a.layer));
            }
        }
        if !ended.is_empty() {
            self.notes.push(format!(
                "IOP| step {step} control connection opened again: deactivate activation {} -- the system is starting over",
                ended.join(", ")
            ));
        }
    }

    fn drain_notes(&mut self) -> Vec<solstice_bus::ioa::Note> {
        self.notes.take()
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Activation { id, ended, protocol, layer, conn, name, held });
solstice_formats::state_struct!(UpRequest { block, data, why });

#[cfg(test)]
mod tests {
    /// The parts of a composed auto-send buffer are the block and the data it was made of.
    #[test]
    fn an_autosend_buffer_gives_back_its_block_and_data() {
        let (block, data) = (vec![0x00, 0x10, 0x41, 0x01, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1], vec![1, 2, 3, 4, 5]);
        assert_eq!(autosend_parts(&compose_autosend(&block, &data)), Some((block, data)));
        assert_eq!(autosend_parts(&[0; 8]), None);
    }

    use super::*;
    use crate::declarations::Resource;
    use crate::testing::{block12, Bench, IN};
    use solstice_bus::sink::Event;

    fn topology() -> Topology {
        Topology::new(vec![Resource::storage(0xFFFF_0000, "6756", "", "")])
    }

    fn bench() -> (Bench, u32) {
        let mut b = Bench::new(Box::new(IopControlIoa::new(topology())));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        (b, c)
    }

    fn bench_with_vpd() -> (Bench, u32) {
        let mut b = Bench::new(Box::new(IopControlIoa::new(topology()).with_vpd_fill(true)));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        (b, c)
    }

    /// OS/400 V1's stand-alone install sends the disk controller's microcode load here in
    /// pieces: each is completed, the data dropped.
    #[test]
    fn a_microcode_load_piece_is_completed() {
        let (mut b, c) = bench();
        let a = b.ring(c, &block12(code::LOAD_MICROCODE, 0x8000, 0x01ff_ffff), &[0x20; 0x40], &[]);
        assert_eq!(a.completed(), STATUS_COMPLETED.value());
    }

    #[test]
    fn activate_completes_with_the_status_its_response_gate_tests_for() {
        // A D IPL sends it twice, both on connection 1.
        let (mut b, c) = bench();
        let a = b.ring(c, &block12(code::ACTIVATE, 0, 0), &[], &[]);
        assert_eq!(a.completed(), STATUS_COMPLETED.value());
    }

    #[test]
    fn each_protocol_activate_is_answered_with_its_own_activation_id() {
        // The id rides in the op-end's reply blob, bytes 0..4, behind the 0x81
        // gate; the next activate gets the next id.
        let (mut b, c) = bench();
        let mut data = vec![0u8; 0x14];
        data[activate_data_off::PROTOCOL] = 9;
        let mut ids = Vec::new();
        for _ in 0..2 {
            let a = b.ring(c, &block12(code::ACTIVATE, 0, 0), &data, &[]);
            assert_eq!(a.completed(), STATUS_COMPLETED.value());
            let r = a.record.expect("an op-end record");
            assert_eq!(r[solstice_bus::ring::OFF_REPLY_GATE], solstice_bus::ring::REPLY_GATE_VAL);
            let at = solstice_bus::ring::OFF_REPLY_BLOB;
            ids.push(u32::from_be_bytes([r[at], r[at + 1], r[at + 2], r[at + 3]]));
        }
        assert_eq!(ids, [FIRST_ACTIVATION_ID, FIRST_ACTIVATION_ID + 1]);
    }

    #[test]
    fn an_activate_for_no_protocol_is_answered_without_an_id() {
        // The console's: the system's install IPL takes no id there.
        let (mut b, c) = bench();
        let a = b.ring(c, &block12(code::ACTIVATE, 0, 0), &[0u8; 0x14], &[]);
        assert_eq!(a.completed(), STATUS_COMPLETED.value());
        assert_eq!(a.record.unwrap()[solstice_bus::ring::OFF_REPLY_GATE], 0, "no reply blob");
    }

    #[test]
    fn an_activate_for_a_protocol_the_iop_has_no_task_for_is_refused_not_halted() {
        // IPX's assist task, or any other protocol but the console's and a LAN port's.
        let ioa = IopControlIoa::new(topology());
        let log = ioa.activations();
        let (ioa, iop) = crate::testing::Shared::new(ioa);
        let mut b = Bench::new(Box::new(ioa));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        for protocol in [2u8, 0x0b, 0xff] {
            let mut data = vec![0u8; 0x14];
            data[activate_data_off::PROTOCOL] = protocol;
            data[activate_data_off::LAYER] = 1;
            let a = b.ring(c, &block12(code::ACTIVATE, 0, 0), &data, &[]);
            assert_eq!(a.completed(), STATUS_ACTIVATE_REFUSED.value());
            assert_eq!(a.record.unwrap()[solstice_bus::ring::OFF_REPLY_GATE], 0, "no activation id");
        }
        assert!(log.borrow().is_empty(), "nothing to open a connection to");
        assert_eq!(iop.borrow().activates_refused, 3);
        assert!(b
            .sink
            .events
            .iter()
            .any(|e| matches!(e, Event::Trace(t) if t.starts_with("IOP| ! ") && t.contains("REFUSED"))));
        assert!(!b.sink.events.iter().any(|e| matches!(e, Event::Halt(_))));
        // The system's activate response reads a status whose byte 0 is not 1 as a failure.
        assert_ne!(STATUS_ACTIVATE_REFUSED.value() >> 24, 1);
        // A LAN port's layers are still answered with their ids.
        let mut data = vec![0u8; 0x14];
        data[activate_data_off::PROTOCOL] = crate::lan::PROTOCOL_ETHERNET;
        assert_eq!(b.ring(c, &block12(code::ACTIVATE, 0, 0), &data, &[]).completed(), STATUS_COMPLETED.value());
        assert_eq!(log.borrow().len(), 1);
        assert_eq!(log.borrow()[0].id, FIRST_ACTIVATION_ID);
    }

    #[test]
    fn only_a_protocol_activate_is_narrated() {
        let (mut b, c) = bench();
        let iop_lines = |b: &Bench| {
            b.sink
                .events
                .iter()
                .filter_map(|e| match e {
                    Event::Trace(t) if t.starts_with("IOP| ") => Some(t.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &[0u8; 0x14], &[]).completed();
        assert!(iop_lines(&b).is_empty(), "the console's activate: {:?}", iop_lines(&b));
        let mut data = vec![0u8; 0x14];
        data[activate_data_off::PROTOCOL] = 9;
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &data, &[]).completed();
        let lines = iop_lines(&b);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("protocol 9"), "{}", lines[0]);
        // And so with their deactivates: the console's gets no line, the LAN layer's names it.
        b.ring(c, &block12(code::DEACTIVATE, 0, FIRST_ACTIVATION_ID), &[], &[]).completed();
        assert!(iop_lines(&b).is_empty(), "the console's deactivate: {:?}", iop_lines(&b));
        b.ring(c, &block12(code::DEACTIVATE, 0, FIRST_ACTIVATION_ID + 1), &[], &[]).completed();
        let lines = iop_lines(&b);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("deactivate activation 0x00010002 (protocol 9, layer 0)"), "{}", lines[0]);
    }

    #[test]
    fn a_deactivate_ends_its_activation_and_a_repeated_or_unknown_one_is_answered_as_done() {
        let (mut b, c) = bench();
        let mut data = vec![0u8; 0x14];
        data[activate_data_off::PROTOCOL] = 9;
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &data, &[]).completed();
        let mut d = vec![0u8; 12];
        d[0..2].copy_from_slice(&12u16.to_be_bytes());
        d[2..4].copy_from_slice(&code::DEACTIVATE.to_be_bytes());
        d[8..12].copy_from_slice(&FIRST_ACTIVATION_ID.to_be_bytes());
        assert_eq!(b.ring(c, &d, &[], &[]).completed(), STATUS_COMPLETED.value());
        // Ending it again (a retried vary off) -- or ending one never answered -- is
        // answered as done: the system checks no id, only status byte 0.
        assert_eq!(b.ring(c, &d, &[], &[]).completed(), STATUS_COMPLETED.value());
        d[8..12].copy_from_slice(&0x0001_0077u32.to_be_bytes());
        assert_eq!(b.ring(c, &d, &[], &[]).completed(), STATUS_COMPLETED.value());
    }

    /// A Deactivate of an activation whose Activate is still held (a LAN port's MAC layer,
    /// its configuration never fetched): the Deactivate is answered done at once, and the
    /// held Activate is answered failed at the next tick -- no id, the activation ended, the
    /// bus parks nothing.  Without it the Activate stays parked until the connection closes.
    #[test]
    fn a_deactivate_of_a_held_activate_answers_it_failed_and_the_deactivate_done() {
        let mut control = IopControlIoa::new(topology());
        control.hold_for_config(true);
        let log = control.activations();
        let mut b = Bench::new(Box::new(control));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        let mut data = vec![0u8; 0x14];
        data[activate_data_off::PROTOCOL] = crate::lan::PROTOCOL_ETHERNET;
        data[activate_data_off::LAYER] = crate::lan::LAYER_MAC;
        let a = b.ring(c, &block12(code::ACTIVATE, 0, 0), &data, &[]);
        assert!(a.status.is_none() && a.halt.is_none(), "held for its configuration");
        assert_eq!(b.bus.units[0].parked(), 1);
        assert_eq!(log.borrow()[0].held, Some(None));

        b.ring(c, &block12(code::DEACTIVATE, 0, FIRST_ACTIVATION_ID), &[], &[]);
        b.settle(b.step + 100_000);
        let posted: Vec<u32> = b
            .sink
            .events
            .iter()
            .filter_map(|e| match e {
                Event::Posted { kind, status, .. } if *kind != "suopc" => Some(*status),
                _ => None,
            })
            .collect();
        assert_eq!(posted, [STATUS_COMPLETED.value(), STATUS_ACTIVATE_REFUSED.value()], "the Deactivate done, then the Activate failed");
        assert_eq!(b.bus.units[0].parked(), 0, "nothing stays parked");
        {
            let a = &log.borrow()[0];
            assert!(a.ended && a.held.is_none(), "{a:?}");
        }
        let lines: Vec<String> = b.sink.events.iter().filter_map(|e| match e {
            Event::Trace(t) if t.starts_with("IOP| ") => Some(t.clone()),
            _ => None,
        }).collect();
        assert!(lines.iter().any(|l| l.contains("deactivate activation 0x00010001 (protocol 9, layer 4): its Activate, still held, is answered failed")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("activate for activation 0x00010001 (protocol 9, layer 4) answered 0x03010000: its layer failed")), "{lines:?}");
        // Deactivated again: already ended, answered as done, and nothing more is posted.
        assert_eq!(b.ring(c, &block12(code::DEACTIVATE, 0, FIRST_ACTIVATION_ID), &[], &[]).completed(), STATUS_COMPLETED.value());
        assert_eq!(b.bus.units[0].parked(), 0);
    }

    #[test]
    fn a_deactivate_too_short_to_name_its_activation_halts() {
        let (mut b, c) = bench();
        let mut d = vec![0u8; 8];
        d[0..2].copy_from_slice(&8u16.to_be_bytes());
        d[2..4].copy_from_slice(&code::DEACTIVATE.to_be_bytes());
        let why = b.ring(c, &d, &[], &[]).halted().to_string();
        assert!(why.contains("shorter than its activation id"), "{why}");
    }

    // ---- the activates of a run ------------------------------------------------------------
    //
    // `(block, DATA-OUT)` of every `0x0aa3` an IPL sends, in order, as the trace records them.  The
    // console's (protocol 0) come first on every IPL; the LAN port's task layers (protocol
    // 9, layer 4 then layer 1) follow as a line varies on.  The DATA-OUT's leading bytes
    // are addresses in the guest and differ from run to run.  The block's `+0x18` word and
    // the LAN layers' `+0x24` word name the IOP to load: zeroed here (the port reads
    // only the activation's name in the DATA-OUT).

    /// V4R4: the console's two, then the LAN layers'.
    const V4R4_ACTIVATES: [(&str, &str); 4] = [
        ("002c0aa30000001400000000000000000000000000000000000000000000000000068c00c3d5e3d300000000",
         "e90c0aee4b05fa00000000000000000600000000"),
        ("002c0aa3400000140000000000000000000000000000000000000000000000000000000000000000c4c5e5c3",
         "e90c0aee4b060b00000000000000000600000000"),
        ("002c0aa300000014000000000000000000000000000000000000000000000000000000000000000000000000",
         "e90c0aee4b061280000000000904000000000000"),
        ("002c0aa300000014000000000000000000000000000000000000000000000000000000000000000000000000",
         "e90c0aee4b059e80000000000901000000000000"),
    ];

    /// V4R5: the console's two on each of three IPL phases (the last with a DATA-OUT whose
    /// `+0x13` is 0 rather than 6), then the LAN layers'.
    const V4R5_ACTIVATES: [(&str, &str); 8] = [
        ("002c0aa30000001400000000000000000000000000000000000000000000000000069800c3d5e3d300000000",
         "d781eb278309fb00000000000000000600000000"),
        ("002c0aa3400000140000000000000000000000000000000000000000000000000000000000000000c4c5e5c3",
         "d781eb27830a2900000000000000000600000000"),
        ("002c0aa30000001400000000000000000000000000000000000000000000000000069800c3d5e3d300000000",
         "d781eb2783001980000000000000000600000000"),
        ("002c0aa3400000140000000000000000000000000000000000000000000000000000000000000000c4c5e5c3",
         "d781eb2783001a00000000000000000600000000"),
        ("002c0aa30000001400000000000000000000000000000000000000000000000000069800c3d5e3d300000000",
         "d781eb278302a580000000000000000000000000"),
        ("002c0aa3400000140000000000000000000000000000000000000000000000000000000000000000c4c5e5c3",
         "d781eb2783028e80000000000000000600000000"),
        ("002c0aa300000014000000000000000000000000000000000000000000000000000000000000000000000000",
         "d781eb27830a2c00000000000904000000000000"),
        ("002c0aa300000014000000000000000000000000000000000000000000000000000000000000000000000000",
         "d781eb278309fb00000000000901000000000000"),
    ];

    fn unhex(s: &str) -> Vec<u8> {
        assert!(s.len() % 2 == 0, "{s}");
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// What an activate was answered: `(protocol, layer, the id in the reply blob)`.
    type Answered = (u8, u8, Option<u32>);

    /// Ring each activate; answer `(protocol, layer, the id in the reply blob or
    /// None when the op-end carries no blob)` per activate, and the log's ids.
    fn ring_activates(activates: &[(&str, &str)]) -> (Vec<Answered>, Vec<Activation>) {
        let ioa = IopControlIoa::new(topology());
        let log = ioa.activations();
        let mut b = Bench::new(Box::new(ioa));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        let mut out = Vec::new();
        for (block, data) in activates {
            let (block, data) = (unhex(block), unhex(data));
            assert_eq!(block.len(), 0x2c);
            assert_eq!(data.len(), 0x14);
            let a = b.ring(c, &block, &data, &[]);
            assert_eq!(a.completed(), STATUS_COMPLETED.value(), "{}", hex(&block));
            let r = a.record.expect("an op-end record");
            let id = if r[solstice_bus::ring::OFF_REPLY_GATE] == solstice_bus::ring::REPLY_GATE_VAL {
                let at = solstice_bus::ring::OFF_REPLY_BLOB;
                Some(u32::from_be_bytes([r[at], r[at + 1], r[at + 2], r[at + 3]]))
            } else {
                assert_eq!(r[solstice_bus::ring::OFF_REPLY_GATE], 0, "no reply blob, or the id's");
                None
            };
            out.push((data[activate_data_off::PROTOCOL], data[activate_data_off::LAYER], id));
        }
        let log = log.borrow().clone();
        (out, log)
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// The console's activates complete with no id; the LAN layers' each get an id, the
    /// next after the last one the log holds, and the log names them by protocol and layer.
    fn assert_activates(activates: &[(&str, &str)], consoles: usize) {
        let (answered, log) = ring_activates(activates);
        assert_eq!(log.len(), activates.len(), "every activate is logged");
        for (i, (protocol, layer, id)) in answered[..consoles].iter().enumerate() {
            assert_eq!((*protocol, *layer), (0, 0), "activate {i} is the console's");
            assert_eq!(*id, None, "the console's activate {i} is answered without an id");
        }
        let lan: Vec<_> = answered[consoles..].to_vec();
        let first = FIRST_ACTIVATION_ID + consoles as u32;
        assert_eq!(
            lan,
            vec![(9, 4, Some(first)), (9, 1, Some(first + 1))],
            "the LAN layers' ids, in order"
        );
        for (a, (protocol, layer, _)) in log[consoles..].iter().zip(&lan) {
            assert_eq!((a.protocol, a.layer, a.ended), (*protocol, *layer, false));
        }
        // No id handed out is 0 (names no activation) or reused.
        let ids: Vec<u32> = lan.iter().map(|(_, _, id)| id.unwrap()).collect();
        assert!(ids.iter().all(|&i| i != 0) && ids[0] != ids[1], "{ids:x?}");
    }

    #[test]
    fn the_v4r4_activates_give_ids_to_the_lan_layers_only() {
        assert_activates(&V4R4_ACTIVATES, 2);
    }

    #[test]
    fn the_v4r5_activates_give_ids_to_the_lan_layers_only() {
        // The console's six take no id.
        assert_activates(&V4R5_ACTIVATES, 6);
    }

    #[test]
    fn start_meas_is_nacked_and_stop_meas_completes() {
        // StartMeas takes the guest's failed-start path (so RetrieveMeas is
        // never asked); StopMeas's cleanup completes.
        let (mut b, c) = bench();
        let a = b.ring(c, &block12(code::START_MEAS, 0, 0), &[], &[]);
        assert_eq!(a.completed(), STATUS_NACK.value());
        let a = b.ring(c, &block12(code::STOP_MEAS, 0, 0), &[], &[]);
        assert_eq!(a.completed(), STATUS_COMPLETED.value());
        // V3R6 asks RetrieveMeas regardless; it is nacked the same way
        let a = b.ring(c, &block12(code::RETRIEVE_MEAS, 0, 0), &[], &[]);
        assert_eq!(a.completed(), STATUS_NACK.value());
    }

    #[test]
    fn the_workstation_selector_is_not_served_here() {
        let ioa = IopControlIoa::new(topology());
        assert!(ioa.accepts(ServiceSelector::IOP_CONTROL));
        assert!(!ioa.accepts(ServiceSelector::WORKSTATION));
        assert!(!ioa.accepts(ServiceSelector::STORAGE_DISK));
    }

    // ------------------------------------------------ the auto-send direction

    /// The 12-byte ResAlt block, and the REMOVE bit.
    #[test]
    fn the_resalt_block_is_twelve_bytes_of_000c_0381_the_data_length_and_the_remove_bit() {
        let b = resalt_block(false);
        assert_eq!(&b[..4], &[0x00, 0x0c, 0x03, 0x81]);
        assert_eq!(&b[4..8], &[0u8; 4]);
        assert_eq!(&b[8..12], &[0x00, 0x00, 0x00, 0x20], "the data length, bytes 8..11");
        let r = resalt_block(true);
        assert_eq!(r[4], 0x80, "the REMOVE bit is bit 0x80 of block+4");
        assert_eq!(&r[8..12], &[0x00, 0x00, 0x00, 0x20]);
    }

    /// The server-opstart buffer walk with a 12-byte block and a 32-byte entry:
    /// `0x18 -> 0x28 -> 0x50`.
    #[test]
    fn an_autosend_buffer_carries_the_block_as_the_request_and_the_entry_as_data_in() {
        let entry: [u8; 32] = core::array::from_fn(|i| 0xa0 + i as u8);
        let b = compose_autosend(&resalt_block(false), &entry);
        assert_eq!(b.len(), 0x50, "0x18 + round_up(12+4, 8) + round_up(32+4, 8)");
        assert_eq!(&b[0x00..0x02], &[0x10, 0x00], "the buffer's own declared total length");
        assert_eq!(&b[0x02..0x18], &[0u8; 0x16], "header bytes +2..+0x17 are not read");
        assert_eq!(&b[0x18..0x1c], &[0x30, 0x00, 0x00, 0x0c], "type 1 REQUEST, form 2, 12 bytes");
        assert_eq!(&b[0x1c..0x28], &resalt_block(false)[..], "the block the guest reads");
        assert_eq!(&b[0x28..0x2c], &[0x70, 0x00, 0x00, 0x20], "type 3 DATA-IN, form 2, 0x20 bytes");
        assert_eq!(&b[0x2c..0x4c], &entry, "the resource-table entry the guest reads 0x20 bytes of");
        assert_eq!(&b[0x4c..0x50], &[0u8; 4], "the round-up tail");
    }

    /// The in-line form: a 0x2c-byte request record (header + entry),
    /// the data-in copy still following it; the walk moves to 0x18+0x30+0x28.
    #[test]
    fn an_inline_entry_request_record_is_0x2c_bytes_and_the_data_in_copy_follows() {
        let entry: [u8; 32] = core::array::from_fn(|i| 0x40 + i as u8);
        let mut block = resalt_block(false);
        block.extend_from_slice(&entry);
        block[0..2].copy_from_slice(&0x002cu16.to_be_bytes());
        let b = compose_autosend(&block, &entry);
        assert_eq!(b.len(), 0x18 + 0x30 + 0x28);
        assert_eq!(&b[0x18..0x1c], &[0x30, 0x00, 0x00, 0x2c]);
        assert_eq!(&b[0x1c..0x20], &[0x00, 0x2c, 0x03, 0x81]);
        assert_eq!(&b[0x24..0x28], &[0x00, 0x00, 0x00, 0x20]);
        assert_eq!(&b[0x28..0x48], &entry, "the entry inside the request record");
        assert_eq!(&b[0x48..0x4c], &[0x70, 0x00, 0x00, 0x20]);
        assert_eq!(&b[0x4c..0x6c], &entry, "and again as DATA-IN");
    }

    /// No command has named the IOP-control connection yet: there is no router
    /// key to post on, and the report is REFUSED in words, not dropped.
    #[test]
    fn a_resource_alter_before_any_control_command_is_refused_not_dropped() {
        let mut ioa = IopControlIoa::new(topology());
        let e = ioa.resource_alter([0u8; 32], false, "test").unwrap_err();
        assert!(e.contains("no IOP-control connection"), "{e}");
        assert_eq!(ioa.next_deadline(), None);
        assert!(ioa.tick(1).is_empty());
    }

    /// The real bus: after the RST scan named the connection, a media change
    /// queues one type-0x81 server-opstart record on it, due at once; the bus
    /// addresses it (pool token + the connection's local token as the router
    /// key) and posts it on its next tick.
    #[test]
    fn a_resource_alter_is_posted_as_a_server_opstart_record_on_the_control_connection() {
        let (shared, handle) = crate::testing::Shared::new(IopControlIoa::new(topology()));
        let mut b = Bench::new(Box::new(shared));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        let a = b.ring(c, &block12(code::RST, 0, 0), &[], &[(IN[0].0, 0x100)]);
        assert_eq!(a.completed(), STATUS_COMPLETED.value());
        assert_eq!(handle.borrow().control_conn(), Some(c));

        let entry: [u8; 32] = core::array::from_fn(|i| i as u8);
        let line = handle.borrow_mut().resource_alter(entry, false, "the operator loaded a disc").unwrap();
        assert!(line.contains("ResAlt auto-send queued"), "{line}");
        assert_eq!(handle.borrow().next_deadline(), Some(0), "due at once");

        let step = b.step + 10;
        let ans = b.settle(step);
        assert!(ans.halt.is_none(), "{:?}", ans.halt);
        assert!(ans.declines.is_empty(), "{:?}", ans.declines);
        let rec = b
            .sink
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::Posted { kind, record, .. } if *kind == "inbound" => Some(record.clone()),
                _ => None,
            })
            .expect("no inbound record was posted");
        assert_eq!(rec[0x09], RECORD_CLASS.value(), "the BTM message class");
        assert_eq!(rec[0x0f], RECORD_TYPE.value(), "the server-opstart record type");
        let mlen = u16::from_be_bytes([rec[0x0d], rec[0x0e]]) as usize;
        assert_eq!(mlen, 0x50, "the buffer length the walk ends on");
        let token = u32::from_be_bytes([rec[0x10], rec[0x11], rec[0x12], rec[0x13]]);
        assert_ne!(token, 0, "the bus names a page of its own window");
        let key = u32::from_be_bytes([rec[0x14], rec[0x15], rec[0x16], rec[0x17]]);
        assert_eq!(key, 0x0001_c002, "the router key is the control connection's local token");

        let h = handle.borrow();
        assert_eq!(h.resource_alters, 1);
        assert_eq!(h.next_deadline(), None, "nothing left to post");
    }

    /// The connection closing takes the pending report with it, and a later
    /// report is refused until a command names a new one.
    #[test]
    fn closing_the_control_connection_drops_the_pending_report_and_refuses_the_next() {
        let (shared, handle) = crate::testing::Shared::new(IopControlIoa::new(topology()));
        let mut b = Bench::new(Box::new(shared));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        b.ring(c, &block12(code::AFP, 0, 0), &[], &[]).completed();
        handle.borrow_mut().resource_alter([0u8; 32], false, "test").unwrap();
        b.close(c);
        assert_eq!(handle.borrow().next_deadline(), None);
        assert!(handle.borrow_mut().resource_alter([0u8; 32], false, "test").is_err());
    }

    #[test]
    fn a_media_change_entry_is_the_boot_entry_with_bit_0x80_of_byte_0x1f_set() {
        let unit = Resource::storage(0x0201_0000, "6320", "002", "");
        let boot = unit.entry(0).unwrap();
        assert_eq!(boot[0x1f], 0, "the boot RST carries no media-changed indicator");
        let e = crate::declarations::media_changed_entry(boot);
        assert_eq!(e[0x1f], 0x80, "the device's resource-alter tests this bit to re-recognize the medium");
        assert_eq!(&e[..0x1f], &boot[..0x1f], "nothing else changes");
    }

    #[test]
    fn the_topology_names_the_6320_unit_and_not_its_controller() {
        let t = Topology::new(vec![
            Resource::storage(0xFFFF_0000, "6756", "", ""),
            Resource::storage(0x02FF_0000, "6320", "002", ""),
            Resource::storage(0x0201_0000, "6320", "002", ""),
        ]);
        assert_eq!(t.optical_unit().map(|r| r.key), Some(0x0201_0000));
        assert_eq!(topology().optical_unit(), None, "a topology without a 6320 unit has no OPT01");
    }

    #[test]
    fn an_undecoded_control_command_halts_with_its_block() {
        let (mut b, c) = bench();
        let a = b.ring(c, &block12(0x1234, 0, 0), &[], &[]);
        assert!(a.halted().contains("0x1234"), "{}", a.halted());
        assert!(a.halted().contains("block "), "the halt names the bytes: {}", a.halted());
    }

    #[test]
    fn read_vpd_writes_the_declared_record_by_default() {
        // The whole buffer is written: the record's framing, zero everywhere else --
        // nothing the system parses is left as its buffer held it.
        let (mut b, c) = bench();
        let want: u16 = 0x258;
        let mut blk = block12(code::READ_VPD, 0, 0);
        blk.resize(0x14, 0);
        blk[0x10..0x14].copy_from_slice(&(want as u32).to_be_bytes());
        let a = b.ring(c, &blk, &[], &[(IN[0].0, want)]);
        assert_eq!(a.completed(), STATUS_COMPLETED.value());
        let n = want as usize;
        assert_eq!(
            b.snapshot(0, n),
            vpd_reply(n, crate::declarations::VpdRecord::Generic),
            "the declared record, the tail zero"
        );
    }

    #[test]
    fn read_vpd_answers_the_record_of_the_resource_the_local_name_names() {
        // The guest copies RST entry +0x04 into the request's local name
        // (block+0x08..+0x0f, the key in the low word); the tape unit's read gets
        // its format-2 record, a read naming nothing the generic one.
        use crate::declarations::VpdRecord;
        let mut tape = Resource::storage(0x0301_0000, "6380", "001", "3000001");
        tape.vpd = VpdRecord::TapeUnit(Default::default());
        let mut b = Bench::new(Box::new(IopControlIoa::new(topology().with(tape))));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        let want: u16 = 0x258;
        let mut blk = block12(code::READ_VPD, 0, 0);
        blk.resize(0x14, 0);
        blk[0x0c..0x10].copy_from_slice(&0x0301_0000u32.to_be_bytes());
        blk[0x10..0x14].copy_from_slice(&(want as u32).to_be_bytes());
        let a = b.ring(c, &blk, &[], &[(IN[0].0, want)]);
        assert_eq!(a.completed(), STATUS_COMPLETED.value());
        let got = b.snapshot(0, want as usize);
        assert_eq!(got, vpd_reply(want as usize, VpdRecord::TapeUnit(Default::default())));
        assert_eq!(got[4 + 0x18], 2, "the tape unit's record is format 2");
    }

    #[test]
    fn read_vpd_answers_the_lan_adapters_record_to_the_name_its_entry_carries() {
        // The adapter's RST entry names it by its key (+0x04); the system sends that
        // name back in the Read VPD's local name (block+0x08..+0x0f, the low word), and
        // the reply is the adapter's card record: its part number at record +0x1c, its
        // serial's plant at +0x2a.
        use crate::declarations::VpdRecord;
        let adapter = Resource {
            unit_address_format: 2,
            wide: true,
            vpd: VpdRecord::card("2723", "10-4000000"),
            ..Resource::storage(0xE0FF_FFFF, "2723", "001", "10-4000000")
        };
        let t = topology().with(adapter);
        let entry = &t.rst_reply().unwrap()[4 + 32..4 + 64];
        assert_eq!(&entry[0x04..0x08], &0xE0FF_FFFFu32.to_be_bytes());
        let mut b = Bench::new(Box::new(IopControlIoa::new(t)));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        let want: u16 = 0x258;
        let mut blk = block12(code::READ_VPD, 0, 0);
        blk.resize(0x14, 0);
        blk[0x0c..0x10].copy_from_slice(&entry[0x04..0x08]);
        blk[0x10..0x14].copy_from_slice(&(want as u32).to_be_bytes());
        let a = b.ring(c, &blk, &[], &[(IN[0].0, want)]);
        assert_eq!(a.completed(), STATUS_COMPLETED.value());
        let got = b.snapshot(0, want as usize);
        let card = VpdRecord::Card { part_number: Some("0000099G9681"), plant: Some([0xf1, 0xf0]) };
        assert_eq!(got, vpd_reply(want as usize, card));
        let part: Vec<u8> = "0000099G9681".chars().map(|ch| crate::declarations::cp037(ch).unwrap()).collect();
        assert_eq!(&got[4 + 0x1c..4 + 0x28], &part[..]);
        assert_eq!(&got[4 + 0x2a..4 + 0x2c], &[0xf1, 0xf0], "plant \"10\"");
        assert_eq!(got[4 + 0x18], 0, "a format-0 record");
        let notes: Vec<String> = b
            .sink
            .events
            .iter()
            .filter_map(|e| match e {
                Event::Trace(t) if t.starts_with("IOP| ") => Some(t.clone()),
                _ => None,
            })
            .collect();
        assert!(notes.iter().any(|n| n.contains("Card") && n.contains("key 0xe0ffffff 2723")), "{notes:?}");
    }

    #[test]
    fn read_vpd_naming_nothing_the_topology_names_gets_the_generic_record() {
        use crate::declarations::VpdRecord;
        let mut adapter = Resource::storage(0xE0FF_FFFF, "2723", "001", "");
        adapter.vpd = VpdRecord::card("2723", "");
        let mut b = Bench::new(Box::new(IopControlIoa::new(topology().with(adapter))));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        for name in [0u32, 0xFFFF_0000, 0xE000_0000] {
            let mut blk = block12(code::READ_VPD, 0, 0);
            blk.resize(0x14, 0);
            blk[0x0c..0x10].copy_from_slice(&name.to_be_bytes());
            blk[0x10..0x14].copy_from_slice(&0x64u32.to_be_bytes());
            let a = b.ring(c, &blk, &[], &[(IN[0].0, 0x64)]);
            assert_eq!(a.completed(), STATUS_COMPLETED.value());
            assert_eq!(b.snapshot(0, 0x64), vpd_reply(0x64, VpdRecord::Generic), "name {name:#010x}");
        }
    }

    #[test]
    fn with_the_fill_off_read_vpd_completes_and_writes_nothing() {
        let mut b = Bench::new(Box::new(IopControlIoa::new(topology()).with_vpd_fill(false)));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        let mut blk = block12(code::READ_VPD, 0, 0);
        blk.resize(0x14, 0);
        blk[0x10..0x14].copy_from_slice(&0x40u32.to_be_bytes());
        let a = b.ring(c, &blk, &[], &[(IN[0].0, 0x40)]);
        assert_eq!(a.completed(), STATUS_COMPLETED.value());
        assert_eq!(b.snapshot(0, 8), vec![0u8; 8], "nothing was written into the buffer");
    }

    #[test]
    fn read_vpd_declines_rather_than_short_filling_a_buffer_that_is_too_small() {
        let (mut b, c) = bench_with_vpd();
        let mut blk = block12(code::READ_VPD, 0, 0);
        blk.resize(0x14, 0);
        blk[0x10..0x14].copy_from_slice(&0x1000u32.to_be_bytes());
        let a = b.ring(c, &blk, &[], &[(IN[0].0, 0x40)]);
        assert!(a.declined().contains("asked for"), "{}", a.declined());
    }

    #[test]
    fn afp_is_answered_and_its_undecoded_block_is_reported_rather_than_forgotten() {
        // `0x07ff`'s block is UNDECODED (the 0x00410750 inside it is
        // unexplained) and nothing reads it back, so answering is safe --
        // reporting it is what stops it being invisible.
        let (mut b, c) = bench();
        let a = b.ring(c, &block12(code::AFP, 0, 0), &[], &[]);
        assert_eq!(a.completed(), STATUS_COMPLETED.value());

        let mut ioa = IopControlIoa::new(topology());
        assert!(ioa.unexplained().is_empty(), "nothing is unexplained before a command arrives");
        assert_eq!(ioa.activates, 0);
        ioa.note_for_test(code::AFP);
        assert_eq!(ioa.unexplained().len(), 1);
        assert!(ioa.unexplained()[0].contains("0x07ff"));
    }
}
