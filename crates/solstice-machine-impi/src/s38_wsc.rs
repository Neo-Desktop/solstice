//! The System/38's work station controller: locally attached 5250 display stations over its
//! two operational units, the transmit OU (an even OU: X'30' for the first controller) and the
//! receive OU (the odd one above it).
//!
//! The VMC drives a controller with its native I/O manager, which presents
//! local 5250s with the interface of remote ones: SNA's data flow control and transmission
//! subsystem within the IOM, the function manager data -- for a 5250 display, the 5250 data
//! stream CPF's work station data management writes -- passed through.  So the machine passes it
//! through too: a write on a station's LU-LU session goes to that station as it is, and the
//! station's inbound record (cursor row and column, the AID, the modified fields) comes back as
//! the read's data, as it is.  The system shows each station to a TN5250 client.
//!
//! The commands, as the IOM issues them (each one traced; any other stops the run, named):
//!
//! | OU | command | the IOM's use | the unit |
//! |---|---|---|---|
//! | transmit | 0C | at vary-on of the controller: cmd/resp A-F its register numbers | completes |
//! | transmit | 14 | at vary-on, after 0C: the Load Poll List at the data address -- cmd/resp A 512-byte translate-table blocks, then B 8-byte unit entries (unit address, port, switch setting, translate table, ...), a WSCE's with X'400' bytes between | ORE +8 = X'28', completes |
//! | transmit | 11 | write data: cmd/resp A the session bits and the unit address, B flags, E-F the RU's length | an LU-LU write with data goes to the station; one on the controller's own MSCP-PU session is answered on the next read |
//! | transmit | 24 | at vary-off: deactivate | ends X'0800' |
//! | transmit | 0A | at vary-off, after 24: the controller's status, eight bytes to the data address | zeros, completes |
//! | transmit | 04 | at vary-off, after 0A: reset | completes; the outstanding read ends X'8000' |
//! | receive | 12 | read: cmd/resp A-B the buffer's length | pending until a station has input |
//!
//! The session bits (cmd/resp A of a write, FOB +C of a read's completion): X'C0' the LU-LU
//! session, X'40' the MSCP-LU session, X'00' the controller's MSCP-PU session; the unit address
//! (CPF's WSCADR xx, 0..31) in the low 5 bits.  A read the station ends carries FOB +C the
//! session and unit, +D the type (X'00': function management data, end of chain), +E-F the
//! data's length, the data at the start of the buffer.
//!
//! A write with X'20' in cmd/resp A is session control, which the IOM translates from SNA's
//! (it keeps no session state of its own [I]), cmd/resp B naming the command.  As CPF's
//! VRYDEV issues them: on the MSCP-LU session B = X'C0' activates the LU (ACTLU) and X'80'
//! deactivates it (DACTLU); on the LU-LU session B = X'80' with C = X'80' unbinds the session,
//! with C = 0 binds it (E nonzero: the type CPF's device description gives the station,
//! [`DEVICE_CODES`] -- the Load Poll List names none), and B = X'14' comes first at the vary-off.
//! The controller keeps from them whether the station's LU-LU session is bound, and as what.
//!
//! **A station switched on or off.**  The controller reports a station's availability with
//! Logical Unit Status on the LU's MSCP-LU session, the SSCP-LU flow the MSCP takes it from
//! (GA21-9800-1: a LUSTAT there saying the device is not available is the LUD failure event,
//! subtype 02): a read ending with type X'0A' and four status bytes [I], X'0831' (SNA's "LU
//! component disconnected", SC21-7876-6) when the station goes off, X'0001' when it comes back.
//! It reports only while the LU-LU session is bound: CPF then keeps the device, at its sign-on
//! or under a signed-on job, through the station's off and on.  To an LU active but not bound,
//! CPF answers "not available" by leaving the device unbound and the "available" after it by
//! deactivating the LU (QINTER varies it off) [I], so the controller tells it nothing there.
//! Data from a station whose LU-LU session is not bound is the IOM's protocol violation, which
//! CPF answers with a negative response, 8004 (GA21-9800-1: "Data was received from a device and
//! the LU was not varied on or the path not activated"): the controller discards it.
//!
//! **Attention and System Request.**  The station's Attn key is SNA's SIGNAL on the LU-LU
//! session's expedited flow (SIGNAL requests or reports attention, and the IOM lets one
//! attention be outstanding at a time [I]): a read ending with type X'0B' and the four bytes of the
//! signal code, X'0001 0001', the code the IOM's attention test compares with [I].  CPF runs the
//! job's attention program (SETATNPGM), or nothing when it has none (SC21-7735-3: the Attn key
//! has no function in IBM-supplied CPF).  Sys Req is unsolicited input on the MSCP-LU session
//! [I]: function management data whose RU is the operator's system request message, which
//! the MSCP signals as the LUD's supervisory services request event (GA21-9800-1 p.469, up to
//! 80 bytes).  The station keys the message on its system request line, as a 5250 does
//! (SA21-9247-06 2-127, the system's side: `s38::work_stations`): an empty one is CPF's System
//! Request menu, a menu option its choice.
//!
//! **The vary-off.**  Varying the controller off, once its stations' LUs are deactivated, the IOM
//! first writes the controller itself on its MSCP-PU session (cmd/resp A X'00', unit 0, no data:
//! the request's RU is not sent) and waits for the reply on the outstanding read -- FOB +C X'00',
//! type X'00' -- which it passes to the MSCP as the controller's maintenance data; the controller
//! has none, and replies with an empty RU.  Then it deactivates the controller (24), which must
//! end X'0800', reads its status (0A) and resets it (04), and counts its requests back in: the
//! outstanding read must come back, X'8000' (purged), before the vary-off is done.  Unanswered,
//! the IOM waits on the reply, then marks the controller damaged (the system operator is told of
//! partial damage), halts the controller's OUs for its read and ends the vary-off without them.
//!
//! **Printers.**  A twinax printer (5256, 5224, 5225, ...) is a station of its own on the
//! controller, at its own unit address; CPF writes it the SNA Character String (GA21-9247-2) on its
//! LU-LU session as it writes a display its 5250 data stream, and the station's writes go to the
//! system the same way (`take_output`).  A printer's writes ask for a definite response (X'08' in
//! cmd/resp B), which a display's never do: the IOM sends the device nothing more until a
//! positive response comes back on a read, type X'03' with no data, and the controller queues one
//! for each such write [I].
//!
//! A printer's LU-LU session is also paced: the IOM does SNA's data flow control [I].  Its
//! bind carries the pacing count in cmd/resp C, low 7 bits (a display's carries 0, unpaced).  The
//! IOM sends that many RUs, then no more until a pacing response comes back on a read; the first
//! RU it sends after one carries the pacing request, X'80' in cmd/resp D.  The pacing response is
//! a read ending on the LU's MSCP-LU session, type X'2A', no data: the IOM takes it there as the
//! LU-LU session's, whatever that session has outstanding.  (A type X'29' on the LU-LU session
//! itself is taken as a response to the chain in progress when a window ends mid-chain, and CPF
//! ends the job: "Session terminated by request of device".)  The IOM opens no window of its own,
//! so the printer, always ready, answers the bind with a pacing response and each pacing request
//! with another, after that write's positive response if it asked for one [I].
//!
//! What the IOM checks and nothing documents is answered as it checks it, marked `[I]` where
//! it is read: the X'28' command 14 wants back in the ORE, that 0C and the session-control
//! writes need nothing more than completion, the status values of the power reports, the
//! attention's signal code, the vary-off's reply, statuses and purge, a printer write's
//! response, the pacing count's place and its response.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use solstice_cpu_impi::system::{Bstat, ChannelIo, ChannelStop, FobEnd};

