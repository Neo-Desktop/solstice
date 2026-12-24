//! A LAN port on the IOP: the Ethernet adapter and its port (`lan-adapter`,
//! `lan-port`), as the system drives them once a line is varied on.
//!
//! Varying a line on activates the port's task layers on the IOP control
//! connection -- one `0x0aa3` Activate per layer, each answered with an
//! activation id (`control::Activation`): layer 4 the MAC, layer 1 the LLC, both
//! protocol 9 -- and then opens connections TO those activations: one function
//! connection per layer (open pair 1/1) and the data connection to the LLC layer
//! (open pair 0x20/0x20, the LLC layer's inbound-exchange and pacing counts).  The
//! open block's `+0x08`/`+0x0a` pair is those counts, not a service: the
//! connections are told apart by the activation they name, so this controller
//! claims them in [`Ioa::accepts_open`].
//!
//! Once the data connection is open the system waits for the port to say it is
//! operational: an IOP-originated `0x4d1a` status on that connection, type 5
//! (`PORT_STATUS_*`).  The commands the system then sends on the connections are
//! answered as decoded; one that is not decoded halts, with its connection's role
//! and its bytes.
//!
//! An answered command completes with status 0.  Most also carry the op-end's reply blob, gate
//! 0x81: the IOP's response block from its `+4` on ([`response_blob`]), its reply code
//! the command's with 0xc000 set -- the SAP commands (`0x0c0d` 0xcc0d, `0x0c0f` 0xcc0f, `0x0c0e`
//! 0xcc0e: the system reads how many result records to take the SAP handles from), set
//! parameters (`0x0700`, 0xc700) and their read (`0x0701`, 0xc701), the ARP cache's dump
//! (`0x0712`, 0xc712), the MIB get and get-next (`0x0730`/`0x0731`, 0xc730/0xc731:
//! without it the system drops the answer), the MIB set (`0x0732`, 0xc732), the ARP cache
//! (`0x0710`, 0xc710), the MAC configuration (`0x0c31`, 0xcc31), statistics (`0x0442`, 0xc442)
//! and the trace's start and stop (`0x0101`/`0x0103`, 0xc101/0xc103).  Unit data and IP send
//! complete with the status alone.
//!
//! Every value the port asserts rather than derives -- its status codes, the blocks
//! it originates, its handles, its timing -- is a [`Declared`] carrying its source,
//! and [`declarations`] lists them for the run banner.  The system's own layouts (the
//! command codes, the entries it sends) are plain constants.

use std::collections::HashMap;

use solstice_bus::declared::Declared;
use solstice_bus::ioa::{Command, Completion, InboundRecord, Ioa, Note, Notes, Outcome, Reply};
use solstice_bus::ipcf::ServiceSelector;
use solstice_bus::ring::REPLY_BLOB_LEN;
use solstice_bus::rrcb::DataIn;

use solstice_devices::ethernet::{EthernetPort, MAX_FRAME, MIN_FRAME, TAP_QUEUE_MAX};

use crate::control::{compose_autosend, Activation, ActivationLog, AUTOSEND_BLOCK_AT};
use crate::workstation::{msgdata, RECORD_CLASS, RECORD_TYPE};

pub mod config;
pub mod counters;
pub mod ipx;
pub mod link;
pub mod trace;
pub mod llc2;
pub mod stations;
mod protocol;
mod sap;
mod stats;
mod wire;
mod ip_assist;
mod arp;
#[cfg(test)]
mod hostile;

pub use protocol::*;
pub use sap::*;
pub use stats::*;
pub use wire::*;
pub use ip_assist::*;
pub use arp::*;

/// `0x0c31`, on the MAC layer's data connection: read the MAC layer's
/// configuration.  Block `+4 u16` the length asked for, always
/// [`MAC_CONFIG_LEN`]; the answer is that many bytes of DATA-IN, and the blob
/// `{0xcc31, 0}` the MAC layer always sends (its fields all 0).
pub const READ_MAC_CONFIG: u16 = 0x0c31;
/// The MAC configuration's length on its own, because the configuration is an array
/// of it.
const MAC_CONFIG_BYTES: usize = 0xb8;
pub const MAC_CONFIG_LEN: Declared<usize> = Declared::new(
    MAC_CONFIG_BYTES,
    "required — the MAC configuration is 0xb8 bytes; 0x0c31 asks for exactly that",
);
/// The halfword at [`mac_config_off::TAIL`].
pub const MAC_CONFIG_TAIL: Declared<u16> = Declared::new(
    0x001e,
    "declared — the halfword at +0xb6 of the 0x0c31 answer, 0x001e whatever the line; not decoded, nothing the system does depends on it",
);
/// Offsets in the MAC configuration.
pub mod mac_config_off {
    /// The adapter's burned-in address.
    pub const BURNED_IN: usize = 0x00;
    /// The address in use: the configured one if the line set one, else the
    /// burned-in one.
    pub const IN_USE: usize = 0x06;
    /// The line's configured locally administered address; zero = burned-in.
    pub const CONFIGURED: usize = 0x42;
    /// Configured duplex (0 half, 1 full) and speed (0 = 10 Mbps, 1 = 100).
    pub const DUPLEX_CONFIGURED: usize = 0x9a;
    pub const SPEED_CONFIGURED: usize = 0x9b;
    /// The duplex and speed the link runs at.
    pub const DUPLEX_IN_USE: usize = 0xa4;
    pub const SPEED_IN_USE: usize = 0xa5;
    /// A constant halfword the MAC layer sets: [`super::MAC_CONFIG_TAIL`].
    pub const TAIL: usize = 0xb6;
}

/// The adapter's burned-in address when the machine names none: locally
/// administered (bit 0x02 of the first byte), never a vendor's.
pub const DEFAULT_MAC: Declared<[u8; 6]> = Declared::new(
    [0x02, 0x00, 0x35, 0x27, 0x23, 0x01],
    "declared — the adapter's burned-in address when the machine names none; locally administered, never a vendor's",
);

pub use counters::{SapCounter, SapStats};

pub use counters::MIB_REASM_TIMEOUT;
pub use counters::{Interface as InterfaceCounters, LlcMib, MibValue};

/// The clock rate the port's times are written at (ARP ages and retries, the wire's looks): at
/// attach they scale to the machine's declared `clock.rate` ([`LanIoa::with_clock_rate`]).
pub const REFERENCE_RATE: Declared<u64> = Declared::new(
    51_200_000,
    "declared — the time-base rate the port's times are written at (the reference chassis's clock.rate); they scale to the machine's declared clock.rate at attach",
);

/// What one of the port's connections is, from its open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// A layer's function connection: the IOP reports its errors here.
    Function(u8),
    /// A layer's data connection: the LLC layer's (open pair 0x20/0x20) carries the
    /// port's commands and its traffic; the MAC layer's (open pair 3/3) opens once
    /// the port has reported itself operational.
    Data(u8),
}

impl Role {
    fn of(a: &Activation, selector: ServiceSelector) -> Role {
        if selector == FUNCTION_PAIR {
            Role::Function(a.layer)
        } else {
            Role::Data(a.layer)
        }
    }

    fn describe(self) -> String {
        match self {
            Role::Function(LAYER_MAC) => "the MAC layer's function connection".into(),
            Role::Function(LAYER_LLC) => "the LLC layer's function connection".into(),
            Role::Function(l) => format!("layer {l}'s function connection"),
            Role::Data(LAYER_LLC) => "the LLC layer's data connection".into(),
            Role::Data(LAYER_MAC) => "the MAC layer's data connection".into(),
            Role::Data(l) => format!("layer {l}'s data connection"),
        }
    }
}

/// The Ethernet port's controller.
pub struct LanIoa {
    activations: ActivationLog,
    /// The port's open connections and what each is.
    conns: HashMap<u32, Role>,
    /// IOP-originated records owed, each at its step.
    owed: Vec<(u64, InboundRecord)>,
    /// The open service access points (`0x0c0d`).
    pub saps: Vec<Sap>,
    /// The adapter's burned-in address.  The address it sends from and answers to is
    /// [`LanIoa::address`]: the line's configured one when it names one ([`config`]).
    pub mac: [u8; 6],
    /// The line's configuration, as the MAC layer fetches it (GetConfig, [`config`]).
    pub fetch: config::Fetch,
    /// The duplex the port reports when the line names none (`*AUTO`, or no line
    /// configuration): full.  See [`LanIoa::link_mode`].
    pub full_duplex: bool,
    /// The wire; none = frames sent are dropped and none arrive.
    wire: Option<Box<dyn EthernetPort>>,
    /// The next step the port looks at the wire.
    next_look: Option<u64>,
    /// Looks left before the port goes back to idle (0 = idle; see [`WIRE_POLL`]).
    active: u32,
    /// The last look took all it could.
    deep: bool,
    /// Inbound records the unit holds unposted, as the bus last said.
    queued: usize,
    /// Looks at the wire (ticks that asked it for a frame; a backlog at its bound asks nothing),
    /// and those that were ACTIVE (a deadline, busy).
    pub looks: u64,
    pub looks_active: u64,
    /// The IP assist: the system's interfaces and address lists, its parameters, the ARP cache
    /// and what waits on it (see [`IpAssist`]).
    ip: IpAssist,
    /// Frames sent to and taken from the wire; frames the port could not send or
    /// take (malformed, no SAP for them, the wire refused them); frames addressed to
    /// another station; and frames the wire delivered while no SAP was open.
    pub frames_out: u64,
    pub frames_in: u64,
    pub frames_dropped: u64,
    pub frames_ignored: u64,
    pub frames_discarded: u64,
    /// Frames the wire delivered for the adapter while a line was up that nothing took (no SAP
    /// or IP-assist taker, malformed, too long; counted in `frames_dropped` too), for the run
    /// report: what the statistics count as discards and errors (the port's, a SAP's, the
    /// interface's, the MAC's -- see [`counters`]) is kept apart.
    /// Frames thrown away while no line is up (`frames_discarded`) are not counted in any statistics.
    pub rx_undelivered: u64,
    /// Frames the wire's queue lost when full, as last reported.
    pub wire_overflowed: u64,
    /// Why the wire stopped delivering, once it said so (noted once, and in the report).
    pub wire_ended: Option<String>,
    /// Datagrams dropped because their next hop never answered ARP (counted in
    /// `frames_dropped` too); ARP packets from the wire the cache did not learn from.
    pub arp_unresolved: u64,
    pub arp_not_learned: u64,
    /// The LLC layer's MIB counters (`0x0730` tree 1).
    pub mib: counters::LlcMib,
    /// The port's statistics record (`0x0442` type 5), and the thresholds the statistics
    /// records start over at (`0x0442` types 0x1000 / 0x1001).
    pub port_stats: counters::PortStats,
    pub thresholds: counters::Thresholds,
    /// The MAC layer's adapter counters (`0x0442` on the MAC layer, `0x0730` tree 0x12).
    pub mac_stats: counters::MacStats,
    notes: Notes,
    /// Commands seen, for the run report.
    pub commands: u32,
    /// The communications trace (`0x0101`/`0x0103` on the MAC layer's data connection).
    pub trace: trace::CommTrace,
    /// IPX: not supported -- its frames dropped, its queue hand-over answered ([`ipx`]).
    pub ipx: ipx::Ipx,
    /// The bus's clock, in ticks a second: the machine's declared `clock.rate`.
    rate: u64,
    /// The link and the adapter's state on it (see [`link`]).
    pub link: link::Link,
    /// The LLC type 2 link stations the system opened (`stations`).
    pub stations: stations::Stations,
}