use crate::s38::FobData;

/// The transmit OUs CPF configures work station controllers at (its WSC1..4 and WSCE1..4 at
/// X'30', X'70', X'B0', X'F0'; WSCE5..8 at X'32', X'72', X'B2', X'F2'); each controller's
/// receive OU is the next.
pub const TRANSMIT_OUS: [u8; 8] = [0x30, 0x32, 0x70, 0x72, 0xB0, 0xB2, 0xF0, 0xF2];
/// The unit addresses a controller takes (a WSCE's 32 stations, 0..31).
pub const UNITS: u8 = 32;

/// The commands.
pub const START: u8 = 0x0C;
pub const LOAD: u8 = 0x14;
pub const WRITE_DATA: u8 = 0x11;
pub const READ: u8 = 0x12;

/// The session bits of a write's cmd/resp A and a read's FOB +C, and the unit address below
/// them.
pub const SESSION: u8 = 0xC0;
pub const LU_LU: u8 = 0xC0;
pub const MSCP_LU: u8 = 0x40;
/// The controller's own session, MSCP-PU: cmd/resp A X'00', unit 0.
pub const MSCP_PU: u8 = 0x00;
/// The vary-off's commands to the transmit OU, once the controller has answered the IOM's request
/// on its MSCP-PU session: 24 deactivates the controller, 0A reads its status, 04 resets it [I].
pub const DEACTIVATE: u8 = 0x24;
pub const STATUS: u8 = 0x0A;
pub const RESET: u8 = 0x04;
/// Command 0A's data: the controller's status, eight bytes, which the IOM logs.  The emulator's
/// controller has none to report: zeros [I].
pub const STATUS_LEN: usize = 8;
/// How command 24 ends: X'0800', the deactivation done.  The IOM takes nothing else for it: a
/// plain completion it ignores, waiting, until it marks the controller damaged [I].
pub const DEACTIVATED: Bstat = Bstat(0x0800);
/// How the outstanding read ends at the reset: X'8000', purged, as the IOM's vary-off counts its
/// requests back in [I].
pub const PURGED: Bstat = Bstat(0x8000);
/// A write's session-control bit, beside the session bits in cmd/resp A.
pub const CONTROL: u8 = 0x20;
pub const UNIT: u8 = 0x1F;
/// The session-control commands, cmd/resp B (C for the LU-LU unbind) [I].
pub const ACTLU: u8 = 0xC0;
pub const DACTLU: u8 = 0x80;
pub const BIND_UNBIND: u8 = 0x80;
pub const UNBIND: u8 = 0x80;
/// A write's DFC flags, cmd/resp B: the bit asking for a definite response.  A printer's writes
/// set it; the IOM sends the device no more output until a positive response comes back on a
/// read.  A display's never do: its screen writes just complete in the ORE.  [I]
pub const DEFINITE_RESPONSE: u8 = 0x08;
/// A read's type, FOB +D: function management data, end of chain (a keyed reply).
pub const FMD_END: u8 = 0x00;
/// A read's type, FOB +D: a DFC positive response, what the IOM takes as the answer to a write
/// that asked for a definite response.  Its RU is empty.  [I]
pub const DFC_RESPONSE: u8 = 0x03;
/// A read's type, FOB +D: an isolated pacing response, what lets the IOM send a paced LU-LU
/// session's next window of RUs.  It comes on the LU's MSCP-LU session, and its RU is empty.  [I]
pub const PACING_RESPONSE: u8 = 0x2A;
/// The pacing count's bits in an LU-LU bind's cmd/resp C: the RUs the IOM sends in a window, 0
/// for an unpaced session.  [I]
pub const PACING_COUNT: u8 = 0x7F;
/// The device codes of an LU-LU bind, cmd/resp E: the work station type the VMC's LUD range table
/// (#SILURT1) gives each device type and model CPF binds, the code the controller is told the
/// station is (a Load Poll List names no type: the controller learns it from the bind).  Read from
/// the table; the three displays' measured in a bind (5252 X'41' on both halves, 5251-1 X'81',
/// 5251-11 X'C2'), and the 5256's in a printer's.  Its bits as they fall: X'80' a single display,
/// X'40' the dual display, X'02' 1920 characters, X'01' 960, X'20' a printer.  A model `*` is
/// every model of the type.
pub const DEVICE_CODES: [(&str, &str, u8); 27] = [
    ("5251", "1", 0x81),
    ("5252", "1", 0x41),
    ("5251", "11", 0xC2),
    ("5291", "1", 0xC2),
    ("5292", "1", 0xC2),
    ("5292", "2", 0xC2),
    ("3179", "2", 0xC2),
    ("3180", "2", 0xC2),
    ("3196", "*", 0xC2),
    ("5256", "*", 0x20),
    ("5262", "1", 0x20),
    ("4234", "2", 0x23),
    ("5224", "1", 0x24),
    ("5224", "2", 0x24),
    ("5224", "12", 0x26),
    ("4245", "T12", 0x25),
    ("4245", "T20", 0x25),
    ("5225", "1", 0x28),
    ("5225", "2", 0x28),
    ("5225", "3", 0x28),
    ("5225", "4", 0x28),
    ("5225", "11", 0x2A),
    ("5225", "12", 0x2A),
    ("4214", "2", 0x2C),
    ("5219", "*", 0x2D),
    ("3812", "1", 0x2D),
    ("IPDS", "*", 0x2B),
];

/// The bind's device code for `devtype` and `model` ([`DEVICE_CODES`]), `None` for a station the
/// table has no row for.
pub fn device_code(devtype: &str, model: &str) -> Option<u8> {
    let model = model.trim_start_matches('0');
    DEVICE_CODES.iter().find(|(t, m, _)| *t == devtype && (*m == "*" || *m == model)).map(|(_, _, c)| *c)
}

/// What a bind's device code says the station is, for the trace: the table's first device type
/// and model with it.
pub fn device_code_name(code: u8) -> String {
    match DEVICE_CODES.iter().find(|(_, _, c)| *c == code) {
        Some((t, "*", _)) => (*t).to_string(),
        Some((t, m, _)) if code == 0xC2 => format!("a 1920-character display ({t}-{m}, ...)"),
        Some((t, m, _)) => format!("{t}-{m}"),
        None => "a device type the table has not".to_string(),
    }
}

/// A write's cmd/resp D: the pacing request, on the first RU of a window.  [I]
pub const PACING_REQUEST: u8 = 0x80;
/// A read's type, FOB +D: Logical Unit Status, four status bytes.
pub const LUSTAT: u8 = 0x0A;
/// The LUSTAT status of a station switched off (SNA's LU component disconnected) and switched
/// on (component available) [I].
pub const POWERED_OFF: [u8; 4] = [0x08, 0x31, 0x00, 0x00];
pub const POWERED_ON: [u8; 4] = [0x00, 0x01, 0x00, 0x00];
/// A read's type, FOB +D: SIGNAL, four bytes of signal code.
pub const SIGNAL: u8 = 0x0B;
/// The signal code of the station's Attn key [I].
pub const ATTENTION: [u8; 4] = [0x00, 0x01, 0x00, 0x01];
/// What command 14's completion leaves in ORE +8, the byte the IOM tests after it [I].
pub const LOAD_DONE: u8 = 0x28;

/// A station by its controller's transmit OU and its unit address.
pub type StationKey = (u8, u8);

/// What a read ends with: its session (FOB +C, beside the unit), its type (FOB +D) and data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inbound {
    pub session: u8,
    pub kind: u8,
    pub data: Vec<u8>,
}

/// One display station as the controller and the system both see it: what CPF wrote to it and
/// the client has not been shown, and what the station sends that CPF has not read.
#[derive(Clone, Debug, Default)]
pub struct Station {
    /// 5250 data streams written, oldest first: the system sends each to the station's client.
    pub output: VecDeque<Vec<u8>>,
    /// The client's records (cursor row and column, AID, fields) and the station's status
    /// reports, oldest first.
    pub input: VecDeque<Inbound>,
    /// Switched on: a client is connected.
    pub powered: bool,
    /// The LU is active (ACTLU, until DACTLU): its MSCP-LU session carries System Request.
    pub active: bool,
    /// The LU-LU session is bound (CPF's session-control writes say so).
    pub bound: bool,
    /// The writes and reads the station has had.
    pub writes: u64,
    pub reads: u64,
    /// The LU-LU session is paced: its bind carried a pacing count (a printer's does).
    pub paced: bool,
    /// The device code of the LU-LU session's bind ([`DEVICE_CODES`]): what CPF's device
    /// description says the station is, `None` while unbound.  Not in a snapshot: after a resume
    /// it is known again at the next bind.
    pub bound_as: Option<u8>,
}

/// The declared stations of every controller, shared by the channel (the machine's thread) and
/// the system, which serves them to TN5250 clients.
#[derive(Clone, Debug, Default)]
pub struct Stations {
    pub by_key: BTreeMap<StationKey, Station>,
    /// A station has input since the last look: the system owes the processor an I/O event so
    /// a pending read is asked again.
    pub event: bool,
}

impl Stations {
    pub fn shared() -> Arc<Mutex<Stations>> {
        Arc::new(Mutex::new(Stations::default()))
    }

    /// The station at `key` is attached (declared by the machine).
    pub fn declare(&mut self, key: StationKey) {
        self.by_key.entry(key).or_default();
    }

    /// The client of the station at `key` sent `record`: queued for the controller's read when
    /// the station's LU-LU session is bound.  Input from an LU with no session is the IOM's
    /// protocol violation, which CPF answers with a negative response to the controller ("Local
    /// system has sent SNA negative rsp data", 8004: GA21-9800-1, the WSC's LUD failure event,
    /// subtype 02), so the controller discards it.  Returns whether it was queued.
    pub fn key(&mut self, key: StationKey, record: Vec<u8>) -> bool {
        let Some(st) = self.by_key.get_mut(&key) else { return false };
        if !st.bound {
            return false;
        }
        st.input.push_back(Inbound { session: LU_LU, kind: FMD_END, data: record });
        self.event = true;
        true
    }

    /// The operator of the station at `key` pressed Attn: SIGNAL on the LU-LU session when it
    /// is bound.  Returns whether it was queued.
    pub fn attention(&mut self, key: StationKey) -> bool {
        let Some(st) = self.by_key.get_mut(&key) else { return false };
        if !st.bound {
            return false;
        }
        st.input.push_back(Inbound { session: LU_LU, kind: SIGNAL, data: ATTENTION.to_vec() });
        self.event = true;
        true
    }

    /// Whether the station at `key`'s LU is active (ACTLU, until DACTLU): its MSCP-LU session
    /// can carry a system request.
    pub fn active(&self, key: StationKey) -> bool {
        self.by_key.get(&key).is_some_and(|st| st.active)
    }

    /// The operator of the station at `key` sent a system request message, `text` (EBCDIC,
    /// empty for none): a request on the MSCP-LU session when the LU is active.  Returns
    /// whether it was queued.
    pub fn system_request(&mut self, key: StationKey, text: Vec<u8>) -> bool {
        let Some(st) = self.by_key.get_mut(&key) else { return false };
        if !st.active {
            return false;
        }
        st.input.push_back(Inbound { session: MSCP_LU, kind: FMD_END, data: text });
        self.event = true;
        true
    }

    /// The station at `key` switched on (`on`) or off: reported to CPF as Logical Unit Status on
    /// the LU's MSCP-LU session -- the SSCP-LU flow the MSCP takes a device's availability on
    /// (GA21-9800-1, the WSC's LUD failure event subtype 02, "an SNA LUSTAT request ... received
    /// on the MSCP-LU session indicating that the device is not available") -- while its LU-LU
    /// session is bound.  An LU active but not yet bound is not told: CPF answers a "not
    /// available" there by not binding the device, and the "available" after it by deactivating
    /// the LU (QINTER varies it off), where unreported the subsystem binds it when it allocates
    /// it.  Returns whether a report was queued.
    pub fn power(&mut self, key: StationKey, on: bool) -> bool {
        let Some(st) = self.by_key.get_mut(&key) else { return false };
        if st.powered == on {
            return false;
        }
        st.powered = on;
        if !st.bound {
            return false;
        }
        st.input.push_back(Inbound { session: MSCP_LU, kind: LUSTAT, data: if on { POWERED_ON } else { POWERED_OFF }.to_vec() });
        self.event = true;
        true
    }

    /// The data streams written since the last look, station by station.
    pub fn take_output(&mut self) -> Vec<(StationKey, Vec<u8>)> {
        let mut out = Vec::new();
        for (k, st) in &mut self.by_key {
            out.extend(st.output.drain(..).map(|ds| (*k, ds)));
        }
        out
    }

    /// Whether a station had input since the last look.
    pub fn take_event(&mut self) -> bool {
        std::mem::take(&mut self.event)
    }

    /// The first input of controller `ou`'s stations, in unit order: (unit, what it is).
    fn next_input(&mut self, ou: u8) -> Option<(u8, Inbound)> {
        self.by_key.iter_mut().filter(|((o, _), _)| *o == ou).find_map(|((_, unit), st)| st.input.pop_front().map(|r| (*unit, r)))
    }
}