impl LanIoa {
    /// A port whose layers are activated through `activations` (the control
    /// connection's log).
    pub fn new(activations: ActivationLog) -> LanIoa {
        LanIoa {
            activations,
            conns: HashMap::new(),
            owed: Vec::new(),
            saps: Vec::new(),
            mac: DEFAULT_MAC.value(),
            fetch: config::Fetch::default(),
            full_duplex: true,
            wire: None,
            next_look: None,
            active: 0,
            deep: false,
            queued: 0,
            looks: 0,
            looks_active: 0,
            ip: IpAssist::default(),
            frames_out: 0,
            frames_in: 0,
            frames_dropped: 0,
            frames_ignored: 0,
            frames_discarded: 0,
            rx_undelivered: 0,
            wire_overflowed: 0,
            wire_ended: None,
            arp_unresolved: 0,
            arp_not_learned: 0,
            mib: counters::LlcMib::default(),
            port_stats: counters::PortStats::default(),
            thresholds: counters::Thresholds::default(),
            mac_stats: counters::MacStats::default(),
            notes: Notes::default(),
            commands: 0,
            trace: trace::CommTrace::default(),
            ipx: ipx::Ipx::default(),
            rate: REFERENCE_RATE.value(),
            link: link::Link::default(),
            stations: stations::Stations::default(),
        }
    }

    /// The bus's clock rate, in ticks a second -- the machine's declared `clock.rate` -- which
    /// the port's times ([`REFERENCE_RATE`]) scale to, and the trace's IOP clock counts in.
    pub fn with_clock_rate(mut self, rate: u64) -> LanIoa {
        self.rate = rate.max(1);
        self.trace.set_rate(self.rate);
        self
    }

    /// `reference` ticks at [`REFERENCE_RATE`], in ticks of the bus's clock.
    fn ticks(&self, reference: u64) -> u64 {
        (reference as u128 * self.rate as u128 / REFERENCE_RATE.value() as u128) as u64
    }

    /// The adapter's burned-in address.
    pub fn with_mac(mut self, mac: [u8; 6]) -> LanIoa {
        self.mac = mac;
        self
    }

    /// The wire the port's frames go to.
    pub fn with_wire(mut self, wire: Box<dyn EthernetPort>) -> LanIoa {
        self.wire = Some(wire);
        self
    }

    /// Take the wire off the port (the machine is releasing its host resources): a
    /// TAP interface the machine made goes when its descriptor closes.
    pub fn detach_wire(&mut self) -> Option<String> {
        self.wire.take().map(|w| format!("{} detached", w.describe()))
    }

    /// The port's counters for the end-of-run report, by name, in the order printed.
    pub fn report(&self) -> Vec<(&'static str, u64)> {
        let mut r = vec![
            ("commands", self.commands as u64),
            ("saps_open", self.saps.len() as u64),
            ("frames_in", self.frames_in),
            ("frames_out", self.frames_out),
            ("frames_dropped", self.frames_dropped),
            ("frames_ignored", self.frames_ignored),
            ("frames_discarded", self.frames_discarded),
            ("rx_undelivered", self.rx_undelivered),
            ("wire_overflowed", self.wire_overflowed),
            ("wire_ended", u64::from(self.wire_end().is_some())),
            ("arp_unresolved", self.arp_unresolved),
            ("arp_not_learned", self.arp_not_learned),
            ("looks", self.looks),
            ("looks_active", self.looks_active),
            ("trace_records", self.trace.records),
            ("trace_buffers_up", self.trace.buffers_up),
            ("ipx_dropped", self.ipx.dropped_total()),
            ("ipx_queues", self.ipx.queues as u64),
            ("clock_rate", self.rate),
            ("stations", self.stations.list.len() as u64),
            ("stations_held_commands", self.stations.held() as u64),
            ("stations_unsolicited", self.stations.unsolicited),
            ("stations_xid_asked", self.stations.xid_asked),
            ("stations_xid_answered", self.stations.xid_answered),
        ];
        r.extend(self.link.report());
        r.extend([
            ("get_config_sent", self.fetch.sent),
            ("get_config_answered", self.fetch.answered),
            ("get_config_failed", self.fetch.failed),
            ("address_configured", u64::from(self.address() != self.mac)),
            ("link_full_duplex", u64::from(self.link_mode().0)),
            ("link_speed_mbps", u64::from(self.link_mode().1)),
            ("link_mode_named", u64::from(self.line_config().is_some_and(|c| c.duplex_named().is_some() && c.speed_named().is_some()))),
        ]);
        r
    }

    /// Why the port is not at a point a snapshot can be taken at, if it is not: none of its
    /// state is in a snapshot, so anything a restored system would expect of it -- a line
    /// varied on (SAPs open), a connection open to a task layer, a task layer activated,
    /// records owed to the host, the IP assist, a communications trace or its data not yet
    /// sent -- keeps it busy.  Empty when quiet: the line varied off, its connections closed and
    /// its layers deactivated.
    pub fn busy_reasons(&self) -> Vec<String> {
        let mut why = Vec::new();
        if !self.saps.is_empty() {
            why.push(format!("{} SAPs open (a line is varied on)", self.saps.len()));
        }
        if !self.conns.is_empty() {
            why.push(format!("{} connections open to the port's task layers", self.conns.len()));
        }
        let live = self.activations.borrow().iter().filter(|a| !a.ended && a.protocol == PROTOCOL_ETHERNET).count();
        if live > 0 {
            why.push(format!("{live} task-layer activations not deactivated"));
        }
        if !self.owed.is_empty() {
            why.push(format!("{} records owed to the host", self.owed.len()));
        }
        if self.ip.assist || !self.ip.interfaces.is_empty() || !self.ip.arp_pending.is_empty() || !self.ip.arp_asked.is_empty() {
            why.push("the IP assist is running".into());
        }
        if self.trace.running() {
            why.push("a communications trace is running".into());
        }
        let unsent = self.trace.unsent();
        if unsent > 0 {
            why.push(format!("{unsent} trace buffers not yet sent to the host"));
        }
        if !self.stations.list.is_empty() {
            why.push(format!("{} link stations open", self.stations.list.len()));
        }
        why
    }

    /// The MAC layer's configuration, as `0x0c31` reads it.
    ///
    /// The answer carries the line's configuration, as the system answered GetConfig
    /// ([`config`]), at `+0x42` on: the configured address, the group addresses, the configured
    /// duplex and speed among it.  Over it the answer reports what the link runs at
    /// (`+0xa4`/`+0xa5`: here the line's duplex and speed as it names them, else full duplex at
    /// 10 Mbps -- [`LanIoa::link_mode`]) and a constant (`+0xb6`); before it, the burned-in
    /// address and the address in use.  With no answer (none asked yet, or none given) the
    /// configured duplex is the link's.
    pub fn mac_config(&self) -> [u8; MAC_CONFIG_BYTES] {
        use mac_config_off as o;
        let mut c = [0u8; MAC_CONFIG_LEN.value()];
        c[o::BURNED_IN..o::BURNED_IN + 6].copy_from_slice(&self.mac);
        c[o::IN_USE..o::IN_USE + 6].copy_from_slice(&self.address());
        match self.line_config() {
            Some(l) => {
                let n = l.bytes.len().min(MAC_CONFIG_BYTES - o::CONFIGURED);
                c[o::CONFIGURED..o::CONFIGURED + n].copy_from_slice(&l.bytes[..n]);
            }
            None => c[o::DUPLEX_CONFIGURED] = self.full_duplex as u8,
        }
        let (full, speed) = self.link_mode();
        c[o::DUPLEX_IN_USE] = full as u8;
        c[o::SPEED_IN_USE] = (speed == 100) as u8;
        c[o::TAIL..o::TAIL + 2].copy_from_slice(&MAC_CONFIG_TAIL.value().to_be_bytes());
        c
    }

    fn read_mac_config(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        if cmd.block_len() != Some(0x0c) || cmd.u16_at(4) != Some(MAC_CONFIG_LEN.value() as u16) {
            return Outcome::Halt(format!("LAN| read-MAC-configuration block not as expected: {}", cmd.dump()));
        }
        if data_in.capacity() < MAC_CONFIG_LEN.value() {
            return short_data_in("read MAC configuration", data_in.capacity(), MAC_CONFIG_LEN.value(), cmd);
        }
        data_in.put(&self.mac_config());
        self.notes.push(format!(
            "LAN| step {} MAC configuration read: address {} (burned-in {}){}",
            cmd.step,
            fmt_mac(&self.address()),
            fmt_mac(&self.mac),
            match self.line_config() {
                Some(l) => format!(", the line's configuration: {}", l.describe()),
                None if self.fetch.sent == 0 => ", no GetConfig asked".to_string(),
                None => ", the system has not answered the port's GetConfig".to_string(),
            }
        ));
        Outcome::CompleteWith {
            status: STATUS_PORT_CLEAN.value(),
            reply: Reply::Blob(response_blob(READ_MAC_CONFIG, [0, 0, 0])),
        }
    }

    /// Queue a `0x4d1a` status on `conn`, due at `due`.
    fn owe_status(&mut self, conn: u32, due: u64, len: u16, kind: u16, code: u32, why: &str) {
        self.owed.push((due, up_record(&status_block(len, kind, code), &[], conn, why.to_string())));
    }

    /// The live Ethernet activation `id` names, if any.
    fn activation(&self, id: u32) -> Option<Activation> {
        self.activations
            .borrow()
            .iter()
            .find(|a| a.id == id && !a.ended && a.protocol == PROTOCOL_ETHERNET)
            .cloned()
    }

    /// A connection the system opened to one of the port's activations
    /// ([`Ioa::activation_opened`]), as the tests open one.
    pub fn connection_opened(&mut self, conn: u32, selector: ServiceSelector, activation: u32, step: u64) {
        Ioa::activation_opened(self, conn, selector, activation, step)
    }
}

impl Ioa for LanIoa {
    /// The port's connections, the records it owes, its SAPs and link stations, the IP assist
    /// and its ARP cache, the line's configuration, the counters, the trace session.  The wire
    /// (a host interface) is the build's; the activation log and the requests up are the
    /// control connection's, saved there.
    fn save_state(&self, w: &mut solstice_formats::state::Writer) -> Result<(), solstice_formats::state::StateError> {
        w.put(&self.conns);
        w.put(&self.owed);
        w.put(&self.saps);
        w.put(&self.mac);
        w.put(&self.fetch);
        w.bool(self.full_duplex);
        w.put(&self.next_look);
        w.u32(self.active);
        w.bool(self.deep);
        w.put(&self.queued);
        w.put(&(self.looks, self.looks_active));
        w.put(&self.ip);
        w.put(&(self.frames_out, self.frames_in, self.frames_dropped, self.frames_ignored, self.frames_discarded));
        w.put(&(self.rx_undelivered, self.wire_overflowed, self.arp_unresolved, self.arp_not_learned));
        w.put(&self.wire_ended);
        w.put(&self.mib);
        w.put(&self.port_stats);
        w.put(&self.thresholds);
        w.put(&self.mac_stats);
        w.put(&self.notes);
        w.u32(self.commands);
        w.put(&self.trace);
        w.put(&self.ipx);
        w.u64(self.rate);
        self.link.save_state(w);
        w.put(&self.stations);
        Ok(())
    }

    fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.conns = r.get()?;
        self.owed = r.get()?;
        self.saps = r.get()?;
        self.mac = r.get()?;
        self.fetch = r.get()?;
        self.full_duplex = r.bool()?;
        self.next_look = r.get()?;
        self.active = r.u32()?;
        self.deep = r.bool()?;
        self.queued = r.get()?;
        (self.looks, self.looks_active) = r.get()?;
        self.ip = r.get()?;
        (self.frames_out, self.frames_in, self.frames_dropped, self.frames_ignored, self.frames_discarded) = r.get()?;
        (self.rx_undelivered, self.wire_overflowed, self.arp_unresolved, self.arp_not_learned) = r.get()?;
        self.wire_ended = r.get()?;
        self.mib = r.get()?;
        self.port_stats = r.get()?;
        self.thresholds = r.get()?;
        self.mac_stats = r.get()?;
        self.notes = r.get()?;
        self.commands = r.u32()?;
        self.trace = r.get()?;
        self.ipx = r.get()?;
        self.rate = r.u64()?;
        self.link.load_state(r)?;
        self.stations = r.get()?;
        Ok(())
    }

    fn name(&self) -> String {
        "LAN port (Ethernet)".into()
    }

    fn accepts(&self, _selector: ServiceSelector) -> bool {
        false
    }

    fn accepts_open(&self, _selector: ServiceSelector, activation: u32) -> bool {
        activation != 0 && self.activation(activation).is_some()
    }

    fn activation_opened(&mut self, conn: u32, selector: ServiceSelector, activation: u32, step: u64) {
        let Some(a) = self.activation(activation) else { return };
        let role = Role::of(&a, selector);
        self.conns.insert(conn, role);
        self.notes.push(format!(
            "LAN| step {step} connection {conn} is {} (activation {activation:#010x})",
            role.describe()
        ));
        if self.bring_up(conn, role, step) {
            return;
        }
        match role {
            Role::Data(LAYER_LLC) => self.owe_status(
                conn,
                step + PORT_UP_DELAY.value(),
                LLC_STATUS_BLOCK_LEN.value(),
                PORT_STATUS_TYPE.value(),
                PORT_STATUS_OPERATIONAL.value(),
                "the port is operational",
            ),
            Role::Data(LAYER_MAC) => self.owe_status(
                conn,
                step + PORT_UP_DELAY.value(),
                STATUS_BLOCK_LEN.value(),
                PORT_STATUS_TYPE.value(),
                MAC_STATUS_OPERATIONAL.value(),
                "the MAC layer is operational",
            ),
            // The LLC layer broadcasts its status to every connection open on it,
            // the function connection too; the MAC layer likewise.
            Role::Function(LAYER_LLC) => self.owe_status(
                conn,
                step + PORT_UP_DELAY.value(),
                LLC_STATUS_BLOCK_LEN.value(),
                PORT_STATUS_TYPE.value(),
                PORT_STATUS_OPERATIONAL.value(),
                "the port is operational (the LLC layer's function connection)",
            ),
            Role::Function(LAYER_MAC) => self.owe_status(
                conn,
                step + PORT_UP_DELAY.value(),
                STATUS_BLOCK_LEN.value(),
                PORT_STATUS_TYPE.value(),
                MAC_STATUS_OPERATIONAL.value(),
                "the MAC layer is operational (its function connection)",
            ),
            _ => {}
        }
    }

    fn tick(&mut self, step: u64) -> Vec<InboundRecord> {
        self.watch_link(step);
        let (due, later): (Vec<_>, Vec<_>) = self.owed.drain(..).partition(|(at, _)| *at <= step);
        self.owed = later;
        // The MAC layer's first act, before it answers anything: GetConfig.
        let mut out = self.config_tick(step);
        out.extend(due.into_iter().map(|(_, r)| r));
        for r in out.iter().filter(|r| r.answer.is_none()) {
            self.notes.push(format!(
                "LAN| step {step} status to the host on connection {}: {} -- {}",
                r.conn,
                hex(up_block(r)),
                r.why
            ));
        }
        if self.ip.arp_pending.iter().any(|p| p.next_try <= step) {
            self.arp_retry(step);
        }
        if self.ip.arp_asked.iter().any(|a| a.next_try <= step) {
            self.arp_cache_retry(step);
        }
        if self.ip.arp.values().any(|e| self.arp_expiry(e) <= step) {
            self.arp_age(step);
        }
        out.extend(self.trace.take_up(step));
        if !self.stations_frozen() {
            out.extend(self.stations_tick(step));
        }
        if self.wire.is_some() {
            if self.saps.is_empty() {
                // No line takes frames: what the host sends meanwhile is thrown away
                // rather than held for the next vary-on.
                self.discard_wire(step);
            } else if self.link.mac_failed {
                self.discard_while_failed(step);
            } else if self.next_look.map_or(true, |at| at <= step) || self.idle_on_waking_wire() {
                out.extend(self.look_at_wire(step));
            }
            if self.wire_ended.is_none() {
                if let Some(why) = self.wire.as_ref().and_then(|w| w.ended()) {
                    self.notes.push(format!(
                        "{FAILED}step {step} the wire's reader ended: {why}: no frame arrives from it now ({})",
                        self.wire.as_ref().map(|w| w.describe()).unwrap_or_default()
                    ));
                    self.wire_ended = Some(why);
                }
            }
            let lost = self.wire.as_ref().map_or(0, |w| w.overflowed());
            if lost > self.wire_overflowed {
                self.notes.push(format!(
                    "{FAILED}step {step} the wire's queue was full: {} frames lost ({lost} in all)",
                    lost - self.wire_overflowed
                ));
                self.wire_overflowed = lost;
            }
        }
        out
    }

    fn next_deadline(&self) -> Option<u64> {
        let owed = self.owed.iter().map(|(at, _)| *at).min();
        let look = self.next_look_at().filter(|_| self.active > 0);
        // Parked commands that ended outside a tick (the IP assist ended): their op-ends are
        // taken at the next tick, which is now.
        let done = (!self.ip.arp_done.is_empty()).then_some(0);
        // Commands the stations ended are due at once, frozen or not.
        let stations = self.stations.next_deadline().filter(|at| *at == 0 || !self.stations_frozen());
        [owed, look, self.trace.due(), done, stations, self.config_deadline()].into_iter().flatten().min()
    }

    /// An idle look at the wire, and the ARP requests' own timers: polls, not work.  A wire
    /// that wakes the machine when a frame arrives needs no idle look.
    fn next_poll(&self) -> Option<u64> {
        let look = self.next_look_at().filter(|_| self.active == 0 && !self.idle_on_waking_wire());
        let retry = self.ip.arp_pending.iter().map(|p| p.next_try).min();
        let asked = self.ip.arp_asked.iter().map(|a| a.next_try).min();
        let aged = self.ip.arp.values().map(|e| self.arp_expiry(e)).min();
        [look, retry, asked, aged].into_iter().flatten().min()
    }

    fn inbound_queued(&mut self, queued: usize) {
        self.queued = queued;
    }

    fn command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        self.commands += 1;
        // The link stations count against the port's thresholds (0x0442 types 0x1000/0x1001).
        let th = self.thresholds;
        self.stations.list.iter_mut().for_each(|s| s.thresholds = th);
        if let Some(refused) = self.link_gate(cmd) {
            return refused;
        }
        let role = match self.activation(cmd.activation) {
            Some(a) => Role::of(&a, cmd.selector).describe(),
            None => format!("a connection to activation {:#010x}, which has ended", cmd.activation),
        };
        match (self.conns.get(&cmd.conn), cmd.code) {
            (Some(Role::Data(LAYER_LLC)), OPEN_SAPS) => return self.open_saps(cmd, data_in),
            (Some(Role::Data(LAYER_MAC)), READ_MAC_CONFIG) => return self.read_mac_config(cmd, data_in),
            (Some(Role::Data(LAYER_LLC)), UNIT_DATA_SEND) => return self.send_unit_data(cmd),
            (Some(Role::Data(LAYER_LLC)), MODIFY_SAPS) => return self.modify_saps(cmd, data_in),
            (Some(Role::Data(LAYER_LLC)), CLOSE_SAPS) => return self.close_saps(cmd, data_in),
            (Some(Role::Data(LAYER_LLC)), SET_PARAMETERS) => return self.set_parameters(cmd),
            (Some(Role::Data(LAYER_LLC)), READ_PARAMETERS) => return self.read_parameters(cmd, data_in),
            (Some(Role::Data(LAYER_LLC)), ARP_CACHE_DUMP) => return self.arp_cache_dump(cmd, data_in),
            (Some(Role::Data(LAYER_LLC)), IP_SEND) => return self.send_ip(cmd),
            (Some(&Role::Data(l)), MIB_GET | MIB_GET_NEXT) => return self.mib_get(cmd, data_in, l),
            (Some(Role::Data(LAYER_LLC)), ARP_CACHE) => return self.arp_cache(cmd),
            (Some(&Role::Data(l) | &Role::Function(l)), STATISTICS) => return self.statistics(cmd, data_in, l),
            (Some(Role::Data(LAYER_MAC)), trace::START | trace::STOP) => {
                let done = if cmd.code == trace::START {
                    self.trace.try_start(cmd, &mut self.notes)
                } else {
                    self.trace.stop(cmd, data_in, &mut self.notes)
                };
                return done.unwrap_or_else(|r| self.refuse(cmd, r.status, r.reply, r.why));
            }
            (Some(_), ipx::IPX_QUEUE) => return self.ipx.queue(cmd, &role, &mut self.notes),
            (Some(Role::Data(LAYER_LLC)), c) if stations::is_station_command(c) => return self.station_command(cmd, data_in),
            _ => {}
        }
        if cmd.code == MIB_SET && matches!(self.conns.get(&cmd.conn), Some(Role::Data(_))) {
            return self.mib_set(cmd, data_in);
        }
        Outcome::Halt(format!(
            "LAN| command {:#06x} on {role} (connection {}, activation {:#010x}) is not decoded; {}",
            cmd.code,
            cmd.conn,
            cmd.activation,
            cmd.dump()
        ))
    }

    fn completions(&mut self) -> Vec<Completion> {
        // Two sources, two ticket spaces: the ARP cache's (0x0710 << 48 | n) and the link
        // stations' (stations::TICKET_SPACE | n).
        let mut done = std::mem::take(&mut self.ip.arp_done);
        done.extend(self.stations.completions());
        done
    }

    fn inbound_taken(&mut self, taken: &solstice_bus::ioa::Taken<'_>) {
        if !self.config_taken(taken) {
            self.station_record_taken(taken);
        }
    }

    fn connection_closed(&mut self, conn: u32) {
        let role = self.conns.remove(&conn);
        self.stations_closed(conn);
        let had = !self.saps.is_empty();
        self.saps.retain(|s| s.conn != conn);
        self.owed.retain(|(_, r)| r.conn != conn);
        // The bus drops the commands parked on it.
        self.ip.arp_asked.retain(|a| a.conn != conn);
        self.trace.connection_closed(conn, &mut self.notes);
        self.notes.push(format!("LAN| connection {conn} closed"));
        self.link_connection_closed(role);
        let why = if self.ip.ip_conn == Some(conn) {
            Some("the connection it ran on closed")
        } else if had && self.saps.is_empty() {
            Some("the last SAP's connection closed")
        } else if self.conns.is_empty() {
            Some("every connection to the port closed")
        } else {
            None
        };
        if let Some(why) = why.filter(|_| !self.ip_kept_for_restart(&format!("connection {conn} closed:"))) {
            self.end_ip_assist(&format!("connection {conn} closed:"), why);
        }
    }

    /// The system started over with the IOP (its control connection opened again): the line
    /// it had varied on is gone with the IPL that varied it on.  The SAPs, the connections and
    /// what is owed on them, the IP assist (interfaces, ARP), a trace and its data, the
    /// counters and statistics thresholds and the wire's pacing all start over; the run's
    /// counters run on.  The activations the connections named are ended by the control
    /// connection's own reset (the shared log).
    fn reset(&mut self, step: u64) {
        let had = self.busy_reasons();
        // The bus forgets the commands parked with it.
        self.ip.arp_asked.clear();
        self.ip.arp_done.clear();
        self.end_ip_assist(&format!("step {step}"), "the IOP was reset");
        self.saps.clear();
        self.conns.clear();
        self.owed.clear();
        self.trace.reset();
        self.stations = stations::Stations::default();
        self.fetch.reset();
        // The layers start again with their counters at 0 and their thresholds at their defaults.
        self.mib = counters::LlcMib::default();
        self.port_stats = counters::PortStats::default();
        self.thresholds = counters::Thresholds::default();
        self.mac_stats = counters::MacStats::default();
        self.next_look = None;
        self.active = 0;
        self.deep = false;
        self.link.line_gone();
        if !had.is_empty() {
            self.notes.push(format!(
                "{FAILED}step {step} the IOP control connection opened again (the system is starting over): the port's line state is gone -- {}",
                had.join("; ")
            ));
        }
    }

    fn drain_notes(&mut self) -> Vec<Note> {
        self.notes.take()
    }
}