/// The work station controllers behind the channel, at the transmit OUs `controllers` names
/// (and each one's receive OU above it).
#[derive(Clone, Debug, Default)]
pub struct WorkStationControllers {
    pub controllers: Vec<u8>,
    pub stations: Arc<Mutex<Stations>>,
    /// Input taken for a read whose buffer could not be written: given to the read the OU task
    /// runs again ([`Self::complete`]).
    held: BTreeMap<u8, (u8, Inbound)>,
    /// The FOBs each command has had: (OU, command) -> count.
    pub commands: BTreeMap<(u8, u8), u64>,
    /// The data command 14 carried, per controller: its first bytes.
    pub loads: BTreeMap<u8, Vec<u8>>,
    /// Each controller's own replies on its MSCP-PU session, for its next reads.
    replies: BTreeMap<u8, VecDeque<Inbound>>,
    /// The controllers the vary-off has reset: the outstanding read ends purged.
    reset: BTreeSet<u8>,
}

impl WorkStationControllers {
    /// The controllers at the transmit OUs `controllers`, their stations `stations`.
    pub fn new(controllers: Vec<u8>, stations: Arc<Mutex<Stations>>) -> WorkStationControllers {
        WorkStationControllers { controllers, stations, ..Default::default() }
    }

    /// Whether OU `ou` is one of the controllers' (transmit or receive).
    pub fn has(&self, ou: u8) -> bool {
        self.controllers.contains(&(ou & !1))
    }

    /// The controllers' state: the transmit OUs, the input held for a read run again, the
    /// commands' counts and the loads, and the stations they share with the system.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.controllers);
        w.put(&self.held);
        w.put(&self.commands);
        w.put(&self.loads);
        w.put(&*self.lock());
    }

    /// The state [`Self::save_state`] wrote, over the controllers the resume declared (the
    /// same transmit OUs and stations): the stations' state written into the shared ones.
    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        let controllers: Vec<u8> = r.get()?;
        if controllers != self.controllers {
            return Err(r.error(&format!("the state's work station controllers are at OU {controllers:02X?}, this machine's at {:02X?}", self.controllers)));
        }
        self.held = r.get()?;
        self.commands = r.get()?;
        self.loads = r.get()?;
        let stations: Stations = r.get()?;
        let mut here = self.lock();
        let (saved, declared): (Vec<_>, Vec<_>) = (stations.by_key.keys().copied().collect(), here.by_key.keys().copied().collect());
        if saved != declared {
            return Err(r.error(&format!("the state's work stations are {saved:02X?}, this machine declares {declared:02X?}")));
        }
        *here = stations;
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Stations> {
        self.stations.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// FOB `fob` to a controller's OU.
    pub fn fob(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<FobEnd, ChannelStop> {
        let (ou, cr) = (fob.ou, fob.command_response);
        let crx: String = cr.iter().map(|b| format!("{b:02x}")).collect();
        *self.commands.entry((ou, fob.command)).or_default() += 1;
        if fob.page_chaining() {
            return Err(ChannelStop(format!("WSC OU {ou:02X} command {:02X} (cmd/resp {crx}): page chaining (an ALE stack) is not modelled for the work station controller", fob.command)));
        }
        let transmit = ou & 1 == 0;
        match (transmit, fob.command) {
            (true, START) => {
                if io.tracing() {
                    io.trace(&format!("WSC OU {ou:02X}: start (0C), cmd/resp {crx}: completed"));
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (true, LOAD) => {
                // the data's length is not in the FOB: its first 16 bytes are kept, as far as
                // they lie in the data address's page
                let n = 16.min(0x200 - (fob.address.bits() as usize & 0x1FF));
                let data = if fob.control & 0x08 != 0 { io.read(fob.address, n)? } else { Vec::new() };
                let Some(ore) = io.ore() else {
                    return Err(ChannelStop(format!("WSC OU {ou:02X}: command 14 outside an OU task: no ORE to answer in")));
                };
                io.write(ore + 8, &[LOAD_DONE])?;
                if io.tracing() {
                    io.trace(&format!("WSC OU {ou:02X}: load (14), cmd/resp {crx}, data {}: ORE +8 = {LOAD_DONE:02X}, completed", data.iter().map(|b| format!("{b:02x}")).collect::<String>()));
                }
                self.loads.insert(ou, data);
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (true, WRITE_DATA) => {
                let (session, unit, control) = (cr[0] & SESSION, cr[0] & UNIT, cr[0] & CONTROL != 0);
                let n = usize::from(u16::from_be_bytes([cr[4], cr[5]]));
                let data = if !control && fob.control & 0x08 != 0 && n > 0 { io.read(fob.address, n)? } else { Vec::new() };
                let mut request = false;
                let mut stations = self.lock();
                let station = stations.by_key.get_mut(&(ou, unit));
                let mut ready = false;
                let shown = match (station, control, session) {
                    // the IOM's request to the controller itself (the vary-off's first), whatever
                    // station unit 0 is: its RU is not sent, and the IOM waits for the reply on a read
                    (_, false, MSCP_PU) if unit == 0 => {
                        request = true;
                        "the controller's own MSCP-PU session: its reply queued for the next read"
                    }
                    // a stand-in: what the controller reports for a unit with no station
                    // attached is not modelled; the write completes and goes nowhere
                    (None, _, _) => "no station attached: completed",
                    (Some(s), true, LU_LU) if cr[1] == BIND_UNBIND && cr[2] == UNBIND => {
                        s.bound = false;
                        s.paced = false;
                        s.bound_as = None;
                        "session control: the LU-LU session unbound"
                    }
                    (Some(s), true, LU_LU) if cr[1] == BIND_UNBIND && cr[4] != 0 => {
                        s.bound = true;
                        s.bound_as = Some(cr[4]);
                        s.paced = cr[2] & PACING_COUNT != 0;
                        if s.paced {
                            // the printer is ready for the first window
                            s.input.push_back(Inbound { session: MSCP_LU, kind: PACING_RESPONSE, data: Vec::new() });
                            ready = true;
                        }
                        "session control: the LU-LU session bound"
                    }
                    (Some(s), true, MSCP_LU) if cr[1] == DACTLU => {
                        s.active = false;
                        s.bound = false;
                        s.paced = false;
                        s.bound_as = None;
                        "session control: the LU deactivated"
                    }
                    (Some(s), true, MSCP_LU) if cr[1] == ACTLU => {
                        s.active = true;
                        "session control: the LU activated"
                    }
                    (Some(_), true, _) => "session control: completed",
                    (Some(s), false, LU_LU) if !data.is_empty() => {
                        s.writes += 1;
                        s.bound = true;
                        s.output.push_back(data.clone());
                        "to the station"
                    }
                    (Some(_), false, _) => "no LU-LU data: completed",
                };
                // A write that asks for a definite response (a printer's SCS does) is owed a
                // positive response on a read before CPF sends the device any more: queue one for
                // the station's next read to carry.  A display never asks, so is never answered.
                // On a paced session (a printer's) the RU that starts a window asks for a pacing
                // response, and the printer is ready for the next window at once.
                let (mut answered, mut paced) = (false, false);
                if let (false, LU_LU, Some(s)) = (control, session, stations.by_key.get_mut(&(ou, unit))) {
                    if cr[1] & DEFINITE_RESPONSE != 0 {
                        s.input.push_back(Inbound { session: LU_LU, kind: DFC_RESPONSE, data: Vec::new() });
                        answered = true;
                    }
                    if s.paced && cr[3] & PACING_REQUEST != 0 {
                        s.input.push_back(Inbound { session: MSCP_LU, kind: PACING_RESPONSE, data: Vec::new() });
                        paced = true;
                    }
                }
                if request || answered || paced || ready {
                    stations.event = true;
                }
                drop(stations);
                if request {
                    // the reply the IOM passes to the MSCP as the controller's maintenance data,
                    // of which it has none: an empty RU [I]
                    self.replies.entry(ou).or_default().push_back(Inbound { session: MSCP_PU, kind: FMD_END, data: Vec::new() });
                }
                if io.tracing() {
                    let owed = match (answered, paced) {
                        (true, true) => ", a definite response and a pacing response owed",
                        (true, false) => ", a definite response owed",
                        (false, true) => ", a pacing response owed",
                        (false, false) => "",
                    };
                    let code = if control && session == LU_LU && cr[1] == BIND_UNBIND && cr[2] != UNBIND && cr[4] != 0 {
                        format!(" (device code {:02X}: {})", cr[4], device_code_name(cr[4]))
                    } else {
                        String::new()
                    };
                    io.trace(&format!("WSC OU {ou:02X}: write data (11) unit {unit} session {session:02X}, cmd/resp {crx}, {} bytes: {shown}{code}{owed}", data.len()));
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (false, READ) => {
                // the whole buffer must be in main storage, as the channel needs it: a page not
                // there is the OU task's page fault now, not when the station answers
                let n = usize::from(u16::from_be_bytes([cr[0], cr[1]]));
                if n > 0 {
                    io.read(fob.address, n)?;
                }
                if io.tracing() {
                    io.trace(&format!("WSC OU {ou:02X}: read (12), {n}-byte buffer at {}, cmd/resp {crx}", fob.address));
                }
                match self.complete(fob, io)? {
                    Some(b) => Ok(FobEnd::Complete(b)),
                    None => Ok(FobEnd::Pending),
                }
            }
            (true, DEACTIVATE) => {
                if io.tracing() {
                    io.trace(&format!("WSC OU {ou:02X}: deactivate (24), cmd/resp {crx}: ends {:04X}", DEACTIVATED.0));
                }
                Ok(FobEnd::Complete(DEACTIVATED))
            }
            (true, STATUS) => {
                if fob.control & 0x08 != 0 {
                    io.write(fob.address, &[0; STATUS_LEN])?;
                }
                if io.tracing() {
                    io.trace(&format!("WSC OU {ou:02X}: status (0A), cmd/resp {crx}: {STATUS_LEN} zero bytes at {}, completed", fob.address));
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (true, RESET) => {
                // the controller is down: what was queued for its reads is gone, and the
                // outstanding read ends purged at its next look
                self.replies.remove(&ou);
                self.held.remove(&ou);
                self.reset.insert(ou);
                self.lock().event = true;
                if io.tracing() {
                    io.trace(&format!("WSC OU {ou:02X}: reset (04), cmd/resp {crx}: completed; the outstanding read ends purged"));
                }
                Ok(FobEnd::Complete(Bstat::COMPLETE))
            }
            (_, c) => Err(ChannelStop(format!("WSC OU {ou:02X} ({}) command {c:02X} (cmd/resp {crx}, data {}): not modelled", if transmit { "transmit" } else { "receive" }, fob.address))),
        }
    }

    /// The pending read `fob`: ended when one of its controller's stations has input.
    pub fn poll(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Option<Bstat>, ChannelStop> {
        self.complete(fob, io)
    }

    /// End read `fob` with a station's input, when one has any: the data at the buffer's start,
    /// FOB +C the session and unit, +D the type, +E-F the length.  A buffer page lost since the
    /// read went out faults the write; the input is held for the read asked again.
    fn complete(&mut self, fob: &FobData, io: &mut dyn ChannelIo) -> Result<Option<Bstat>, ChannelStop> {
        let ctl = fob.ou & !1;
        if self.reset.remove(&ctl) {
            if io.tracing() {
                io.trace(&format!("WSC OU {:02X}: the read ends purged ({:04X}): the controller is reset", fob.ou, PURGED.0));
            }
            return Ok(Some(PURGED));
        }
        let taken = match self.held.remove(&ctl) {
            Some(x) => Some(x),
            None => match self.replies.get_mut(&ctl).and_then(VecDeque::pop_front) {
                Some(r) => Some((0, r)),
                None => self.lock().next_input(ctl),
            },
        };
        let Some((unit, inbound)) = taken else { return Ok(None) };
        let room = usize::from(u16::from_be_bytes([fob.command_response[0], fob.command_response[1]]));
        let data: Vec<u8> = inbound.data.iter().copied().take(room).collect();
        let n = data.len() as u16;
        let head = [inbound.session | unit, inbound.kind, (n >> 8) as u8, n as u8];
        if let Err(e) = io.write(fob.address, &data).and_then(|()| io.write(fob.at + 0xC, &head)) {
            self.held.insert(ctl, (unit, inbound));
            return Err(e);
        }
        if let Some(st) = self.lock().by_key.get_mut(&(ctl, unit)) {
            st.reads += 1;
        }
        if io.tracing() {
            let what = match (inbound.session, inbound.kind) {
                (_, LUSTAT) => "status (LUSTAT)",
                (_, SIGNAL) => "attention (SIGNAL)",
                (MSCP_LU, _) => "system request (MSCP-LU)",
                _ => "input",
            };
            io.trace(&format!("WSC OU {:02X}: the read ends with unit {unit}'s {what}, type {:02X}, {n} bytes: {}", fob.ou, inbound.kind, data.iter().take(16).map(|b| format!("{b:02x}")).collect::<String>()));
        }
        Ok(Some(Bstat::COMPLETE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_cpu_impi::address::{Step, VirtualAddress};

    /// Main storage as a map of written bytes, every address present (or one page missing).
    #[derive(Default)]
    struct Store {
        bytes: BTreeMap<u64, u8>,
        missing: Option<u64>,
        ore: Option<VirtualAddress>,
    }

    impl ChannelIo for Store {
        fn steps(&self) -> Step {
            Step(0)
        }
        fn time(&self) -> u64 {
            0
        }
        fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, ChannelStop> {
            let a = va.bits();
            if self.missing.is_some_and(|p| (a..a + n as u64).any(|x| x & !0x1FF == p)) {
                return Err(ChannelStop("not resident".into()));
            }
            Ok((a..a + n as u64).map(|x| *self.bytes.get(&x).unwrap_or(&0)).collect())
        }
        fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), ChannelStop> {
            let a = va.bits();
            if self.missing.is_some_and(|p| (a..a + data.len() as u64).any(|x| x & !0x1FF == p)) {
                return Err(ChannelStop("not resident".into()));
            }
            for (k, b) in data.iter().enumerate() {
                self.bytes.insert(a + k as u64, *b);
            }
            Ok(())
        }
        fn tracing(&self) -> bool {
            false
        }
        fn trace(&mut self, _: &str) {}
        fn operator(&mut self, _: &str) {}
        fn ore(&mut self) -> Option<VirtualAddress> {
            self.ore
        }
    }

    impl Store {
        fn put(&mut self, at: u64, data: &[u8]) {
            self.write(VirtualAddress::new(at), data).unwrap();
        }
        fn get(&mut self, at: u64, n: usize) -> Vec<u8> {
            self.read(VirtualAddress::new(at), n).unwrap()
        }
    }

    fn fob(ou: u8, command: u8, control: u8, address: u64, cr: [u8; 6]) -> FobData {
        FobData { at: VirtualAddress::new(0x100), ou, command, control, address: VirtualAddress::new(address), bytes: vec![], command_response: cr }
    }

    /// One controller at OU 30 with stations 0 and 5.
    fn controller() -> WorkStationControllers {
        let stations = Stations::shared();
        {
            let mut s = stations.lock().unwrap();
            s.declare((0x30, 0));
            s.declare((0x30, 5));
        }
        WorkStationControllers::new(vec![0x30], stations)
    }

    /// The bind's device codes, as the VMC's LUD range table gives them: the basic WSC's two
    /// 960-character displays apart from the 1920-character ones, and the printers.
    #[test]
    fn a_device_type_has_its_binds_device_code() {
        assert_eq!(device_code("5252", "1"), Some(0x41), "the dual display, both halves");
        assert_eq!(device_code("5251", "1"), Some(0x81), "the 960-character 5251");
        assert_eq!(device_code("5251", "11"), Some(0xC2));
        assert_eq!(device_code("5251", "011"), Some(0xC2), "the model zero-filled, as a resource spells it");
        assert_eq!(device_code("3196", "A1"), Some(0xC2), "every model of the 3196");
        assert_eq!(device_code("5256", "3"), Some(0x20), "the code the printer's bind carries");
        assert_eq!(device_code("3477", "FC"), None, "no row: an AS/400 station");
        assert_eq!(device_code_name(0x41), "5252-1");
        assert!(device_code_name(0xC2).starts_with("a 1920-character display"));
    }

    /// A bind leaves its device code on the station; the unbind and the LU's deactivation take it
    /// away.
    #[test]
    fn a_bind_records_its_device_code() {
        let (mut w, mut io) = (controller(), Store::default());
        let code = |w: &WorkStationControllers| w.lock().by_key[&(0x30, 5)].bound_as;
        let bind = fob(0x30, WRITE_DATA, 0x00, 0, [LU_LU | CONTROL | 5, BIND_UNBIND, 0, 0, 0x41, 0]);
        assert_eq!(w.fob(&bind, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(code(&w), Some(0x41));
        let unbind = fob(0x30, WRITE_DATA, 0x00, 0, [LU_LU | CONTROL | 5, BIND_UNBIND, UNBIND, 0, 0, 0]);
        assert_eq!(w.fob(&unbind, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(code(&w), None);
        assert_eq!(w.fob(&bind, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        let dactlu = fob(0x30, WRITE_DATA, 0x00, 0, [MSCP_LU | CONTROL | 5, DACTLU, 0, 0, 0, 0]);
        assert_eq!(w.fob(&dactlu, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(code(&w), None);
    }

    /// The vary-on's two commands complete; command 14 leaves X'28' in ORE +8, which the IOM
    /// tests.
    #[test]
    fn the_vary_on_completes_and_the_load_answers_in_the_ore() {
        let (mut w, mut io) = (controller(), Store { ore: Some(VirtualAddress::new(0x800)), ..Default::default() });
        let start = fob(0x30, START, 0x00, 0, [0x22, 0x90, 0x91, 0x92, 0x93, 0xB3]);
        assert_eq!(w.fob(&start, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        io.put(0x2000, &[0x80, 0x02, 0xC3, 0x00]);
        let load = fob(0x30, LOAD, 0x08, 0x2000, [0x03, 0x01, 0, 0, 0, 0]);
        assert_eq!(w.fob(&load, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(io.get(0x808, 1), [LOAD_DONE]);
        assert_eq!(&w.loads[&0x30][..4], &[0x80, 0x02, 0xC3, 0x00]);
    }

    /// A write on a station's LU-LU session queues its RU, the 5250 data stream, for the
    /// station's client; session control (no LU-LU, or no data) and a unit with no station
    /// attached complete with nothing queued.
    #[test]
    fn an_lu_lu_write_goes_to_its_station_as_it_is() {
        let (mut w, mut io) = (controller(), Store::default());
        let ds = [0x04, 0x40, 0x04, 0x11, 0x00, 0x28];
        io.put(0x3000, &ds);
        let write = |cr0: u8, n: u8| fob(0x30, WRITE_DATA, 0x08, 0x3000, [cr0, 0x10, 0, 0, 0, n]);
        assert_eq!(w.fob(&write(LU_LU | 5, 6), &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(w.fob(&write(0x60 | 5, 0), &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)), "session control");
        assert_eq!(w.fob(&write(LU_LU | 7, 6), &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)), "no station at unit 7");
        let out = w.stations.lock().unwrap().take_output();
        assert_eq!(out, vec![((0x30, 5), ds.to_vec())]);
    }

    /// A write that asks for a definite response (cmd/resp B bit 0x08, as a printer's SCS does)
    /// is answered on the station's next read with a DFC positive response: FOB +C..F the LU-LU
    /// session and unit, type 03, no data.  A display write (bit 0x08 clear) is not answered.
    #[test]
    fn a_definite_response_write_is_acknowledged_on_the_next_read() {
        let (mut w, mut io) = (controller(), Store::default());
        let ds = [0x2B, 0xC1, 0x02, 0x84];
        io.put(0x3000, &ds);
        // a display write (flags 0x10): queues nothing to read back
        let display = fob(0x30, WRITE_DATA, 0x08, 0x3000, [LU_LU | 5, 0x10, 0, 0, 0, ds.len() as u8]);
        assert_eq!(w.fob(&display, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        let read = fob(0x31, READ, 0x08, 0x4000, [0x0C, 0x00, 0, 0, 0, 0]);
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Pending), "a display write owes no response");
        // a printer write (flags 0x18 = 0x10 | DEFINITE_RESPONSE): owes a positive response
        let printer = fob(0x30, WRITE_DATA, 0x08, 0x3000, [LU_LU | 5, 0x10 | DEFINITE_RESPONSE, 0, 0, 0, ds.len() as u8]);
        assert_eq!(w.fob(&printer, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert!(w.stations.lock().unwrap().take_event(), "the system owes the processor an I/O event");
        assert_eq!(w.poll(&read, &mut io), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(io.get(0x10C, 4), [LU_LU | 5, DFC_RESPONSE, 0, 0], "FOB +C..F: LU-LU unit 5, DFC response, no data");
    }

    /// A paced session (a printer's bind carries a pacing count in cmd/resp C) gets a pacing
    /// response when it is bound, for the first window, and one for each RU that asks for one
    /// (cmd/resp D X'80'), after that write's positive response if it asked for one; an unpaced
    /// session (a display's bind, C = 0) never does.
    #[test]
    fn a_paced_session_gets_a_pacing_response_for_each_window() {
        let (mut w, mut io) = (controller(), Store::default());
        let ds = [0x40; 8];
        io.put(0x3000, &ds);
        let read = fob(0x31, READ, 0x08, 0x4000, [0x0C, 0x00, 0, 0, 0, 0]);
        let write = |flags: u8, request: u8| fob(0x30, WRITE_DATA, 0x08, 0x3000, [LU_LU | 5, flags, 0, request, 0, ds.len() as u8]);
        let next = |w: &mut WorkStationControllers, io: &mut Store| match w.fob(&read, io) {
            Ok(FobEnd::Complete(_)) => Some(io.get(0x10C, 2)[1]),
            Ok(FobEnd::Pending) => None,
            other => panic!("{other:?}"),
        };
        // the printer's bind, a window of three RUs: the printer is ready for the first
        let bind = fob(0x30, WRITE_DATA, 0x00, 0, [LU_LU | CONTROL | 5, BIND_UNBIND, 3, 0, 0x20, 0]);
        assert_eq!(w.fob(&bind, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(next(&mut w, &mut io), Some(PACING_RESPONSE));
        assert_eq!(io.get(0x10C, 4), [MSCP_LU | 5, PACING_RESPONSE, 0, 0], "FOB +C..F: the MSCP-LU session, unit 5, no data");
        // the window's first RU asks for the next: after its own positive response
        assert_eq!(w.fob(&write(0x10 | DEFINITE_RESPONSE, PACING_REQUEST), &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(next(&mut w, &mut io), Some(DFC_RESPONSE), "the positive response first");
        assert_eq!(next(&mut w, &mut io), Some(PACING_RESPONSE));
        // the window's other RUs ask for nothing
        assert_eq!(w.fob(&write(0x00, 0), &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(w.fob(&write(0x10, 0), &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(next(&mut w, &mut io), None);
        // a display's bind (C = 0): its writes are never paced, whatever D holds
        let bind = fob(0x30, WRITE_DATA, 0x00, 0, [LU_LU | CONTROL | 5, BIND_UNBIND, 0, 0, 0xC2, 0]);
        assert_eq!(w.fob(&bind, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(w.fob(&write(0x10, PACING_REQUEST), &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(next(&mut w, &mut io), None, "an unpaced session owes nothing");
    }

    /// A read waits for a station: it pends, and the station's record ends it with the record
    /// at the buffer's start and FOB +C..F the session and unit, type 00 and the length.
    #[test]
    fn a_read_pends_until_a_station_keys_and_ends_with_its_record() {
        let (mut w, mut io) = (controller(), Store::default());
        let read = fob(0x31, READ, 0x08, 0x4000, [0x0C, 0x00, 0, 0, 0, 0]);
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Pending));
        assert_eq!(w.poll(&read, &mut io), Ok(None), "nothing keyed yet");
        let rec = vec![0x06, 0x35, 0xF1, 0x11, 0x06, 0x35, 0xE2, 0xC5];
        bind(&mut w, &mut io, 5);
        assert!(w.stations.lock().unwrap().key((0x30, 5), rec.clone()));
        assert!(w.stations.lock().unwrap().take_event(), "the system owes the processor an I/O event");
        assert_eq!(w.poll(&read, &mut io), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(io.get(0x4000, rec.len()), rec);
        assert_eq!(io.get(0x10C, 4), [LU_LU | 5, FMD_END, 0, rec.len() as u8]);
        assert_eq!(w.stations.lock().unwrap().by_key[&(0x30, 5)].reads, 1);
    }

    /// Input already queued ends the read at once; a buffer page lost meanwhile faults the
    /// completion and the input waits for the read the OU task runs again.
    #[test]
    fn queued_input_ends_the_read_at_once_and_survives_a_lost_page() {
        let (mut w, mut io) = (controller(), Store::default());
        let rec = vec![0x01, 0x01, 0xF3];
        bind(&mut w, &mut io, 0);
        w.stations.lock().unwrap().key((0x30, 0), rec.clone());
        let read = fob(0x31, READ, 0x08, 0x4000, [0x0C, 0x00, 0, 0, 0, 0]);
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        w.stations.lock().unwrap().key((0x30, 0), rec.clone());
        let pending = fob(0x31, READ, 0x08, 0x4000, [0x00, 0x10, 0, 0, 0, 0]);
        io.missing = Some(0x4000);
        assert!(w.poll(&pending, &mut io).is_err(), "the buffer's page is gone: the OU task's fault");
        io.missing = None;
        assert_eq!(w.fob(&pending, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)), "the read run again takes the held input");
        assert_eq!(io.get(0x4000, 3), rec);
    }

    /// A station switched off and on is reported as Logical Unit Status on its MSCP-LU session
    /// while its LU-LU session is bound, and not while the LU is only active or deactivated.
    #[test]
    fn a_stations_power_is_reported_on_the_mscp_lu_session_while_bound() {
        let (mut w, mut io) = (controller(), Store::default());
        let control = |cr: [u8; 6]| fob(0x30, WRITE_DATA, 0x80, 0, cr);
        let key = (0x30, 5);
        w.stations.lock().unwrap().power(key, true);
        assert!(!w.stations.lock().unwrap().power(key, false), "no LU: nothing reported");
        w.fob(&control([MSCP_LU | CONTROL | 5, ACTLU, 0, 0, 0, 0]), &mut io).unwrap();
        assert!(!w.stations.lock().unwrap().power(key, true), "active, not bound: nothing reported");
        w.fob(&control([LU_LU | CONTROL | 5, BIND_UNBIND, 0, 0, 0xC2, 0]), &mut io).unwrap();
        assert!(w.stations.lock().unwrap().power(key, false), "bound: switched off is reported");
        assert!(!w.stations.lock().unwrap().power(key, false), "no change, no report");
        assert!(w.stations.lock().unwrap().power(key, true), "bound: switched on is reported");
        let read = fob(0x31, READ, 0x08, 0x4000, [0x0C, 0x00, 0, 0, 0, 0]);
        for status in [POWERED_OFF, POWERED_ON] {
            assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
            assert_eq!(io.get(0x10C, 4), [MSCP_LU | 5, LUSTAT, 0, 4], "FOB +C..F: MSCP-LU unit 5, LUSTAT, four bytes");
            assert_eq!(io.get(0x4000, 4), status);
        }
        w.fob(&control([LU_LU | CONTROL | 5, BIND_UNBIND, UNBIND, 0, 0, 0]), &mut io).unwrap();
        assert!(!w.stations.lock().unwrap().by_key[&key].bound, "the UNBIND");
        assert!(!w.stations.lock().unwrap().power(key, false), "unbound: nothing reported");
        w.fob(&control([LU_LU | CONTROL | 5, BIND_UNBIND, 0, 0, 0xC2, 0]), &mut io).unwrap();
        w.fob(&control([MSCP_LU | CONTROL | 5, DACTLU, 0, 0, 0, 0]), &mut io).unwrap();
        assert!(!w.stations.lock().unwrap().by_key[&key].bound, "the DACTLU");
        assert!(!w.stations.lock().unwrap().power(key, true), "deactivated: nothing reported");
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Pending), "nothing queued");
    }

    /// A station's AID is queued only on a bound LU-LU session: before the BIND and after the
    /// UNBIND it is discarded, so CPF is never sent data on a session it does not hold (its 8004).
    #[test]
    fn an_aid_with_no_bound_session_is_discarded() {
        let (mut w, mut io) = (controller(), Store::default());
        let control = |cr: [u8; 6]| fob(0x30, WRITE_DATA, 0x80, 0, cr);
        let key = (0x30, 5);
        let rec = vec![0x03, 0x1B, 0xF1];
        assert!(!w.stations.lock().unwrap().key(key, rec.clone()), "no session");
        w.fob(&control([MSCP_LU | CONTROL | 5, ACTLU, 0, 0, 0, 0]), &mut io).unwrap();
        assert!(!w.stations.lock().unwrap().key(key, rec.clone()), "active, not bound");
        bind(&mut w, &mut io, 5);
        assert!(w.stations.lock().unwrap().key(key, rec.clone()), "bound");
        w.fob(&control([LU_LU | CONTROL | 5, BIND_UNBIND, UNBIND, 0, 0, 0]), &mut io).unwrap();
        assert!(!w.stations.lock().unwrap().key(key, rec.clone()), "unbound again");
        let read = fob(0x31, READ, 0x08, 0x4000, [0x0C, 0x00, 0, 0, 0, 0]);
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)), "the one bound record");
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Pending), "nothing else");
    }

    /// The station at unit `unit` of controller X'30' activated and bound, as CPF's VRYDEV *ON
    /// leaves it.
    fn bind(w: &mut WorkStationControllers, io: &mut Store, unit: u8) {
        let control = |cr: [u8; 6]| fob(0x30, WRITE_DATA, 0x80, 0, cr);
        w.fob(&control([MSCP_LU | CONTROL | unit, ACTLU, 0, 0, 0, 0]), io).unwrap();
        w.fob(&control([LU_LU | CONTROL | unit, BIND_UNBIND, 0, 0, 0xC2, 0]), io).unwrap();
    }

    /// Attn is a SIGNAL on the bound LU-LU session, Sys Req the operator's message on the active
    /// LU's MSCP-LU session; before the ACTLU and the BIND neither is queued.
    #[test]
    fn attention_is_a_signal_and_system_request_comes_on_the_mscp_lu_session() {
        let (mut w, mut io) = (controller(), Store::default());
        let control = |cr: [u8; 6]| fob(0x30, WRITE_DATA, 0x80, 0, cr);
        let key = (0x30, 5);
        assert!(!w.stations.lock().unwrap().attention(key), "no session bound");
        assert!(!w.stations.lock().unwrap().system_request(key, Vec::new()), "the LU not active");
        w.fob(&control([MSCP_LU | CONTROL | 5, ACTLU, 0, 0, 0, 0]), &mut io).unwrap();
        assert!(w.stations.lock().unwrap().active(key));
        assert!(w.stations.lock().unwrap().system_request(key, vec![0xF3]), "the message \"3\"");
        assert!(!w.stations.lock().unwrap().attention(key), "active, but not bound");
        w.fob(&control([LU_LU | CONTROL | 5, BIND_UNBIND, 0, 0, 0xC2, 0]), &mut io).unwrap();
        assert!(w.stations.lock().unwrap().attention(key));
        let read = fob(0x31, READ, 0x08, 0x4000, [0x0C, 0x00, 0, 0, 0, 0]);
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(io.get(0x10C, 4), [MSCP_LU | 5, FMD_END, 0, 1], "FOB +C..F: MSCP-LU unit 5, FMD, the message's length");
        assert_eq!(io.get(0x4000, 1), [0xF3]);
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(io.get(0x10C, 4), [LU_LU | 5, SIGNAL, 0, 4], "FOB +C..F: LU-LU unit 5, SIGNAL, four bytes");
        assert_eq!(io.get(0x4000, 4), ATTENTION);
        w.fob(&control([MSCP_LU | CONTROL | 5, DACTLU, 0, 0, 0, 0]), &mut io).unwrap();
        assert!(!w.stations.lock().unwrap().system_request(key, Vec::new()), "the DACTLU");
        assert!(!w.stations.lock().unwrap().attention(key));
    }

    /// A session-control write moves no data to the station, whatever its E-F hold.
    #[test]
    fn session_control_is_not_the_stations_data() {
        let (mut w, mut io) = (controller(), Store::default());
        io.put(0x3000, &[0x04, 0x40]);
        let write = fob(0x30, WRITE_DATA, 0x88, 0x3000, [LU_LU | CONTROL | 5, BIND_UNBIND, 0, 0, 0x00, 0x02]);
        assert_eq!(w.fob(&write, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert!(w.stations.lock().unwrap().take_output().is_empty());
    }

    /// The controller's vary-off: the IOM's request on the controller's MSCP-PU session is answered
    /// on the next read (FOB +C..F X'00', FMD, no data); deactivate ends X'0800', status gives its
    /// eight bytes, reset completes; then the outstanding read ends purged, X'8000', and the next
    /// vary-on's read waits as before.
    #[test]
    fn a_vary_off_is_answered_through_to_the_purged_read() {
        let (mut w, mut io) = (controller(), Store::default());
        let read = fob(0x31, READ, 0x08, 0x4000, [0x0C, 0x00, 0, 0, 0, 0]);
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Pending));
        io.put(0x10C, &[0xEE; 4]);
        let request = fob(0x30, WRITE_DATA, 0x80, 0, [MSCP_PU, 0, 0, 0, 0, 0]);
        assert_eq!(w.fob(&request, &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert!(w.stations.lock().unwrap().take_event(), "the read is asked again");
        assert_eq!(w.poll(&read, &mut io), Ok(Some(Bstat::COMPLETE)));
        assert_eq!(io.get(0x10C, 4), [MSCP_PU, FMD_END, 0, 0], "FOB +C..F: the MSCP-PU session, unit 0, FMD, no data");
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Pending), "the IOM's next read waits");
        assert_eq!(w.fob(&fob(0x30, DEACTIVATE, 0x80, 0, [0; 6]), &mut io), Ok(FobEnd::Complete(DEACTIVATED)));
        io.put(0x5000, &[0xEE; STATUS_LEN]);
        assert_eq!(w.fob(&fob(0x30, STATUS, 0x88, 0x5000, [0; 6]), &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert_eq!(io.get(0x5000, STATUS_LEN), [0; STATUS_LEN], "the status: nothing to report");
        assert_eq!(w.fob(&fob(0x30, RESET, 0x80, 0, [0; 6]), &mut io), Ok(FobEnd::Complete(Bstat::COMPLETE)));
        assert!(w.stations.lock().unwrap().take_event());
        assert_eq!(w.poll(&read, &mut io), Ok(Some(PURGED)), "the outstanding read comes back purged");
        assert_eq!(w.fob(&read, &mut io), Ok(FobEnd::Pending), "after the next vary-on, a read waits again");
    }

    /// A command the IOM has not been seen to send stops the run, named.
    #[test]
    fn an_unknown_command_stops_naming_the_fob() {
        let (mut w, mut io) = (controller(), Store::default());
        let e = w.fob(&fob(0x30, 0x22, 0, 0, [0; 6]), &mut io).unwrap_err();
        assert!(e.0.contains("WSC OU 30 (transmit) command 22"), "{}", e.0);
        assert!(w.has(0x31) && w.has(0x30) && !w.has(0x32));
    }
}