// -- the state file (`solstice_formats::state`)
impl solstice_formats::state::State for Role {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        match *self {
            Role::Function(b) => {
                w.u8(0);
                w.u8(b);
            }
            Role::Data(b) => {
                w.u8(1);
                w.u8(b);
            }
        }
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(match r.u8()? {
            0 => Role::Function(r.u8()?),
            1 => Role::Data(r.u8()?),
            _ => return Err(r.error("not a connection role")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) use crate::control::{code, IopControlIoa};
    pub(super) use crate::declarations::{Resource, Topology};
    pub(super) use crate::testing::{block12, Bench, Shared};
    pub(super) use solstice_bus::declared::STATUS_COMPLETED;

    /// An activate whose DATA-OUT names `protocol` and `layer`.
    pub(super) fn activate_data(protocol: u8, layer: u8) -> Vec<u8> {
        let mut d = vec![0u8; 0x14];
        d[0x0c] = protocol;
        d[0x0d] = layer;
        d
    }

    pub(super) fn bench() -> (Bench, u32) {
        let (b, c, _) = bench_and_port();
        (b, c)
    }

    /// The bench, its control connection, and a handle on the port.
    fn bench_and_port() -> (Bench, u32, std::rc::Rc<std::cell::RefCell<LanIoa>>) {
        let control = IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_FFFF, "6756", "", "")]));
        let lan = LanIoa::new(control.activations());
        let (control, _) = Shared::new(control);
        let (lan, port) = Shared::new(lan);
        let mut b = Bench::new(Box::new(control));
        b.bus.units[0].ioas.insert(0, Box::new(lan));
        b.bus.units[0].ioas.push(Box::new(solstice_bus::ioa::LastResortIoa));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        (b, c, port)
    }

    /// Both layers activated (the MAC first, as the system does) and both data
    /// connections open: the bench, the port, the LLC's data connection, the MAC's.
    pub(super) fn line_up() -> (Bench, std::rc::Rc<std::cell::RefCell<LanIoa>>, u32, u32) {
        let (mut b, c, port) = bench_and_port();
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(PROTOCOL_ETHERNET, LAYER_MAC), &[]).completed();
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(PROTOCOL_ETHERNET, LAYER_LLC), &[]).completed();
        let first = crate::control::FIRST_ACTIVATION_ID;
        let llc = b.open_to(ServiceSelector::new(0x20, 0x20), first + 1, 0x0001_c00a);
        let mac = b.open_to(ServiceSelector::new(0x03, 0x03), first, 0x0001_c00c);
        (b, port, llc, mac)
    }

    /// What the port last handed the guest as DATA-IN for `code`.
    pub(super) fn filled(b: &Bench, want: u16) -> Vec<u8> {
        b.sink
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                solstice_bus::sink::Event::Filled { code, head, .. } if *code == want => Some(head.clone()),
                _ => None,
            })
            .expect("DATA-IN was filled")
    }

    /// The op-end `rec` carries `blob` behind the gate the guest copies it at.
    pub(super) fn assert_blob(rec: &[u8], blob: [u8; REPLY_BLOB_LEN]) {
        use solstice_bus::ring::{OFF_REPLY_BLOB, OFF_REPLY_GATE, REPLY_GATE_VAL};
        assert_eq!(rec[OFF_REPLY_GATE], REPLY_GATE_VAL, "the reply blob's gate");
        assert_eq!(&rec[OFF_REPLY_BLOB..OFF_REPLY_BLOB + REPLY_BLOB_LEN], &blob);
    }

    /// A port command's block: `+4 u16` the DATA-OUT length, `+6 u16` the count.
    pub(super) fn counted_block(code: u16, len: usize, count: u16) -> Vec<u8> {
        let mut blk = vec![0u8; 8];
        blk[0..2].copy_from_slice(&8u16.to_be_bytes());
        blk[2..4].copy_from_slice(&code.to_be_bytes());
        blk[4..6].copy_from_slice(&(len as u16).to_be_bytes());
        blk[6..8].copy_from_slice(&count.to_be_bytes());
        blk
    }

    /// One MIB variable as `0x0730`/`0x0731` name it.
    pub(super) fn mib_var(tree: u16, corr: u16, oid: &[u32]) -> Vec<u8> {
        let mut v = tree.to_be_bytes().to_vec();
        v.extend_from_slice(&((oid.len() * 4) as u16).to_be_bytes());
        v.extend_from_slice(&corr.to_be_bytes());
        for s in oid {
            v.extend_from_slice(&s.to_be_bytes());
        }
        v
    }

    #[test]
    fn the_port_claims_the_connections_opened_to_its_layers_and_names_their_roles() {
        let (mut b, c) = bench();
        let mac = b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(PROTOCOL_ETHERNET, LAYER_MAC), &[]);
        assert_eq!(mac.completed(), STATUS_COMPLETED.value());
        let llc = b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(PROTOCOL_ETHERNET, LAYER_LLC), &[]);
        assert_eq!(llc.completed(), STATUS_COMPLETED.value());
        let first = crate::control::FIRST_ACTIVATION_ID;
        let data = b.open_to(ServiceSelector::new(0x20, 0x20), first + 1, 0x0001_c00a);
        let a = b.ring(data, &block12(0x0660, 0, 0), &[], &[]);
        assert!(a.halted().contains("the LLC layer's data connection"), "{}", a.halted());
        let f = b.open_to(FUNCTION_PAIR, first, 0x0001_c008);
        assert!(b.ring(f, &block12(0x4d1a, 0, 0), &[], &[]).halted().contains("the MAC layer's function"));
    }

    #[test]
    fn the_port_reports_itself_operational_on_the_data_connection_once_it_opens() {
        let log = ActivationLog::default();
        log.borrow_mut().push(Activation {
            id: 8,
            ended: false,
            protocol: PROTOCOL_ETHERNET,
            layer: LAYER_LLC,
            conn: None,
            name: Vec::new(),
            held: None,
        });
        let mut lan = LanIoa::new(log);
        lan.connection_opened(3, FUNCTION_PAIR, 8, 100);
        lan.connection_opened(4, ServiceSelector::new(0x20, 0x20), 8, 100);
        assert!(lan.tick(100 + PORT_UP_DELAY.value() - 1).is_empty(), "not before the open's op-end");
        let out = lan.tick(100 + PORT_UP_DELAY.value());
        assert_eq!(out.len(), 2, "the status goes on the function and the data connection");
        let block = status_block(LLC_STATUS_BLOCK_LEN.value(), PORT_STATUS_TYPE.value(), PORT_STATUS_OPERATIONAL.value());
        assert_eq!(out.iter().map(|r| r.conn).collect::<Vec<_>>(), [3, 4]);
        assert!(out.iter().all(|r| r.buffer[AUTOSEND_BLOCK_AT..AUTOSEND_BLOCK_AT + block.len()] == block[..]));
        assert_eq!(&block[..8], &[0x00, 0x1c, 0x4d, 0x1a, 0, 0, 0, 5]);
        assert_eq!(lan.next_deadline(), None);
    }

    #[test]
    fn the_mac_configuration_carries_the_address_and_the_link() {
        let c = LanIoa::new(ActivationLog::default()).with_mac([0x02, 0, 0x35, 0xb5, 0xea, 0xa9]).mac_config();
        assert_eq!(&c[0..12], &[2, 0, 0x35, 0xb5, 0xea, 0xa9, 2, 0, 0x35, 0xb5, 0xea, 0xa9]);
        assert_eq!((c[0x9a], c[0x9b], c[0xa4], c[0xa5]), (1, 0, 1, 0));
        assert_eq!(&c[0xb6..0xb8], &[0x00, 0x1e]);
    }

    /// The IP assist on, with `addr`/24 its one interface.
    pub(super) fn assist_on(lan: &mut LanIoa, addr: [u8; 4]) {
        lan.ip.assist = true;
        lan.ip.interfaces = vec![Interface { addr, mask: [255, 255, 255, 0] }];
    }

    pub(super) fn port_with_wire() -> (LanIoa, solstice_devices::FakePort) {
        let wire = solstice_devices::FakePort::new();
        let mut lan = LanIoa::new(ActivationLog::default()).with_wire(Box::new(wire.clone()));
        lan.saps.push(Sap { sap: SAP_TYPE_USER, kind: 1, flags: 0x0320, correlator: 5, conn: 8, stats: SapStats::default() });
        lan.saps.push(Sap { sap: 0xaa, kind: 1, flags: SAP_OWNS_UNIT_DATA, correlator: 3, conn: 8, stats: SapStats::default() });
        (lan, wire)
    }

    pub(super) fn unit_data_entry(handle: u32, dst: [u8; 6], dix: u16, data: u16) -> Vec<u8> {
        let mut e = vec![0u8; UNIT_DATA_ENTRY_LEN];
        e[0..2].copy_from_slice(&(UNIT_DATA_ENTRY_LEN as u16).to_be_bytes());
        e[2..4].copy_from_slice(&UNIT_DATA_SEND.to_be_bytes());
        e[4..6].copy_from_slice(&dix.to_be_bytes());
        e[8..12].copy_from_slice(&handle.to_be_bytes());
        e[0x0c..0x12].copy_from_slice(&dst);
        e[0x18..0x1a].copy_from_slice(&data.to_be_bytes());
        e
    }

    #[test]
    fn an_open_to_a_twinax_activation_is_not_the_ports() {
        let (mut b, c) = bench();
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(0, 0), &[]).completed();
        let conn = b.open_to(ServiceSelector::WORKSTATION, crate::control::FIRST_ACTIVATION_ID, 0x0001_c004);
        // Nothing but the last resort takes it.
        assert!(b.ring(conn, &block12(0x0c0a, 0, 0), &[], &[]).halted().contains("LAST RESORT"));
    }

    /// A `0x0700` parameter: `{u16 length, u16 type, value}`.
    pub(super) fn param(t: u16, v: &[u8]) -> Vec<u8> {
        let mut p = (v.len() as u16).to_be_bytes().to_vec();
        p.extend_from_slice(&t.to_be_bytes());
        p.extend_from_slice(v);
        p
    }

    /// An IPv4 frame from `src` to the adapter carrying `ip` after the Ethernet header.
    pub(super) fn ipv4_frame(ip: &[u8]) -> Vec<u8> {
        let mut f = DEFAULT_MAC.value().to_vec();
        f.extend_from_slice(&[2, 0, 0x0a, 0x63, 0, 1, 0x08, 0x00]);
        f.extend_from_slice(ip);
        f
    }

    /// Open the Ethernet-II type user and SAP AA on `conn`.
    pub(super) fn open_type_user(b: &mut Bench, conn: u32) {
        let mut saps = vec![0u8; 2 * SAP_ENTRY_LEN];
        saps[0] = SAP_TYPE_USER;
        saps[4..8].copy_from_slice(&5u32.to_be_bytes());
        saps[SAP_ENTRY_LEN] = 0xaa;
        saps[SAP_ENTRY_LEN + 4..SAP_ENTRY_LEN + 8].copy_from_slice(&3u32.to_be_bytes());
        // Both owned by the opening connection, as STRTCP's 0x0c0f leaves them.
        saps[3] = SAP_OWNS_UNIT_DATA as u8;
        saps[SAP_ENTRY_LEN + 3] = SAP_OWNS_UNIT_DATA as u8;
        let mut blk = counted_block(OPEN_SAPS, saps.len(), 2);
        blk[0..2].copy_from_slice(&0x28u16.to_be_bytes());
        blk.resize(0x28, 0);
        b.ring(conn, &blk, &saps, &[(crate::testing::IN[0].0, 0x12c)]).completed();
    }

    /// An ARP request from 10.99.0.1 for `tip`.
    pub(super) fn arp_request(tip: [u8; 4]) -> Vec<u8> {
        let host = [2, 0, 0x0a, 0x63, 0, 1];
        let mut arp = vec![0xff; 6];
        arp.extend_from_slice(&host);
        arp.extend_from_slice(&[0x08, 0x06, 0, 1, 8, 0, 6, 4, 0, 1]);
        arp.extend_from_slice(&host);
        arp.extend_from_slice(&[10, 99, 0, 1]);
        arp.extend_from_slice(&[0; 6]);
        arp.extend_from_slice(&tip);
        arp
    }

    /// STRTCP's parameters: its ARP timers, the IP assist on and the interface's address.
    pub(super) fn start_ip_assist(b: &mut Bench, conn: u32) {
        let mut out = strtcp_arp_timers().concat();
        out.extend(param(PARAM_IP_ASSIST, &[1]));
        out.extend(param(PARAM_INTERFACE, &[10, 99, 0, 2, 255, 255, 255, 0]));
        b.ring(conn, &counted_block(SET_PARAMETERS, out.len(), 6), &out, &[]).completed();
    }

    /// STRTCP's ARP timers: 15 minutes idle, deleted then, 0.2 s between requests,
    /// 6 retries.
    fn strtcp_arp_timers() -> Vec<Vec<u8>> {
        vec![
            param(PARAM_ARP_IDLE, &[0, 0x3c]),
            param(PARAM_ARP_DELETE, &[0, 1]),
            param(PARAM_ARP_INTERVAL, &[0, 2]),
            param(PARAM_ARP_RETRIES, &[0, 6]),
        ]
    }

    pub(super) const DEFAULT_ARP_INTERVAL: u64 = ARP_INTERVAL_DEFAULT.value() as u64 * ARP_TIMER_TICK.value();
    pub(super) const DEFAULT_ARP_TRIES: u64 = ARP_RETRIES_DEFAULT.value() as u64 + 1;

    #[test]
    fn records_queued_for_a_connection_that_closes_are_not_posted() {
        let (mut b, port, llc, _) = line_up();
        let wire = solstice_devices::FakePort::new();
        port.borrow_mut().wire = Some(Box::new(wire.clone()));
        open_type_user(&mut b, llc);
        let mut f = DEFAULT_MAC.value().to_vec();
        f.extend_from_slice(&[2, 0, 0, 0, 0, 1, 0x88, 0xb5]);
        f.resize(60, 0x11);
        wire.deliver(f.clone());
        wire.deliver(f);
        // One tick: both frames go up as records, the ring takes one per tick.
        for i in 0..64u64 {
            b.mem.place(crate::testing::RING + i * 0x40, &[solstice_bus::ring::FREE]);
        }
        b.sink.drain();
        let step = b.step + 1_000_000;
        b.bus.tick(step, &mut b.mem, &mut b.sink);
        let posted = |b: &Bench| {
            b.sink.events.iter().filter(|e| matches!(e, solstice_bus::sink::Event::Posted { kind, .. } if *kind == "inbound")).count()
        };
        assert_eq!(posted(&b), 1);
        b.step = step;
        b.close(llc);
        assert_eq!(posted(&b), 0, "the second record was not posted without its connection");
        assert!(
            b.sink.events.iter().any(|e| matches!(e, solstice_bus::sink::Event::Trace(t) if t.contains("1 inbound records queued for connection") && t.contains("dropped"))),
            "the drop is traced"
        );
    }

    /// STRTCP's MIB sets (the first pair on the LLC connection, the second on
    /// the MAC's): 8.8.8.0 = 2, then 7.7.7.1 = N and 8.8.8.0 = 2, all of tree 0xffff.
    pub(super) const STRTCP_MIB_SETS: [(&str, &str); 4] = [
        ("0008073200260001", "01000802ffff0010000100000008000000080000000800000000000000000004000200000002"),
        ("0008073200480002", "01000801ffff00100001000000070000000700000007000000010000000000040103000003b7ffff0010000200000008000000080000000800000000000000000004000200000002"),
        ("0008073200260001", "02000e02ffff0010000100000008000000080000000800000000000000000004000200000002"),
        ("0008073200480002", "02000e01ffff0010000100000007000000070000000700000001000000000004010300000001ffff0010000200000008000000080000000800000000000000000004000200000002"),
    ];

    #[test]
    fn the_mac_configuration_and_the_arp_cache_complete_with_their_blobs() {
        let (mut b, _, llc, mac) = line_up();
        start_ip_assist(&mut b, llc);
        let a = b.ring(mac, &block12(READ_MAC_CONFIG, 0x00b8_0000, 0), &[], &[(crate::testing::IN[0].0, 0xb8)]);
        assert_eq!(a.completed(), 0);
        assert_blob(a.record.as_ref().unwrap(), response_blob(READ_MAC_CONFIG, [0, 0, 0]));
        assert_eq!(response_blob(READ_MAC_CONFIG, [0, 0, 0])[6..8], [0xcc, 0x31]);
        // STRTCP's add of the system's own address, its delete, and a flush: the blob names
        // the entry's address from block +8.
        let own = [0x00, 0x10, 0x07, 0x10, 0x01, 0, 0, 0, 10, 99, 0, 2, 10, 99, 0, 2];
        let mut delete = own;
        delete[7] = 2;
        let mut flush = own;
        flush[7] = 0xff;
        flush[8..12].copy_from_slice(&[0, 0, 0, 0]);
        for (blk, ip) in [(own, [10u8, 99, 0, 2]), (delete, [10, 99, 0, 2]), (flush, [0, 0, 0, 0])] {
            let a = b.ring(llc, &blk, &[], &[]);
            assert_eq!(a.completed(), 0);
            let blob = response_blob(ARP_CACHE, [u16::from_be_bytes([ip[0], ip[1]]), u16::from_be_bytes([ip[2], ip[3]]), 0]);
            assert_eq!(blob[6..12], [0xc7, 0x10, ip[0], ip[1], ip[2], ip[3]]);
            assert_blob(a.record.as_ref().unwrap(), blob);
        }
    }

    #[test]
    fn a_command_that_is_not_decoded_halts_with_its_role() {
        let (mut b, _, llc, _) = line_up();
        let why = b.ring(llc, &block12(0x0660, 0, 0), &[], &[]).halted().to_string();
        assert!(why.contains("0x0660") && why.contains("is not decoded"), "{why}");
        // A decoded command on the wrong layer is not decoded there.
        let why = b.ring(llc, &block12(READ_MAC_CONFIG, 0, 0), &[], &[]).halted().to_string();
        assert!(why.contains("the LLC layer's data connection"), "{why}");
    }

    /// A `0x0700` of `params` on `conn`: what the port answered.
    pub(super) fn set(b: &mut Bench, conn: u32, params: &[Vec<u8>]) -> crate::testing::Answer {
        let out: Vec<u8> = params.concat();
        b.ring(conn, &counted_block(SET_PARAMETERS, out.len(), params.len() as u16), &out, &[])
    }

    pub(super) fn ifc(addr: [u8; 4], mask: [u8; 4]) -> Vec<u8> {
        param(PARAM_INTERFACE, &[addr, mask].concat())
    }

    /// A refused command's status and blob.
    pub(super) fn refused_with(a: crate::testing::Answer) -> (u32, [u8; REPLY_BLOB_LEN]) {
        let status = a.completed();
        assert_ne!(status, STATUS_PORT_CLEAN.value(), "refused");
        let rec = a.record.expect("an op-end record");
        (status, rec[solstice_bus::ring::OFF_REPLY_BLOB..solstice_bus::ring::OFF_REPLY_BLOB + REPLY_BLOB_LEN].try_into().unwrap())
    }

    /// A `0x0720` of one 28-byte datagram for next hop `hop` from 10.99.0.2.
    pub(super) fn ip_send(lan: &mut LanIoa, hop: [u8; 4], step: u64) {
        let mut block = vec![0u8; IP_SEND_ENTRY_LEN];
        block[0..2].copy_from_slice(&0x14u16.to_be_bytes());
        block[2..4].copy_from_slice(&IP_SEND.to_be_bytes());
        block[6..8].copy_from_slice(&20u16.to_be_bytes());
        block[8..10].copy_from_slice(&8u16.to_be_bytes());
        block[0x0c..0x10].copy_from_slice(&hop);
        block[0x10..0x14].copy_from_slice(&[10, 99, 0, 2]);
        let mut cmd = crate::testing::fake_command(IP_SEND, &block, &[0x45u8; 28], ServiceSelector::new(0x20, 0x20));
        cmd.step = step;
        assert_eq!(lan.send_ip(&cmd), Outcome::Complete { status: STATUS_PORT_CLEAN.value() });
    }

    /// An ARP packet `op` from `sip` at `smac` for `tip`, to `dst`.
    pub(super) fn arp_frame(op: u16, smac: [u8; 6], sip: [u8; 4], tip: [u8; 4], dst: [u8; 6]) -> Vec<u8> {
        let mut f = dst.to_vec();
        f.extend_from_slice(&smac);
        f.extend_from_slice(&[0x08, 0x06, 0, 1, 8, 0, 6, 4]);
        f.extend_from_slice(&op.to_be_bytes());
        f.extend_from_slice(&smac);
        f.extend_from_slice(&sip);
        f.extend_from_slice(&[0; 6]);
        f.extend_from_slice(&tip);
        f
    }

    /// A 60-byte Ethernet-II frame for the adapter, to the type user.
    pub(super) fn type_user_frame() -> Vec<u8> {
        let mut f = DEFAULT_MAC.value().to_vec();
        f.extend_from_slice(&[2, 0, 0, 0, 0, 1, 0x88, 0xb5]);
        f.resize(60, 0x11);
        f
    }

    /// A `0x0101` trace start block, token `token`, every frame both ways.
    fn trace_start_block(token: u16) -> Vec<u8> {
        let mut b = vec![0u8; trace::START_BLOCK_LEN];
        b[0..2].copy_from_slice(&(trace::START_BLOCK_LEN as u16).to_be_bytes());
        b[2..4].copy_from_slice(&trace::START.to_be_bytes());
        b[0x0c..0x0e].copy_from_slice(&token.to_be_bytes());
        b[0x0e] = trace::DIR_BOTH;
        b
    }

    fn trace_stop_block(token: u16) -> Vec<u8> {
        let mut b = vec![0u8; trace::STOP_BLOCK_LEN];
        b[0..2].copy_from_slice(&(trace::STOP_BLOCK_LEN as u16).to_be_bytes());
        b[2..4].copy_from_slice(&trace::STOP.to_be_bytes());
        b[0x0c..0x0e].copy_from_slice(&token.to_be_bytes());
        b
    }

    #[test]
    fn an_answer_the_host_offers_too_little_data_in_for_halts_and_changes_nothing() {
        let (mut b, port, llc, mac) = line_up();
        let room = |n: u16| [(crate::testing::IN[0].0, n)];
        // 0x0c0d: two SAPs, room for one result record.  Neither opens.
        let mut saps = vec![0u8; 2 * SAP_ENTRY_LEN];
        saps[0] = 0x04;
        saps[SAP_ENTRY_LEN] = 0xaa;
        let mut blk = counted_block(OPEN_SAPS, saps.len(), 2);
        blk[0..2].copy_from_slice(&0x28u16.to_be_bytes());
        blk.resize(0x28, 0);
        let why = b.ring(llc, &blk, &saps, &room(0x0c)).halted().to_string();
        assert!(why.contains("open SAPs: the host offers 0xc bytes of DATA-IN for the 0x18-byte answer"), "{why}");
        assert!(port.borrow().saps.is_empty(), "no SAP opened");
        open_type_user(&mut b, llc);
        // 0x0c0f: a second connection registers for AA's unit data, with no room for its record.
        let other = b.open_to(ServiceSelector::new(0x20, 0x20), crate::control::FIRST_ACTIVATION_ID + 1, 0x0001_c00e);
        let mut m = vec![0u8; SAP_ENTRY_LEN];
        m[0] = 0x80;
        m[3] = 0xa0;
        m[4..8].copy_from_slice(&(SAP_HANDLE_PREFIX.value() | 0xaa).to_be_bytes());
        let why = b.ring(other, &counted_block(MODIFY_SAPS, m.len(), 1), &m, &room(0x08)).halted().to_string();
        assert!(why.contains("modify SAPs: the host offers 0x8 bytes"), "{why}");
        assert_eq!(port.borrow().saps.iter().find(|s| s.sap == 0xaa).unwrap().conn, llc, "not registered");
        // 0x0c0e: close every SAP, room for one of the two records.  Both stay open.
        let why = b.ring(llc, &counted_block(CLOSE_SAPS, 0, CLOSE_ALL_SAPS), &[], &room(0x0c)).halted().to_string();
        assert!(why.contains("close SAPs: the host offers 0xc bytes of DATA-IN for the 0x18-byte answer"), "{why}");
        assert_eq!(port.borrow().saps.len(), 2);
        // 0x0c31: less than the configuration.
        let why = b.ring(mac, &block12(READ_MAC_CONFIG, 0x00b8_0000, 0), &[], &room(0x40)).halted().to_string();
        assert!(why.contains("read MAC configuration: the host offers 0x40 bytes of DATA-IN for the 0xb8-byte answer"), "{why}");
        // 0x0103: the stop's 12 bytes do not fit.  The trace runs on.
        assert_eq!(b.ring(mac, &trace_start_block(7), &[], &[]).completed(), STATUS_PORT_CLEAN.value());
        let why = b.ring(mac, &trace_stop_block(7), &[], &room(0x08)).halted().to_string();
        assert!(why.contains("trace stop: the host offers 0x8 bytes of DATA-IN for the 0xc-byte answer"), "{why}");
        assert!(port.borrow().trace.running(), "the trace was not stopped");
        assert_eq!(b.ring(mac, &trace_stop_block(7), &[], &room(0x0c)).completed(), STATUS_PORT_CLEAN.value());
        assert!(!port.borrow().trace.running());
    }

    #[test]
    fn a_trace_start_or_stop_the_mac_layer_refuses_is_answered_with_its_status_not_halted() {
        let (mut b, port, _, mac) = line_up();
        let room = [(crate::testing::IN[0].0, 0x0c)];
        // A stop with no trace running: 0x33001450, the stop's token, no DATA-IN.
        let a = b.ring(mac, &trace_stop_block(5), &[], &room);
        assert_eq!(refused_with(a), (trace::REFUSED_NOT_RUNNING, response_blob(trace::STOP, [5, 0, 0])));
        assert!(!b.sink.events.iter().any(|e| matches!(e, solstice_bus::sink::Event::Filled { .. })), "no DATA-IN");
        // A second start: 0x33001464, the second start's token; the first runs on.
        assert_eq!(b.ring(mac, &trace_start_block(7), &[], &[]).completed(), STATUS_PORT_CLEAN.value());
        let a = b.ring(mac, &trace_start_block(8), &[], &[]);
        assert_eq!(refused_with(a), (trace::REFUSED_RUNNING, response_blob(trace::START, [8, 0, 0])));
        assert!(b.sink.events.iter().any(|e| matches!(e, solstice_bus::sink::Event::Trace(t) if t.starts_with(FAILED) && t.contains("refused 0x33001464"))));
        // A stop naming another token: refused, and the trace runs on until its own stop.
        let a = b.ring(mac, &trace_stop_block(8), &[], &room);
        assert_eq!(refused_with(a), (trace::REFUSED_NOT_RUNNING, response_blob(trace::STOP, [8, 0, 0])));
        assert!(port.borrow().trace.running());
        assert_eq!(b.ring(mac, &trace_stop_block(7), &[], &room).completed(), STATUS_PORT_CLEAN.value());
        assert!(!port.borrow().trace.running());
    }

    #[test]
    fn the_port_is_busy_until_its_connections_close_and_its_layers_are_deactivated() {
        let (mut b, c, port) = bench_and_port();
        assert!(port.borrow().busy_reasons().is_empty(), "no line: quiet");
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(PROTOCOL_ETHERNET, LAYER_MAC), &[]).completed();
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &activate_data(PROTOCOL_ETHERNET, LAYER_LLC), &[]).completed();
        let first = crate::control::FIRST_ACTIVATION_ID;
        let why = port.borrow().busy_reasons();
        assert!(why.iter().any(|r| r.contains("2 task-layer activations")), "{why:?}");
        let llc = b.open_to(ServiceSelector::new(0x20, 0x20), first + 1, 0x0001_c00a);
        let mac = b.open_to(ServiceSelector::new(0x03, 0x03), first, 0x0001_c00c);
        let why = port.borrow().busy_reasons();
        assert!(why.iter().any(|r| r.contains("2 connections open")), "{why:?}");
        // A trace started and one frame recorded: running, then its last buffer unsent.
        b.ring(mac, &trace_start_block(9), &[], &[]).completed();
        assert!(port.borrow().busy_reasons().iter().any(|r| r.contains("trace is running")));
        port.borrow_mut().trace.sent(&[0xff; 60], b.step);
        let stop = trace_stop_block(9);
        port.borrow_mut().trace.stop_answer(&crate::testing::fake_command(trace::STOP, &stop, &[], ServiceSelector::new(3, 3))).unwrap();
        let why = port.borrow().busy_reasons();
        assert!(why.iter().any(|r| r.contains("1 trace buffers not yet sent")), "{why:?}");
        port.borrow_mut().tick(u64::MAX);
        // Vary off: the connections close, then the layers are deactivated, in that order.
        b.close(llc);
        b.close(mac);
        let why = port.borrow().busy_reasons();
        assert_eq!(why, ["2 task-layer activations not deactivated"], "{why:?}");
        for id in [first + 1, first] {
            b.ring(c, &block12(code::DEACTIVATE, 0, id), &[], &[]).completed();
        }
        assert!(port.borrow().busy_reasons().is_empty(), "{:?}", port.borrow().busy_reasons());
    }
    #[test]
    fn the_control_connection_opened_again_ends_the_activations_and_the_line_before_it() {
        let (mut b, port, llc, _) = line_up();
        let wire = solstice_devices::FakePort::new();
        port.borrow_mut().wire = Some(Box::new(wire.clone()));
        open_type_user(&mut b, llc);
        start_ip_assist(&mut b, llc);
        assert!(!port.borrow().busy_reasons().is_empty());
        // The system starts over with the IOP: its control connection opens again.
        let c2 = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c102);
        {
            let p = port.borrow();
            assert!(p.saps.is_empty() && p.conns.is_empty() && p.ip.interfaces.is_empty() && p.ip.ip_conn.is_none());
            assert!(p.busy_reasons().is_empty(), "{:?}", p.busy_reasons());
            assert!(p.activations.borrow().iter().all(|a| a.ended), "every activation before it ended");
        }
        assert!(
            b.sink.events.iter().any(|e| matches!(e, solstice_bus::sink::Event::Trace(t) if t.contains("opened again") && t.starts_with("LAN| "))),
            "the reset is noted"
        );
        // A connection from before is gone: the bus forgot it when the system started over,
        // so a command on it reaches no controller.
        let why = b.ring(llc, &counted_block(CLOSE_SAPS, 0, CLOSE_ALL_SAPS), &[], &[(crate::testing::IN[0].0, 0x12c)]).declined().to_string();
        assert!(why.contains("unknown connection"), "{why}");
        // A frame for the old address finds no line: thrown away, not answered.
        wire.deliver(arp_request([10, 99, 0, 2]));
        port.borrow_mut().tick(b.step + 1_000_000);
        assert!(wire.sent.borrow().is_empty());
        // The line comes up again under the new activations, as on a first IPL.
        b.ring(c2, &block12(code::ACTIVATE, 0, 0), &activate_data(PROTOCOL_ETHERNET, LAYER_MAC), &[]).completed();
        b.ring(c2, &block12(code::ACTIVATE, 0, 0), &activate_data(PROTOCOL_ETHERNET, LAYER_LLC), &[]).completed();
        let first = crate::control::FIRST_ACTIVATION_ID;
        let llc2 = b.open_to(ServiceSelector::new(0x20, 0x20), first + 3, 0x0001_c10a);
        open_type_user(&mut b, llc2);
        assert_eq!(port.borrow().saps.len(), 2);
    }
    #[test]
    fn every_line_that_says_something_was_lost_dropped_or_refused_carries_the_failure_mark() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        // From the wire: a runt, a frame too long, a datagram that does not hold together, an
        // ARP packet not learned from.
        wire.deliver(vec![0xff; 10]);
        let mut long = type_user_frame();
        long.resize(MAX_FRAME + 1, 0);
        wire.deliver(long);
        wire.deliver(ipv4_frame(&[0x40, 0, 0, 4]));
        wire.deliver(arp_frame(1, [2, 0, 0, 0, 0, 0x66], [10, 99, 0, 2], [10, 99, 0, 2], [0xff; 6]));
        lan.tick(1);
        // An unanswered hop, asked as often as the retries allow, then its datagram dropped; the queue for ARP full.
        ip_send(&mut lan, [10, 99, 0, 1], 2);
        for k in 1..=DEFAULT_ARP_TRIES {
            lan.tick(2 + k * DEFAULT_ARP_INTERVAL);
        }
        for _ in 0..=ARP_QUEUE_MAX.value() {
            ip_send(&mut lan, [10, 99, 0, 3], 1 << 40);
        }
        // A full ARP cache forgets one.
        for k in 0..=ARP_CACHE_MAX.value() {
            lan.arp_learn([10, 1, (k >> 8) as u8, k as u8], [2, 0, 0, 0, 0, 1], IpFraming::EthernetII, k as u64);
        }
        // The IP assist ends with a datagram held.
        lan.end_ip_assist("step 9", "a test");
        // No SAP open: what the wire delivers is discarded.
        lan.saps.clear();
        wire.deliver(type_user_frame());
        lan.tick(1 << 41);
        let failed: Vec<String> = lan.notes.lines().filter(|l| l.starts_with(FAILED)).map(String::from).collect();
        for what in [
            "no whole Ethernet header",
            "longer than the adapter's",
            "dropped from the wire",
            "not learned",
            "did not answer 11 ARP requests",
            "already wait for ARP",
            "ARP cache full",
            "IP assist ended",
            "frames from the wire discarded",
        ] {
            assert!(failed.iter().any(|l| l.contains(what)), "{what} is not marked: {failed:#?}");
        }
        // And nothing that went as it should is.
        assert!(!failed.iter().any(|l| l.contains(" sent ") && !l.contains("not sent")), "{failed:#?}");
        // A frame the wire refuses, a SAP named that is not open, a trace ended by its
        // connection closing.
        let mut lan = LanIoa::new(ActivationLog::default()).with_wire(Box::new(RefusingWire));
        lan.saps.push(Sap { sap: SAP_TYPE_USER, kind: 1, flags: SAP_OWNS_UNIT_DATA, correlator: 5, conn: 8, stats: SapStats::default() });
        assert!(!lan.transmit(&[0xff; 60], 1, "a test frame"));
        lan.trace.start(
            &crate::testing::fake_command(trace::START, &trace_start_block(1), &[], ServiceSelector::new(3, 3)),
            &mut lan.notes,
        );
        lan.trace.connection_closed(2, &mut lan.notes);
        let failed: Vec<&str> = lan.notes.lines().filter(|l| l.starts_with(FAILED)).collect();
        assert!(failed.iter().any(|l| l.contains("frame not sent")), "{failed:?}");
        assert!(failed.iter().any(|l| l.contains("the trace running on it ended")), "{failed:?}");
        let (mut b, _, llc, _) = line_up();
        let marked = |b: &Bench, what: &str| {
            b.sink.events.iter().any(|e| matches!(e, solstice_bus::sink::Event::Trace(t) if t.starts_with(FAILED) && t.contains(what)))
        };
        let h = (SAP_HANDLE_PREFIX.value() | 0x12).to_be_bytes();
        b.ring(llc, &counted_block(CLOSE_SAPS, 4, 1), &h, &[(crate::testing::IN[0].0, 0x12c)]).completed();
        assert!(marked(&b, "close SAP: handle 0xe2c1d712 names no open SAP"));
        let mut m = vec![0u8; SAP_ENTRY_LEN];
        m[0] = 0x80;
        m[4..8].copy_from_slice(&h);
        b.ring(llc, &counted_block(MODIFY_SAPS, m.len(), 1), &m, &[(crate::testing::IN[0].0, 0x12c)]).completed();
        assert!(marked(&b, "modify SAP handle 0xe2c1d712"));
    }

    /// A wire that refuses every frame.
    struct RefusingWire;
    impl EthernetPort for RefusingWire {
        fn send(&mut self, _frame: &[u8]) -> Result<(), String> {
            Err("the interface is gone".into())
        }
        fn recv(&mut self) -> Option<Vec<u8>> {
            None
        }
        fn describe(&self) -> String {
            "a refusing test wire".into()
        }
    }

    #[test]
    fn a_status_note_shows_its_block_and_no_more() {
        let log = ActivationLog::default();
        log.borrow_mut().push(Activation { id: 8, ended: false, protocol: PROTOCOL_ETHERNET, layer: LAYER_MAC, conn: None, name: Vec::new(), held: None });
        let mut lan = LanIoa::new(log);
        lan.connection_opened(4, ServiceSelector::new(3, 3), 8, 0);
        let out = lan.tick(PORT_UP_DELAY.value());
        assert_eq!(up_block(&out[0]).len(), STATUS_BLOCK_LEN.value() as usize, "the MAC layer's 0x18-byte block");
        let note = lan.notes.lines().find(|l| l.contains("status to the host")).unwrap().to_string();
        assert!(
            note.contains(": 00184d1a0000000500000000120010000000000000000000 -- the MAC layer is operational"),
            "{note}"
        );
    }
    #[test]
    fn the_ports_times_scale_to_the_declared_clock_rate() {
        // Half the reference rate: every time is half as many ticks.
        let (lan, wire) = port_with_wire();
        let mut lan = lan.with_clock_rate(REFERENCE_RATE.value() / 2);
        assist_on(&mut lan, [10, 99, 0, 2]);
        ip_send(&mut lan, [10, 99, 0, 1], 1_000);
        assert_eq!(lan.ip.arp_pending[0].next_try, 1_000 + DEFAULT_ARP_INTERVAL / 2, "a 1 s retry");
        lan.tick(0);
        assert_eq!(lan.next_deadline(), Some(1_000 + WIRE_POLL_ACTIVE.value() / 2), "the next look after a send");
        lan.arp_learn([10, 99, 0, 7], [2, 0, 0, 0, 0, 7], IpFraming::EthernetII, 0);
        lan.ip.arp_timers.delete = true;
        let idle = ARP_IDLE_DEFAULT.value() as u64 * ARP_TIMER_TICK.value();
        assert!(lan.arp_entry([10, 99, 0, 7], idle / 2 - 1).is_some());
        assert!(lan.arp_entry([10, 99, 0, 7], idle / 2).is_none(), "10 minutes, at this rate");
        // The trace's IOP clock counts 10 us units of this rate's seconds.
        lan.trace.start(
            &crate::testing::fake_command(trace::START, &trace_start_block(3), &[], ServiceSelector::new(3, 3)),
            &mut lan.notes,
        );
        let stop = trace_stop_block(3);
        let mut cmd = crate::testing::fake_command(trace::STOP, &stop, &[], ServiceSelector::new(3, 3));
        cmd.step = REFERENCE_RATE.value() / 2;
        let answer = lan.trace.stop_answer(&cmd).unwrap();
        assert_eq!(u32::from_be_bytes([answer[8], answer[9], answer[10], answer[11]]), 100_000, "one second");
        drop(wire);
    }

    #[test]
    fn a_mib_get_or_a_mac_configuration_read_not_as_decoded_halts() {
        let (mut b, _, llc, mac) = line_up();
        let room = [(crate::testing::IN[0].0, 0x1000)];
        let mut one = vec![0x02, 0x00, 0x12, 0x01];
        one.extend(mib_var(1, 1, &[2, 2, 1, 10, 2]));
        // No variable; two named and one there; an OID longer than the list.
        let why = b.ring(llc, &counted_block(MIB_GET, one.len(), 0), &one, &room).halted().to_string();
        assert!(why.contains("MIB get block not as decoded"), "{why}");
        let why = b.ring(llc, &counted_block(MIB_GET, one.len(), 2), &one, &room).halted().to_string();
        assert!(why.contains("MIB get list runs short"), "{why}");
        let mut long = one.clone();
        long[6..8].copy_from_slice(&0x40u16.to_be_bytes());
        let why = b.ring(llc, &counted_block(MIB_GET_NEXT, long.len(), 1), &long, &room).halted().to_string();
        assert!(why.contains("MIB get variable runs short"), "{why}");
        // 0x0c31: another block length, another length asked.
        let mut short = block12(READ_MAC_CONFIG, 0x00b8_0000, 0)[..8].to_vec();
        short[0..2].copy_from_slice(&8u16.to_be_bytes());
        for blk in [short, block12(READ_MAC_CONFIG, 0x0040_0000, 0)] {
            let why = b.ring(mac, &blk, &[], &room).halted().to_string();
            assert!(why.contains("read-MAC-configuration block not as expected"), "{why}");
        }
    }
    /// A system's whole session: the line varied on, STRTCP, a ping from the host, ENDTCP, the
    /// line varied off -- every command the system sends, in that order, on the connections it
    /// sends it on.  The 0x0c0d and 0x0c0f blocks, the ARP-cache delete's block, the 21
    /// variables ENDTCP's MIB get names (the LLC layer's counters) and the ping's frames are
    /// composed here.  The activates' blocks carry zeros where the system names what the IOP is
    /// to load (the port reads only the name in their data).
    #[test]
    fn a_vary_on_strtcp_ping_endtcp_vary_off_session_replays_to_a_quiet_port() {
        use crate::testing::block_of;
        let (mut b, c, port) = bench_and_port();
        let wire = solstice_devices::FakePort::new();
        port.borrow_mut().wire = Some(Box::new(wire.clone()));
        let host: [u8; 6] = [0xd6, 0x80, 0x2a, 0x54, 0xfb, 0xd8];
        // Vary on: the MAC layer, then the LLC layer, activated.
        let activate = |b: &mut Bench, block: &str, data: &str| -> u32 {
            let a = b.ring(c, &block_of(block), &block_of(data), &[]);
            assert_eq!(a.completed(), STATUS_COMPLETED.value());
            let r = a.record.unwrap();
            let at = solstice_bus::ring::OFF_REPLY_BLOB;
            u32::from_be_bytes([r[at], r[at + 1], r[at + 2], r[at + 3]])
        };
        let mac_layer = activate(
            &mut b,
            "002c0aa300000014000000000000000000000000000000000000000000000000000000000000000000000000",
            "f0aab0cfc3061000000000000904000000000000",
        );
        let llc_layer = activate(
            &mut b,
            "002c0aa300000014000000000000000000000000000000000000000000000000000000000000000000000000",
            "f0aab0cfc3059e80000000000901000000000000",
        );
        // The four opens, each naming its layer's activation at +0x0e.
        let open = |b: &mut Bench, block: &str, activation: u32| -> u32 {
            let mut blk = block_of(block);
            blk[0x0e..0x12].copy_from_slice(&activation.to_be_bytes());
            let local = u32::from_be_bytes([blk[4], blk[5], blk[6], blk[7]]);
            b.ring(0xffff_ffff, &blk, &[], &[]);
            b.bus.units[0].conns.by_local(local).expect("opened").id
        };
        let mac_fn = open(&mut b, "002801000001c007000100010004000100060000001f000000100700000000000000000000000000", mac_layer);
        let llc_fn = open(&mut b, "002801000001c008000100010004000100070000001f000000100800000000000000000000000000", llc_layer);
        let llc = open(&mut b, "002801000001c009002000200004000100070000001f000000100900000000000000000000000000", llc_layer);
        let mac = open(&mut b, "002801000001c00a000300030004000100060000001f000000100a00000000000000000000000000", mac_layer);
        // The SAPs (04/03 0140, 12/01, AA/01, C8/01 0220, 00/01 0300; correlators 1-5), into 0x12c
        // bytes of DATA-IN; then the MAC configuration.
        let mut saps = Vec::new();
        for (sap, kind, flags, corr) in [(0x04u8, 3u8, 0x0140u16, 1u32), (0x12, 1, 0, 2), (0xaa, 1, 0, 3), (0xc8, 1, 0x0220, 4), (0x00, 1, 0x0300, 5)] {
            let mut e = vec![sap, kind];
            e.extend_from_slice(&flags.to_be_bytes());
            e.extend_from_slice(&corr.to_be_bytes());
            e.resize(SAP_ENTRY_LEN, 0);
            saps.extend(e);
        }
        let room = [(crate::testing::IN[0].0, 0x12c)];
        let a = b.ring(llc, &counted_block(OPEN_SAPS, saps.len(), 5), &saps, &room);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), response_blob(OPEN_SAPS, [0, 5, 0]));
        assert_eq!(b.ring(mac, &block12(READ_MAC_CONFIG, 0x00b8_0000, 0), &[], &[(crate::testing::IN[0].0, 0xb8)]).completed(), 0);
        // STRTCP: AA and 00 registered for unit data by their handles, the parameters, the ARP
        // cache's entry for the system's own address, multicast, the MIB sets.
        let modify = |b: &mut Bench, registration: u8| {
            let mut m = Vec::new();
            for sap in [0xaau8, 0x00] {
                let mut e = vec![0x80, 0, 0, registration];
                e.extend_from_slice(&(SAP_HANDLE_PREFIX.value() | sap as u32).to_be_bytes());
                e.resize(SAP_ENTRY_LEN, 0);
                m.extend(e);
            }
            assert_eq!(b.ring(llc, &counted_block(MODIFY_SAPS, m.len(), 2), &m, &room).completed(), 0);
        };
        modify(&mut b, 0xa0);
        let mut strtcp: Vec<Vec<u8>> = [(0x00ffu16, 0u16), (0x0102, 0x3c), (0x0103, 1), (0x0104, 2), (0x0105, 6), (0x0201, 0), (0x0301, 1)]
            .iter()
            .map(|(t, v)| param(*t, &v.to_be_bytes()))
            .collect();
        for (t, v) in [(0x0302u16, 0u16), (0x0303, 0), (0x0304, 0), (0x0305, 0), (0x0306, 0x0a), (0x0307, 5), (0x0308, 0), (0x030d, 0), (0x030e, 0), (0x0501, 0), (0x0502, 0), (0x0601, 0), (0x0602, 0), (0x0106, 0)] {
            strtcp.push(param(t, &v.to_be_bytes()));
        }
        strtcp.push(ifc([10, 99, 0, 2], [255, 255, 255, 0]));
        strtcp.push(param(0x030b, &[0x7f, 0, 0, 1, 0xff, 0, 0, 0]));
        assert_eq!(set(&mut b, llc, &strtcp).completed(), 0);
        let mut delete = block_of("00100710010000000a6300020a630002");
        delete[7] = 2;
        assert_eq!(b.ring(llc, &delete, &[], &[]).completed(), 0);
        assert_eq!(b.ring(llc, &block_of("00100710010000000a6300020a630002"), &[], &[]).completed(), 0);
        {
            // The ARP-cache add announced the address and answered its own announcement.
            let mut sent = wire.sent.borrow_mut();
            assert_eq!(sent.len(), 4, "the gratuitous ARP and the answer to it, Ethernet II and SNAP");
            assert_eq!(&sent[0][0..6], &[0xff; 6]);
            assert_eq!(&sent[2][0..6], &DEFAULT_MAC.value());
            sent.clear();
        }
        assert_eq!(set(&mut b, llc, &[param(0x0310, &[0xe0, 0, 0, 1, 0xff, 0xff, 0xff, 0])]).completed(), 0);
        for (i, (block, data)) in STRTCP_MIB_SETS.iter().enumerate() {
            let conn = if i < 2 { llc } else { mac };
            assert_eq!(b.ring(conn, &block_of(block), &block_of(data), &room).completed(), 0);
        }
        // A ping from the host: its ARP request is answered, its echo request goes up, and the
        // system's echo reply goes to the MAC the ARP taught.
        let before = (port.borrow().mib.interface, port.borrow().saps.iter().find(|s| s.sap == 0).unwrap().stats);
        let mac_before = port.borrow().mac_stats;
        let request = arp_frame(1, host, [10, 99, 0, 1], [10, 99, 0, 2], [0xff; 6]);
        let request_len = request.len();
        wire.deliver(request);
        let mut echo = vec![0x45, 0, 0, 84, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 0, 1, 10, 99, 0, 2];
        echo.resize(84, 0x08);
        let mut f = DEFAULT_MAC.value().to_vec();
        f.extend_from_slice(&host);
        f.extend_from_slice(&[0x08, 0x00]);
        f.extend_from_slice(&echo);
        wire.deliver(f);
        let step = b.step + 1_000_000;
        b.settle(step);
        b.step = step;
        assert_eq!(port.borrow().frames_in, 2);
        let mut reply = vec![0u8; IP_SEND_ENTRY_LEN];
        reply[0..2].copy_from_slice(&0x14u16.to_be_bytes());
        reply[2..4].copy_from_slice(&IP_SEND.to_be_bytes());
        reply[6..8].copy_from_slice(&20u16.to_be_bytes());
        reply[8..10].copy_from_slice(&64u16.to_be_bytes());
        reply[0x0c..0x10].copy_from_slice(&[10, 99, 0, 1]);
        reply[0x10..0x14].copy_from_slice(&[10, 99, 0, 2]);
        assert_eq!(b.ring(llc, &reply, &echo, &[]).completed(), 0);
        {
            let sent = wire.sent.borrow();
            assert_eq!(sent.len(), 2, "the ARP reply and the echo reply");
            assert_eq!((&sent[0][0..6], &sent[0][12..14]), (&host[..], &[0x08, 0x06][..]));
            assert_eq!((&sent[1][0..6], &sent[1][12..14]), (&host[..], &[0x08, 0x00][..]));
        }
        {
            // The interface counted the exchange as the adapter does: the broadcast ARP request
            // in as non-unicast (at least 60 octets), the echo request in, the ARP reply and the
            // echo reply out (unpadded); SAP 00 counted both frames it looked at, from their
            // type fields.
            let p = port.borrow();
            let (i, was) = (p.mib.interface, before.0);
            assert_eq!(i.in_nucast - was.in_nucast, 1);
            assert_eq!(i.in_ucast - was.in_ucast, 1);
            assert_eq!(i.in_octets - was.in_octets, (request_len.max(60) + 98) as u32);
            assert_eq!((i.out_ucast - was.out_ucast, i.out_nucast - was.out_nucast), (2, 0));
            assert_eq!(i.out_octets - was.out_octets, (42 + 98) as u32);
            let tu = p.saps.iter().find(|s| s.sap == 0).unwrap().stats;
            assert_eq!(tu.frames_received - before.1.frames_received, 2);
            assert_eq!(tu.bytes_received - before.1.bytes_received, (request_len - 12 + 86) as u32);
            assert_eq!(tu.frames_sent, before.1.frames_sent, "the IP assist's sends are not the SAP's");
            // The MAC counted the same frames: received as the chip counts them (at least 60,
            // and the FCS), sent as handed over.
            let m = p.mac_stats;
            assert_eq!((m.rx_frames - mac_before.rx_frames, m.tx_frames - mac_before.tx_frames), (2, 2));
            assert_eq!(m.rx_bytes - mac_before.rx_bytes, (request_len.max(60) + 4 + 98 + 4) as u32);
            assert_eq!(m.tx_bytes - mac_before.tx_bytes, (42 + 98) as u32);
        }
        // ENDTCP: the loopback entry deleted, the 21 counters read (answered with their blob), 00ff,
        // AA and 00 registered for station events only.
        assert_eq!(set(&mut b, llc, &[param(0x030b, &[0x7f, 0, 0, 1, 0, 0, 0, 0])]).completed(), 0);
        let mut get = vec![0x02, 0x00, 0x12, 0x01];
        for (i, (_, p)) in counters::LLC_MIB.iter().take(21).enumerate() {
            let mut oid = p.to_vec();
            oid.push(0);
            get.extend(mib_var(1, i as u16, &oid));
        }
        let a = b.ring(llc, &counted_block(MIB_GET, get.len(), 21), &get, &[(crate::testing::IN[0].0, 0x1000)]);
        assert_eq!(a.completed(), 0);
        assert_eq!(&a.record.as_ref().unwrap()[solstice_bus::ring::OFF_REPLY_BLOB + 6..solstice_bus::ring::OFF_REPLY_BLOB + 8], &[0xc7, 0x30]);
        assert_eq!(set(&mut b, llc, &[param(0x00ff, &[0, 0])]).completed(), 0);
        modify(&mut b, 0x20);
        // Vary off: every SAP closed, the four connections closed, the LLC layer then the MAC
        // layer deactivated.
        let a = b.ring(llc, &counted_block(CLOSE_SAPS, 0, CLOSE_ALL_SAPS), &[], &room);
        assert_eq!(a.completed(), 0);
        assert_blob(a.record.as_ref().unwrap(), response_blob(CLOSE_SAPS, [0, 5, 0]));
        for conn in [llc, mac, mac_fn, llc_fn] {
            b.close(conn);
        }
        for id in [llc_layer, mac_layer] {
            assert_eq!(b.ring(c, &block12(code::DEACTIVATE, 0, id), &[], &[]).completed(), STATUS_COMPLETED.value());
        }
        let p = port.borrow();
        assert!(p.busy_reasons().is_empty(), "{:?}", p.busy_reasons());
        assert_eq!((p.frames_dropped, p.rx_undelivered), (0, 0));
        assert!(p.activations.borrow().iter().all(|a| a.ended));
    }
}
