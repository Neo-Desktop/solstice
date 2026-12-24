//! The link: the wire's carrier as the MAC layer finds it, the adapter's failure, and the
//! port's part in the system's line recovery.
//!
//! The MAC layer never polls the link: the [`LOST_CARRIER_LIMIT`]th transmit in a row that
//! completes with lost carrier fails the adapter, and a `0x4d1a` type 5 [`MAC_FAILED`] goes on
//! every connection open to the MAC layer; the LLC layer then fails each send with
//! [`MAC_FAILED`] and nothing is received.  A connection to the LLC layer that closes while
//! its MAC is failed closes the MAC; until the next open of an LLC connection restarts it, the
//! LLC layer refuses sends and SAP and station commands with [`REFUSED_NOT_ACTIVE`] and
//! everything but a few with [`REFUSED_OTHER`].  The restart reports
//! [`super::PORT_STATUS_OPERATIONAL`] on carrier, [`PORT_FAILED`] without.  A failed
//! adapter's link stations stand still (`LanIoa::stations_frozen`).  The system fails the
//! line on the `0x4d1a` and its recovery closes and reopens the line's SAPs and connections.
//!
//! On a TAP interface the wire says its link state ([`EthernetPort::link_down`]); a frame the
//! port sends while it is down is the transmit that loses carrier.

use solstice_bus::declared::Declared;
use solstice_bus::ioa::{Command, Outcome, Reply};

use super::{
    response_blob, LanIoa, Role, FAILED, IP_SEND, LAYER_LLC, LAYER_MAC,
    LLC_STATUS_BLOCK_LEN, PORT_STATUS_OPERATIONAL, PORT_STATUS_TYPE, PORT_UP_DELAY, STATISTICS, STATUS_BLOCK_LEN,
    UNIT_DATA_SEND,
};

/// Transmits in a row that lose carrier before the adapter fails.
pub const LOST_CARRIER_LIMIT: Declared<u32> = Declared::new(
    5,
    "required — the port fails the adapter (0x53001ae3) at the 5th transmit in a row that completes with lost carrier; a good completion starts the count over",
);
/// The status of a failed adapter.
pub const MAC_FAILED: Declared<u32> = Declared::new(
    0x5300_1a80,
    "required — the adapter failed: the 0x4d1a type 5 code on every MAC-layer connection and the status of every send it cannot make; the system fails the line on it",
);
/// The status of a port whose MAC bring-up failed.
pub const PORT_FAILED: Declared<u32> = Declared::new(
    0x5300_2ac0,
    "required — the MAC bring-up failed: the 0x4d1a type 5 code on the LLC layer's connections in place of 0x12002000; the system fails the line on it",
);
/// What the LLC layer answers a send, SAP or station command with while its MAC is closed.
pub const REFUSED_NOT_ACTIVE: Declared<u32> = Declared::new(
    0x3300_2aa5,
    "declared — the refusal of 0x0d00/01/10/11/12, 0x0c0a-0f, 0x0660/61, 0x0c20, 0x0c31, 0x0d50 while the MAC is closed after a failure; the system sends none of them then: its line recovery closes its connections and opens new ones",
);
/// ... and every other command but those it takes in that state.
pub const REFUSED_OTHER: Declared<u32> = Declared::new(
    0x3300_2a8e,
    "declared — the refusal of every other command but 0x0387, 0x0442, 0x0700, 0x0701 while the MAC is closed after a failure; the system sends none of them then: its line recovery closes its connections and opens new ones",
);

/// The MAC layer's error notification for the lost-carrier failure: `0x0583` on the IOP's
/// control connection, sent before its failure status.
pub const ERROR_NOTIFICATION: u16 = 0x0583;
/// Its reference code: with the adapter's type the system shows it as SRC 2723 A6E3.
pub const LOST_CARRIER_REF: Declared<u16> = Declared::new(
    0xa6e3,
    "required — the reference code of an adapter failed by transmits that lost carrier, with 0x53001ae3; the system shows the AER data's +8 as the SRC's reference code (SRC 2723 A6E3)",
);
/// The code the MAC layer puts in the notification's IOP-specific word.
pub const LOST_CARRIER_CODE: u32 = 0x5300_1ae3;
/// The notification's block flags (the block: `+0 u16 0x000d`, `+2 0x0583`, `+4` flags, `+6`
/// the error type, `+7` the subsystem, `+8 u32` the SLID (0: the system's), `+0x0c u8` the
/// data's length).
pub const ERROR_NOTIFICATION_FLAGS: Declared<u8> = Declared::new(
    0x60,
    "declared — 0x20 AER-formatted data, 0x40 the user is told otherwise; the line's failure reaches the operator as its own message (CPI5936)",
);
pub const ERROR_NOTIFICATION_TYPE: Declared<u8> = Declared::new(
    0x11,
    "declared — the error type of a failure report (0x14 an informational one); the line's failure reaches the operator as CPI5936",
);
pub const ERROR_NOTIFICATION_SUBSYSTEM: Declared<u8> =
    Declared::new(5, "declared — the subsystem the port names in its error reports, always 5; the line's failure reaches the operator as CPI5936");
/// The resource the notification names: the unit address in its AER data (the long form,
/// a full word), which the system looks up in its resource map; the LAN port's RST key, the
/// one the port is attached with ([`LanIoa::with_unit_address`]), else this one.
pub const ERROR_UNIT_ADDRESS: Declared<u32> = Declared::new(
    0xe001_0000,
    "declared — the LAN port's resource-table key (the chassis' lan-port key, 0xE0010000 in the 16-bit form); an address the system does not find charges the entry to the IOP",
);

/// The `0x0583` block and its AER data for a failure with reference code `refcode`, IOP
/// word `code` and additional words `extra`.
pub fn error_notification(unit: u32, refcode: u16, code: u32, extra: &[u32]) -> (Vec<u8>, Vec<u8>) {
    // AER data, long unit-address form (+2 bit 0x08): +4 type, +6 level/model, +8 refcode,
    // +0x0a DSA (the system's), +0x0c unit address, +0x10 device type, level/model, refcode,
    // +0x16 serial, +0x1a IOP-specific word, +0x1e additional data.
    let mut d = vec![0u8; 0x1e];
    d[2] = 0x08;
    d[4..6].copy_from_slice(&0x2723u16.to_be_bytes());
    d[6..8].copy_from_slice(&0x0001u16.to_be_bytes());
    d[8..10].copy_from_slice(&refcode.to_be_bytes());
    d[0x0c..0x10].copy_from_slice(&unit.to_be_bytes());
    d[0x1a..0x1e].copy_from_slice(&code.to_be_bytes());
    for w in extra {
        d.extend_from_slice(&w.to_be_bytes());
    }
    d[0] = d.len() as u8;
    let mut b = vec![0u8; 0x0d];
    b[0..2].copy_from_slice(&0x000du16.to_be_bytes());
    b[2..4].copy_from_slice(&ERROR_NOTIFICATION.to_be_bytes());
    b[4] = ERROR_NOTIFICATION_FLAGS.value();
    b[6] = ERROR_NOTIFICATION_TYPE.value();
    b[7] = ERROR_NOTIFICATION_SUBSYSTEM.value();
    b[0x0c] = d.len() as u8;
    (b, d)
}

/// What the LLC layer ends a station's waiting commands with when the station's SAP
/// closes (closing the SAP closes each station, whose queued commands complete with it).
pub const STATUS_SAP_CLOSED: Declared<u32> = Declared::new(
    0x3300_2aa7,
    "declared — closing a SAP closes each of its stations; their waiting commands complete with 0x33002aa7; the system, failing the line, closes the SAPs with their stations still open and takes what ends on them as part of the failure",
);

/// The commands the LLC layer takes while its MAC is closed.
const TAKEN_WHILE_CLOSED: [u16; 4] = [0x0387, STATISTICS, 0x0700, 0x0701];
/// The commands it refuses with [`REFUSED_NOT_ACTIVE`] then.
const NOT_ACTIVE: [u16; 16] = [
    0x0d00, 0x0d01, 0x0d10, UNIT_DATA_SEND, 0x0d12, 0x0c0a, 0x0c0b, 0x0c0c, 0x0c0d, 0x0c0e, 0x0c0f, 0x0660, 0x0661,
    0x0c20, 0x0c31, 0x0d50,
];

/// Every value the link asserts rather than derives, with its source.
pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("LAN_LOST_CARRIER_LIMIT", format!("{}", LOST_CARRIER_LIMIT.value()), LOST_CARRIER_LIMIT.source),
        ("LAN_MAC_FAILED", format!("{:#010x}", MAC_FAILED.value()), MAC_FAILED.source),
        ("LAN_PORT_FAILED", format!("{:#010x}", PORT_FAILED.value()), PORT_FAILED.source),
        ("LAN_REFUSED_NOT_ACTIVE", format!("{:#010x}", REFUSED_NOT_ACTIVE.value()), REFUSED_NOT_ACTIVE.source),
        ("LAN_REFUSED_OTHER", format!("{:#010x}", REFUSED_OTHER.value()), REFUSED_OTHER.source),
        ("LAN_STATUS_SAP_CLOSED", format!("{:#010x}", STATUS_SAP_CLOSED.value()), STATUS_SAP_CLOSED.source),
        ("LAN_LOST_CARRIER_REF", format!("{:#06x}", LOST_CARRIER_REF.value()), LOST_CARRIER_REF.source),
        ("LAN_ERROR_NOTIFICATION_FLAGS", format!("{:#04x}", ERROR_NOTIFICATION_FLAGS.value()), ERROR_NOTIFICATION_FLAGS.source),
        ("LAN_ERROR_NOTIFICATION_TYPE", format!("{:#04x}", ERROR_NOTIFICATION_TYPE.value()), ERROR_NOTIFICATION_TYPE.source),
        ("LAN_ERROR_NOTIFICATION_SUBSYSTEM", format!("{}", ERROR_NOTIFICATION_SUBSYSTEM.value()), ERROR_NOTIFICATION_SUBSYSTEM.source),
        ("LAN_ERROR_UNIT_ADDRESS", format!("{:#010x}", ERROR_UNIT_ADDRESS.value()), ERROR_UNIT_ADDRESS.source),
    ]
}

/// The link's state and the adapter's, as the port keeps them.
#[derive(Debug, Default)]
pub struct Link {
    /// Why the wire's link is down, as the port last looked; `None` while up.
    pub down: Option<String>,
    /// The step the port saw it go down.
    since: u64,
    /// Transmits in a row that lost carrier.
    pub lost_carrier: u32,
    /// The adapter failed (the chip stopped): nothing is sent or received until it restarts.
    pub mac_failed: bool,
    /// The LLC layer closed its failed MAC (a connection to it closed): the next open of a
    /// connection to the LLC layer restarts it.
    pub mac_closed: bool,
    /// For the report: the link's changes seen, the adapter's failures, the frames lost on a
    /// dead link or a failed adapter, the frames the wire delivered to a failed adapter, and
    /// the commands refused while failed.
    pub downs: u64,
    pub ups: u64,
    pub failures: u64,
    pub frames_lost: u64,
    pub discarded: u64,
    pub refused: u64,
    /// Where the IOP's control connection takes the port's requests to the system.
    pub up: crate::control::UpRequests,
    /// Error notifications sent.
    pub notifications: u64,
    /// The port's resource-table key, which its error notifications name; `None` =
    /// [`ERROR_UNIT_ADDRESS`].
    pub unit_address: Option<u32>,
}

impl Link {
    /// The line is gone (its last connection closed, or the IOP started over): the layers'
    /// state goes with it; the link as seen and the run's counters stay.
    pub fn line_gone(&mut self) {
        self.mac_failed = false;
        self.mac_closed = false;
        self.lost_carrier = 0;
    }

    /// The report's counters.
    pub fn report(&self) -> Vec<(&'static str, u64)> {
        vec![
            ("link_down", u64::from(self.down.is_some())),
            ("link_downs", self.downs),
            ("link_ups", self.ups),
            ("adapter_failures", self.failures),
            ("frames_lost_no_carrier", self.frames_lost),
            ("frames_discarded_failed", self.discarded),
            ("refused_while_failed", self.refused),
            ("error_notifications", self.notifications),
        ]
    }
}

impl LanIoa {
    /// Send the IOPs' requests to the system on the IOP's control connection
    /// (`IopControlIoa::up_requests`); without it the port's error notifications are noted,
    /// not sent.
    pub fn with_control_requests(mut self, up: crate::control::UpRequests) -> LanIoa {
        self.link.up = up;
        self
    }

    /// The port's resource-table key (the chassis' lan-port unit), which its error
    /// notifications name.
    pub fn with_unit_address(mut self, key: u32) -> LanIoa {
        self.link.unit_address = Some(key);
        self
    }

    /// The wire's link state now (a wire that does not say is up).
    fn wire_link(&self) -> Option<String> {
        self.wire.as_ref().and_then(|w| w.link_down())
    }

    /// Look at the link, noting each change.  The adapter does not act on it: it finds a dead
    /// link by its transmits ([`LanIoa::carrier_for`]).
    pub(super) fn watch_link(&mut self, step: u64) {
        let now = self.wire_link();
        if now == self.link.down {
            return;
        }
        match &now {
            Some(why) => {
                self.link.downs += 1;
                self.link.since = step;
                self.notes.push(format!(
                    "{FAILED}step {step} the link is down: {why}; the adapter finds it at its next transmits ({} in a row fail it)",
                    LOST_CARRIER_LIMIT.value()
                ));
            }
            None => {
                self.link.ups += 1;
                let after = step.saturating_sub(self.link.since);
                self.notes.push(format!(
                    "LAN| step {step} the link is up again ({after} steps down){}",
                    if self.link.mac_failed {
                        "; the adapter stays failed until the system restarts the line (reopens its connection to the LLC layer)"
                    } else {
                        ""
                    }
                ));
            }
        }
        self.link.down = now;
    }

    /// Before a frame goes to the wire: whether it may.  A failed adapter sends nothing; a frame
    /// sent while the link is down loses carrier.
    pub(super) fn carrier_for(&mut self, step: u64, what: &str) -> bool {
        if self.link.mac_failed {
            self.frames_dropped += 1;
            self.link.frames_lost += 1;
            self.notes.push(format!("{FAILED}step {step} frame not sent ({what}): the adapter has failed"));
            return false;
        }
        match self.wire_link() {
            Some(why) => {
                self.lose_carrier(step, what, &why);
                false
            }
            None => true,
        }
    }

    /// The wire refused a frame: if it says now that its link is down, the transmit lost
    /// carrier (true); otherwise the refusal is the wire's own.
    pub(super) fn lost_on_send(&mut self, step: u64, what: &str) -> bool {
        match self.wire_link() {
            Some(why) => {
                self.lose_carrier(step, what, &why);
                true
            }
            None => false,
        }
    }

    /// A good transmit: the lost-carrier count starts over.
    pub(super) fn carrier_seen(&mut self) {
        self.link.lost_carrier = 0;
    }

    fn lose_carrier(&mut self, step: u64, what: &str, why: &str) {
        self.frames_dropped += 1;
        self.link.frames_lost += 1;
        self.link.lost_carrier += 1;
        let n = self.link.lost_carrier;
        self.notes.push(format!(
            "{FAILED}step {step} frame lost ({what}): no carrier, the link is down ({why}) -- {n} of {} in a row",
            LOST_CARRIER_LIMIT.value()
        ));
        if n >= LOST_CARRIER_LIMIT.value() {
            self.notify_lost_carrier(step);
            self.fail_adapter(step, step, &format!("{n} transmits in a row lost carrier"));
        }
    }

    /// The MAC layer's error notification for the lost-carrier failure, before the adapter
    /// fails: `0x0583` on the IOP's control connection (data `{0xff10, the
    /// retry count}` after the code), which the system logs against the port.
    fn notify_lost_carrier(&mut self, step: u64) {
        let unit = self.link.unit_address.unwrap_or(ERROR_UNIT_ADDRESS.value());
        let (block, data) = error_notification(unit, LOST_CARRIER_REF.value(), LOST_CARRIER_CODE, &[0xff10, 0]);
        self.link.notifications += 1;
        self.notes.push(format!(
            "LAN| step {step} error notification {ERROR_NOTIFICATION:#06x} (reference code {:04X}, {LOST_CARRIER_CODE:#010x}) to the IOP's control connection",
            LOST_CARRIER_REF.value()
        ));
        self.link.up.borrow_mut().push(crate::control::UpRequest {
            block,
            data,
            why: format!("the adapter failed: transmits lost carrier (SRC 2723 {:04X})", LOST_CARRIER_REF.value()),
        });
    }

    /// The adapter fails: it stops, and every connection to the MAC layer
    /// is told so, at `due`.
    fn fail_adapter(&mut self, step: u64, due: u64, why: &str) {
        self.link.mac_failed = true;
        self.link.failures += 1;
        self.link.lost_carrier = 0;
        // The chip is stopped: no look at the wire is due until the line restarts.
        self.next_look = None;
        self.active = 0;
        self.deep = false;
        let conns = self.conns_of(LAYER_MAC);
        self.notes.push(format!(
            "{FAILED}step {step} the adapter failed ({why}): {:#010x} to the MAC layer's connections {conns:?}; the port sends and receives nothing until the system restarts the line",
            MAC_FAILED.value()
        ));
        for conn in conns {
            self.owe_status(conn, due, STATUS_BLOCK_LEN.value(), PORT_STATUS_TYPE.value(), MAC_FAILED.value(), "the adapter failed");
        }
    }

    /// The port's connections to `layer`, function and data, in order.
    fn conns_of(&self, layer: u8) -> Vec<u32> {
        let mut c: Vec<u32> = self
            .conns
            .iter()
            .filter(|(_, r)| matches!(r, Role::Function(l) | Role::Data(l) if *l == layer))
            .map(|(c, _)| *c)
            .collect();
        c.sort_unstable();
        c
    }

    /// A connection opened to one of the port's layers: the LLC layer's bring-up, where the
    /// link decides it.  True when this has owed the statuses the open takes; false leaves the
    /// open to the port's first-vary-on answer.
    pub(super) fn bring_up(&mut self, conn: u32, role: Role, step: u64) -> bool {
        let down = self.wire_link();
        match role {
            // Its bring-up runs on the data connection's open.
            Role::Function(LAYER_LLC) => down.is_some(),
            Role::Data(LAYER_LLC) => {
                let due = step + PORT_UP_DELAY.value();
                if let Some(why) = down {
                    // The test frame finds no carrier: the MAC fails, the port reports it.
                    self.link.mac_closed = true;
                    self.notify_lost_carrier(step);
                    self.fail_adapter(step, due, &format!("its bring-up's test frame lost carrier: {why}"));
                    let conns = self.conns_of(LAYER_LLC);
                    self.notes.push(format!(
                        "{FAILED}step {step} the port's bring-up failed on connection {conn}: {:#010x} to the LLC layer's connections {conns:?}",
                        PORT_FAILED.value()
                    ));
                    for c in conns {
                        self.owe_status(c, due, LLC_STATUS_BLOCK_LEN.value(), PORT_STATUS_TYPE.value(), PORT_FAILED.value(), "the port's bring-up failed");
                    }
                    return true;
                }
                if !self.link.mac_closed {
                    return false;
                }
                // The system restarts the line: the MAC runs again, and the LLC layer tells
                // every connection it has.
                self.link.mac_closed = false;
                self.link.mac_failed = false;
                self.link.lost_carrier = 0;
                let conns = self.conns_of(LAYER_LLC);
                self.notes.push(format!(
                    "LAN| step {step} the port restarts on connection {conn}: the adapter is up again, {:#010x} to the LLC layer's connections {conns:?}",
                    PORT_STATUS_OPERATIONAL.value()
                ));
                for c in conns {
                    self.owe_status(c, due, LLC_STATUS_BLOCK_LEN.value(), PORT_STATUS_TYPE.value(), PORT_STATUS_OPERATIONAL.value(), "the port is operational again");
                }
                true
            }
            _ => false,
        }
    }

    /// A connection closed (`role` what it was).  One to the LLC layer closing while the MAC
    /// has failed closes the MAC; the last connection to the port closing ends both layers'
    /// state (the line varies off: its activations end).
    pub(super) fn link_connection_closed(&mut self, role: Option<Role>) {
        if self.conns.is_empty() {
            self.link.line_gone();
            return;
        }
        if self.link.mac_failed && !self.link.mac_closed && matches!(role, Some(Role::Function(LAYER_LLC) | Role::Data(LAYER_LLC))) {
            self.link.mac_closed = true;
            self.notes.push("LAN| the LLC layer closed its failed MAC: its next data connection restarts it".to_string());
        }
    }

    /// The line's SAPs or its connections go while the adapter has failed and the LLC layer
    /// stays activated -- the system restarting the line: the LLC layer keeps its IP
    /// parameters (the IP assist on, the system's interfaces), and the port forgets only what
    /// the dead link made stale (its ARP cache, what waited on it) and the connection the
    /// assist ran on.  True when so.  After the restart the system opens its SAPs and sends
    /// datagrams (0x0720) without setting the parameters again.
    pub(super) fn ip_kept_for_restart(&mut self, at: &str) -> bool {
        if !self.link.mac_failed || self.conns.is_empty() {
            return false;
        }
        let held: usize = self.ip.arp_pending.iter().map(|p| p.held.len()).sum();
        if self.ip.assist || !self.ip.arp.is_empty() || held > 0 {
            self.frames_dropped += held as u64;
            self.notes.push(format!(
                "LAN| {at} the line restarts: the IP assist keeps its {} interface(s); {} ARP entries forgotten, {held} held datagrams dropped",
                self.ip.interfaces.len(),
                self.ip.arp.len()
            ));
        }
        self.ip.arp.clear();
        self.ip.arp_pending.clear();
        self.ip.ip_conn = None;
        true
    }

    /// A command while the adapter has failed, as the IOPs answer it: `Some` when they
    /// refuse it, `None` to answer it as always.
    pub(super) fn link_gate(&mut self, cmd: &Command<'_>) -> Option<Outcome> {
        if !self.link.mac_failed {
            return None;
        }
        let role = self.conns.get(&cmd.conn).copied();
        let llc = matches!(role, Some(Role::Function(LAYER_LLC) | Role::Data(LAYER_LLC)));
        let (status, what) = if self.link.mac_closed && llc {
            if TAKEN_WHILE_CLOSED.contains(&cmd.code) {
                return None;
            }
            if NOT_ACTIVE.contains(&cmd.code) {
                (REFUSED_NOT_ACTIVE.value(), "the LLC layer's MAC is closed")
            } else {
                (REFUSED_OTHER.value(), "the LLC layer's MAC is closed")
            }
        } else {
            match (role, cmd.code) {
                (Some(Role::Data(LAYER_LLC)), UNIT_DATA_SEND | IP_SEND) => (MAC_FAILED.value(), "the adapter has failed"),
                // A link station's commands are taken as always (nothing of the MAC's is
                // checked for them): its frames go to the failed MAC and are lost, their builders
                // not looking at the transmit's status, and its
                // timers stand still ([`LanIoa::stations_frozen`]) -- a send waits for an
                // acknowledgement that does not come until the system closes the station.
                (Some(Role::Data(LAYER_MAC) | Role::Function(LAYER_MAC)), STATISTICS) => {
                    (MAC_FAILED.value(), "the adapter has failed")
                }
                _ => return None,
            }
        };
        self.link.refused += 1;
        self.notes.push(format!(
            "{FAILED}step {} command {:#06x} on connection {} refused {status:#010x}: {what}",
            cmd.step, cmd.code, cmd.conn
        ));
        // The response block names the command with 0xc000 set; a send's counts the frames it
        // sent (none).
        Some(Outcome::CompleteWith { status, reply: Reply::Blob(response_blob(cmd.code, [0, 0, 0])) })
    }

    /// Whether the link stations' timers stand still: while the MAC has failed.  A failed
    /// adapter stops the link stations' timers: no station's T1, T2, Ti or XID retry
    /// runs out: none polls or retries, none goes down (no `0x4d01`), and what waits
    /// on one waits until the system closes it.  The system, told by the MAC's `0x4d1a`, fails
    /// the line and closes its connections, and the stations with them.
    pub(super) fn stations_frozen(&self) -> bool {
        self.link.mac_failed
    }

    /// A SAP closed: its stations close with it, and what waits on them ends with
    /// [`STATUS_SAP_CLOSED`].  On a failed adapter this is how a station
    /// send that never went ends when the system fails the line (it closes the SAPs first).
    pub(super) fn sap_closed_stations(&mut self, sap: u8, step: u64) {
        let gone = self.stations.close_on_sap(sap, STATUS_SAP_CLOSED.value());
        if !gone.is_empty() {
            self.notes.push(format!(
                "LAN| step {step} SAP {sap:02x} closed with its stations {gone:#010x?}: what waited on them ends {:#010x}",
                STATUS_SAP_CLOSED.value()
            ));
        }
    }

    /// What the wire delivers while the adapter has failed: the chip is stopped, it takes none.
    pub(super) fn discard_while_failed(&mut self, step: u64) {
        let mut n = 0u64;
        while n < super::WIRE_QUEUE_MAX.value() as u64 && self.wire.as_mut().and_then(|w| w.recv()).is_some() {
            n += 1;
        }
        if n > 0 {
            self.link.discarded += n;
            self.notes.push(format!("{FAILED}step {step} {n} frames from the wire discarded: the adapter has failed"));
        }
    }
}


// -- the state file (`solstice_formats::state`)
impl Link {
    /// The link's state; the requests up are the control connection's, saved there.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.down);
        w.u64(self.since);
        w.u32(self.lost_carrier);
        w.bool(self.mac_failed);
        w.bool(self.mac_closed);
        for v in [self.downs, self.ups, self.failures, self.frames_lost, self.discarded, self.refused, self.notifications] {
            w.u64(v);
        }
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.down = r.get()?;
        self.since = r.u64()?;
        self.lost_carrier = r.u32()?;
        self.mac_failed = r.bool()?;
        self.mac_closed = r.bool()?;
        let (a, b, c, d, e, f, g): (u64, u64, u64, u64, u64, u64, u64) = (r.u64()?, r.u64()?, r.u64()?, r.u64()?, r.u64()?, r.u64()?, r.u64()?);
        (self.downs, self.ups, self.failures, self.frames_lost, self.discarded, self.refused, self.notifications) = (a, b, c, d, e, f, g);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Activation, ActivationLog};
    use crate::lan::{
        status_block, up_block, Sap, SapStats, FUNCTION_PAIR, MAC_STATUS_OPERATIONAL, PROTOCOL_ETHERNET, SAP_TYPE_USER,
        STATUS_PORT_CLEAN, UNIT_DATA_ENTRY_LEN,
    };
    use crate::testing::fake_command;
    use solstice_bus::ioa::{InboundRecord, Ioa};
    use solstice_bus::ipcf::ServiceSelector;
    use solstice_devices::FakePort;

    const MAC_ID: u32 = 7;
    const LLC_ID: u32 = 8;
    const MAC_FN: u32 = 1;
    const LLC_FN: u32 = 2;
    const LLC_DATA: u32 = 3;
    const MAC_DATA: u32 = 4;
    const LLC_PAIR: ServiceSelector = ServiceSelector::new(0x20, 0x20);
    const MAC_PAIR: ServiceSelector = ServiceSelector::new(0x03, 0x03);

    /// A port whose MAC (activation 7) and LLC (8) layers are activated, on a test wire.
    fn port() -> (LanIoa, FakePort) {
        let log = ActivationLog::default();
        for (id, layer) in [(MAC_ID, LAYER_MAC), (LLC_ID, LAYER_LLC)] {
            log.borrow_mut().push(Activation { id, ended: false, protocol: PROTOCOL_ETHERNET, layer, conn: None, name: Vec::new(), held: None });
        }
        let wire = FakePort::new();
        (LanIoa::new(log).with_wire(Box::new(wire.clone())), wire)
    }

    /// The line up as the system varies it on: both function connections, the LLC's data
    /// connection, the MAC's; their statuses taken; the Ethernet-II type user open.  The step
    /// after.
    fn line_up(lan: &mut LanIoa) -> u64 {
        lan.connection_opened(MAC_FN, FUNCTION_PAIR, MAC_ID, 100);
        lan.connection_opened(LLC_FN, FUNCTION_PAIR, LLC_ID, 100);
        lan.connection_opened(LLC_DATA, LLC_PAIR, LLC_ID, 100);
        lan.connection_opened(MAC_DATA, MAC_PAIR, MAC_ID, 200);
        let step = 300 + PORT_UP_DELAY.value();
        assert_eq!(lan.tick(step).len(), 4, "each connection's operational status");
        lan.saps.push(Sap { sap: SAP_TYPE_USER, kind: 1, flags: 0x0320, correlator: 5, conn: LLC_DATA, stats: SapStats::default() });
        step
    }

    /// `(connection, code)` of each `0x4d1a` among `out`, checking its block is its layer's.
    fn statuses(out: &[InboundRecord]) -> Vec<(u32, u32)> {
        out.iter()
            .map(|r| {
                let b = up_block(r);
                assert_eq!(&b[2..4], &[0x4d, 0x1a], "a status");
                let code = u32::from_be_bytes([b[0x0c], b[0x0d], b[0x0e], b[0x0f]]);
                let len = if matches!(r.conn, MAC_FN | MAC_DATA) { STATUS_BLOCK_LEN.value() } else { LLC_STATUS_BLOCK_LEN.value() };
                assert_eq!(b, &status_block(len, PORT_STATUS_TYPE.value(), code)[..], "the layer's block");
                (r.conn, code)
            })
            .collect()
    }

    /// One Ethernet-II unit-data send of a 30-byte ARP-typed frame to broadcast, through the
    /// link's gate as a command is.
    fn send(lan: &mut LanIoa, step: u64) -> Outcome {
        let mut e = vec![0u8; UNIT_DATA_ENTRY_LEN];
        e[0..2].copy_from_slice(&(UNIT_DATA_ENTRY_LEN as u16).to_be_bytes());
        e[2..4].copy_from_slice(&UNIT_DATA_SEND.to_be_bytes());
        e[4..6].copy_from_slice(&30u16.to_be_bytes());
        e[8..12].copy_from_slice(&0xE2C1_D700u32.to_be_bytes());
        e[0x0c..0x12].copy_from_slice(&[0xff; 6]);
        let mut data = vec![0x08, 0x06];
        data.extend_from_slice(&[0x11; 28]);
        let mut cmd = fake_command(UNIT_DATA_SEND, &e, &data, LLC_PAIR);
        cmd.conn = LLC_DATA;
        cmd.step = step;
        match lan.link_gate(&cmd) {
            Some(refused) => refused,
            None => lan.send_unit_data(&cmd),
        }
    }

    fn gate(lan: &mut LanIoa, conn: u32, code: u16) -> Option<Outcome> {
        let mut cmd = fake_command(code, &[], &[], LLC_PAIR);
        cmd.conn = conn;
        lan.link_gate(&cmd)
    }

    fn refused(status: u32, code: u16) -> Option<Outcome> {
        Some(Outcome::CompleteWith { status, reply: Reply::Blob(response_blob(code, [0, 0, 0])) })
    }

    /// The link down and the adapter failed by as many sends as it takes.
    fn fail(lan: &mut LanIoa, wire: &FakePort, step: u64) {
        wire.link(Some("cable pulled"));
        for _ in 0..LOST_CARRIER_LIMIT.value() {
            send(lan, step);
        }
        assert!(lan.link.mac_failed);
    }

    #[test]
    fn a_dead_link_fails_the_adapter_at_the_fifth_transmit_in_a_row_and_the_mac_connections_are_told() {
        let (mut lan, wire) = port();
        let step = line_up(&mut lan) + 10;
        wire.link(Some("cable pulled"));
        assert!(lan.tick(step).is_empty(), "the adapter does not see the link go: nothing is reported");
        assert_eq!(lan.link.down.as_deref(), Some("cable pulled"));
        for n in 1..LOST_CARRIER_LIMIT.value() {
            assert_eq!(send(&mut lan, step), Outcome::Complete { status: STATUS_PORT_CLEAN.value() }, "a send completes");
            assert_eq!(lan.link.lost_carrier, n);
        }
        assert!(wire.sent.borrow().is_empty(), "nothing reached the wire");
        // Carrier on one transmit starts the count over.
        wire.link(None);
        send(&mut lan, step);
        assert_eq!((wire.sent.borrow().len(), lan.link.lost_carrier), (1, 0));
        fail(&mut lan, &wire, step);
        {
            // The MAC layer's error notification goes to the IOP's control connection first.
            let up = lan.link.up.borrow();
            assert_eq!(up.len(), 1);
            assert_eq!(up[0].block, [0x00, 0x0d, 0x05, 0x83, 0x60, 0, 0x11, 0x05, 0, 0, 0, 0, 0x26]);
            let d = &up[0].data;
            assert_eq!(d.len(), 0x26);
            // the unit address at +0x0c: the port's key, 0xE0010000 when none is attached with it
            assert_eq!(&d[..0x10], &[0x26, 0, 0x08, 0, 0x27, 0x23, 0, 1, 0xa6, 0xe3, 0, 0, 0xe0, 0x01, 0, 0]);
            assert_eq!(&d[0x1a..], &[0x53, 0x00, 0x1a, 0xe3, 0, 0, 0xff, 0x10, 0, 0, 0, 0]);
        }
        // a port attached with its key names that key (the 32-bit form's 0xE0000000)
        let (_, d) = error_notification(0xE000_0000, LOST_CARRIER_REF.value(), LOST_CARRIER_CODE, &[0xff10, 0]);
        assert_eq!(&d[0x0c..0x10], &[0xe0, 0, 0, 0]);
        assert_eq!(LanIoa::new(ActivationLog::default()).with_unit_address(0xE000_0000).link.unit_address, Some(0xE000_0000));
        let out = lan.tick(step + 1);
        assert_eq!(
            statuses(&out),
            [(MAC_FN, MAC_FAILED.value()), (MAC_DATA, MAC_FAILED.value())],
            "the MAC layer's connections only"
        );
        // Every send is refused now, with the response block naming it; the LLC layer's other
        // commands are answered as always.
        assert_eq!(Some(send(&mut lan, step)), refused(MAC_FAILED.value(), UNIT_DATA_SEND));
        assert_eq!(gate(&mut lan, LLC_DATA, IP_SEND), refused(MAC_FAILED.value(), IP_SEND));
        assert_eq!(gate(&mut lan, MAC_FN, STATISTICS), refused(MAC_FAILED.value(), STATISTICS));
        // A link station's commands are taken, its sends too (0x0d10, 0x0d12).
        let (send_i, send_piu) = (crate::lan::stations::SEND, crate::lan::stations::SEND_SEGMENTED);
        assert_eq!(gate(&mut lan, LLC_DATA, send_i), None);
        assert_eq!(gate(&mut lan, LLC_DATA, send_piu), None);
        assert_eq!(gate(&mut lan, LLC_DATA, 0x0d01), None);
        assert_eq!(gate(&mut lan, LLC_DATA, 0x0700), None);
        assert_eq!(gate(&mut lan, LLC_DATA, 0x0c0e), None, "the system closes the SAPs");
        assert_eq!((lan.link.failures, lan.link.refused), (1, 3));
        assert!(lan.notes.lines().any(|l| l.starts_with(FAILED) && l.contains("the adapter failed")));
    }

    #[test]
    fn a_failed_adapter_takes_nothing_from_the_wire_and_stays_failed_when_the_link_returns() {
        let (mut lan, wire) = port();
        let step = line_up(&mut lan);
        fail(&mut lan, &wire, step);
        lan.tick(step + 1);
        wire.link(None);
        let mut frame = vec![0xff; 6];
        frame.extend_from_slice(&[2, 0, 0, 0, 0, 1, 0x08, 0x06]);
        frame.resize(60, 0);
        wire.deliver(frame);
        assert!(lan.tick(step + 2).is_empty(), "no status, no frame");
        assert_eq!((lan.link.discarded, lan.frames_discarded, lan.link.ups), (1, 0, 1));
        assert!(lan.link.mac_failed, "nothing in the adapter notices the link come back");
        assert_eq!(Some(send(&mut lan, step + 3)), refused(MAC_FAILED.value(), UNIT_DATA_SEND));
    }

    #[test]
    fn the_system_restarts_the_line_by_reopening_its_data_connection_and_it_comes_up_once_the_link_has() {
        let (mut lan, wire) = port();
        let step = line_up(&mut lan);
        fail(&mut lan, &wire, step);
        lan.tick(step + 1);
        // The system's line recovery closes the data connections; the LLC layer closes its
        // failed MAC and refuses what needs it.
        lan.connection_closed(LLC_DATA);
        lan.connection_closed(MAC_DATA);
        assert!(lan.link.mac_closed);
        assert_eq!(gate(&mut lan, LLC_FN, STATISTICS), None, "taken while closed");
        assert_eq!(gate(&mut lan, LLC_FN, UNIT_DATA_SEND), refused(REFUSED_NOT_ACTIVE.value(), UNIT_DATA_SEND));
        assert_eq!(gate(&mut lan, LLC_FN, 0x0c0d), refused(REFUSED_NOT_ACTIVE.value(), 0x0c0d));
        assert_eq!(gate(&mut lan, LLC_FN, 0x0730), refused(REFUSED_OTHER.value(), 0x0730));
        // Reopened with the link still down: the bring-up fails again.
        lan.connection_opened(5, LLC_PAIR, LLC_ID, step + 10);
        let out = lan.tick(step + 10 + PORT_UP_DELAY.value());
        assert_eq!(
            statuses(&out),
            [(MAC_FN, MAC_FAILED.value()), (LLC_FN, PORT_FAILED.value()), (5, PORT_FAILED.value())],
            "the MAC layer's failure, and the LLC layer's in place of operational"
        );
        assert!(lan.link.mac_failed && lan.link.mac_closed);
        lan.connection_closed(5);
        // Reopened with the link back: the port is operational on every LLC connection, and
        // the MAC's data connection opens to its operational status, as at the first vary-on.
        wire.link(None);
        let at = step + 20 + PORT_UP_DELAY.value();
        lan.tick(at);
        lan.connection_opened(6, LLC_PAIR, LLC_ID, at);
        let out = lan.tick(at + PORT_UP_DELAY.value());
        assert_eq!(statuses(&out), [(LLC_FN, PORT_STATUS_OPERATIONAL.value()), (6, PORT_STATUS_OPERATIONAL.value())]);
        assert!(!lan.link.mac_failed && !lan.link.mac_closed);
        lan.connection_opened(MAC_DATA, MAC_PAIR, MAC_ID, at + PORT_UP_DELAY.value());
        let out = lan.tick(at + 2 * PORT_UP_DELAY.value());
        assert_eq!(statuses(&out), [(MAC_DATA, MAC_STATUS_OPERATIONAL.value())]);
        lan.saps.push(Sap { sap: SAP_TYPE_USER, kind: 1, flags: 0x0320, correlator: 5, conn: 6, stats: SapStats::default() });
        assert_eq!(send(&mut lan, at + 2 * PORT_UP_DELAY.value()), Outcome::Complete { status: STATUS_PORT_CLEAN.value() });
        assert_eq!(wire.sent.borrow().len(), 1, "and frames go again");
    }

    #[test]
    fn the_ip_assist_keeps_its_interfaces_through_a_restart_and_forgets_them_when_the_line_varies_off() {
        let (mut lan, wire) = port();
        let step = line_up(&mut lan);
        lan.ip.assist = true;
        lan.ip.interfaces = vec![crate::lan::Interface { addr: [10, 87, 0, 2], mask: [255, 255, 255, 0] }];
        lan.ip.ip_conn = Some(LLC_DATA);
        fail(&mut lan, &wire, step);
        lan.saps.clear();
        lan.connection_closed(LLC_DATA);
        lan.connection_closed(MAC_DATA);
        assert!(lan.ip.assist_running(), "kept for the restart");
        assert_eq!(lan.ip.ip_conn, None);
        wire.link(None);
        lan.connection_opened(5, LLC_PAIR, LLC_ID, step);
        assert!(lan.ip.assist_running() && !lan.link.mac_failed);
        for c in [5, LLC_FN, MAC_FN] {
            lan.connection_closed(c);
        }
        assert!(!lan.ip.assist_running(), "the line varied off");
    }

    #[test]
    fn a_line_varied_on_without_a_link_reports_its_bring_up_failed() {
        let (mut lan, wire) = port();
        wire.link(Some("no carrier"));
        lan.connection_opened(MAC_FN, FUNCTION_PAIR, MAC_ID, 100);
        lan.connection_opened(LLC_FN, FUNCTION_PAIR, LLC_ID, 100);
        lan.connection_opened(LLC_DATA, LLC_PAIR, LLC_ID, 100);
        let out = lan.tick(100 + PORT_UP_DELAY.value());
        assert_eq!(
            statuses(&out),
            [
                (MAC_FN, MAC_STATUS_OPERATIONAL.value()),
                (MAC_FN, MAC_FAILED.value()),
                (LLC_FN, PORT_FAILED.value()),
                (LLC_DATA, PORT_FAILED.value()),
            ],
            "the MAC opens operational and fails at the bring-up's test frame; the LLC layer reports its failure"
        );
        assert!(lan.link.mac_failed && lan.link.mac_closed);
    }

    #[test]
    fn varying_the_line_off_forgets_the_failure_and_the_counters_run_on() {
        let (mut lan, wire) = port();
        let step = line_up(&mut lan);
        fail(&mut lan, &wire, step);
        for c in [LLC_DATA, MAC_DATA, LLC_FN, MAC_FN] {
            lan.connection_closed(c);
        }
        assert!(!lan.link.mac_failed && !lan.link.mac_closed && lan.link.lost_carrier == 0);
        assert_eq!(lan.link.failures, 1);
        assert!(lan.report().contains(&("adapter_failures", 1)));
    }

    #[test]
    fn a_failed_adapter_names_no_look_at_the_wire_and_the_restart_looks_again() {
        use crate::lan::tests::type_user_frame;
        use crate::lan::wire::WIRE_POLL;
        let (mut lan, wire) = port();
        let step = line_up(&mut lan) + 1;
        // Frames flow: the look that takes one makes the port active, with a deadline soon.
        wire.deliver(type_user_frame());
        assert_eq!(lan.tick(step).len(), 1);
        assert!(lan.next_deadline().is_some());
        fail(&mut lan, &wire, step + 1);
        // Ticked past every look it had planned: the chip is stopped, so it names no step to
        // be ticked at and keeps the bus idle until the system restarts the line.
        for n in 1..=3 {
            let at = step + n * 10 * WIRE_POLL.value();
            lan.tick(at);
            assert_eq!((lan.next_deadline(), lan.next_poll()), (None, None), "tick {n}: nothing due, nothing to poll");
        }
        // The system's recovery: the data connections close and reopen with the link back.
        lan.saps.clear();
        lan.connection_closed(LLC_DATA);
        lan.connection_closed(MAC_DATA);
        wire.link(None);
        let at = step + 40 * WIRE_POLL.value();
        lan.connection_opened(5, LLC_PAIR, LLC_ID, at);
        lan.tick(at + PORT_UP_DELAY.value());
        assert!(!lan.link.mac_failed);
        lan.saps.push(Sap { sap: SAP_TYPE_USER, kind: 1, flags: 0x0320, correlator: 5, conn: 5, stats: SapStats::default() });
        assert_eq!(lan.next_poll(), Some(0), "a line up again is looked at at the next tick");
        wire.deliver(type_user_frame());
        assert_eq!(lan.tick(at + 2 * PORT_UP_DELAY.value()).len(), 1, "and frames come in again");
    }

    #[test]
    fn through_the_bus_a_refused_send_completes_with_the_adapters_status_and_its_response_block() {
        use crate::control::{code, IopControlIoa};
        use crate::declarations::{Resource, Topology};
        use crate::testing::{block12, Bench, Shared};
        use solstice_bus::ring::{OFF_REPLY_BLOB, OFF_REPLY_GATE, REPLY_GATE_VAL};
        let control = IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_FFFF, "6756", "", "")]));
        let lan = LanIoa::new(control.activations()).with_wire(Box::new(FakePort::new()));
        let (control, _) = Shared::new(control);
        let (lan, port) = Shared::new(lan);
        let mut b = Bench::new(Box::new(control));
        b.bus.units[0].ioas.insert(0, Box::new(lan));
        b.bus.units[0].ioas.push(Box::new(solstice_bus::ioa::LastResortIoa));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        let mut data = vec![0u8; 0x14];
        data[0x0c] = PROTOCOL_ETHERNET;
        data[0x0d] = LAYER_LLC;
        b.ring(c, &block12(code::ACTIVATE, 0, 0), &data, &[]).completed();
        let llc = b.open_to(LLC_PAIR, crate::control::FIRST_ACTIVATION_ID, 0x0001_c00a);
        port.borrow_mut().link.mac_failed = true;
        let mut e = vec![0u8; UNIT_DATA_ENTRY_LEN];
        e[0..2].copy_from_slice(&(UNIT_DATA_ENTRY_LEN as u16).to_be_bytes());
        e[2..4].copy_from_slice(&UNIT_DATA_SEND.to_be_bytes());
        let a = b.ring(llc, &e, &[0x08, 0x06], &[]);
        assert_eq!(a.completed(), MAC_FAILED.value());
        let rec = a.record.unwrap();
        assert_eq!(rec[OFF_REPLY_GATE], REPLY_GATE_VAL, "the reply blob's gate");
        assert_eq!(&rec[OFF_REPLY_BLOB..OFF_REPLY_BLOB + 8], &[0, 0, 0, 0, 0, 0, 0xcd, 0x11]);
        assert_eq!(port.borrow().link.refused, 1);
    }

    #[test]
    fn a_connected_station_over_a_dead_link_stands_still_once_the_adapter_fails() {
        use crate::control::{code, IopControlIoa, FIRST_ACTIVATION_ID};
        use crate::declarations::{Resource, Topology};
        use crate::lan::stations::{CONNECT, OPEN_STATION, SEND, SEND_ENTRY_LEN, STATION_DOWN};
        use crate::lan::{llc2, OPEN_SAPS};
        use crate::testing::{block12, Bench, Shared, IN};
        use solstice_bus::sink::Event;
        const PEER: [u8; 6] = [0x02, 0x00, 0x35, 0x27, 0x23, 0x0b];
        let control = IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_FFFF, "6756", "", "")]));
        let wire = FakePort::new();
        let lan = LanIoa::new(control.activations()).with_wire(Box::new(wire.clone()));
        let (control, _) = Shared::new(control);
        let (lan, port) = Shared::new(lan);
        let mut b = Bench::new(Box::new(control));
        b.bus.units[0].ioas.insert(0, Box::new(lan));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        for layer in [LAYER_MAC, LAYER_LLC] {
            let mut d = vec![0u8; 0x14];
            d[0x0c] = PROTOCOL_ETHERNET;
            d[0x0d] = layer;
            b.ring(c, &block12(code::ACTIVATE, 0, 0), &d, &[]).completed();
        }
        let llc = b.open_to(LLC_PAIR, FIRST_ACTIVATION_ID + 1, 0x0001_c00a);
        // SAP 04 for LLC type 2, a station on it to the peer, connected.
        let mut blk = vec![0u8; 0x28];
        blk[0..2].copy_from_slice(&0x28u16.to_be_bytes());
        blk[2..4].copy_from_slice(&OPEN_SAPS.to_be_bytes());
        blk[4..6].copy_from_slice(&0x14u16.to_be_bytes());
        blk[6..8].copy_from_slice(&1u16.to_be_bytes());
        let mut e = vec![0u8; 0x14];
        e[..8].copy_from_slice(&[0x04, 0x03, 0x01, 0x40, 0, 0, 0, 1]);
        b.ring(llc, &blk, &e, &[(IN[0].0, 0x12c)]).completed();
        let mut p = vec![0u8; 0x40];
        p[llc2::param_off::REMOTE_MAC..llc2::param_off::REMOTE_MAC + 6].copy_from_slice(&PEER);
        p[llc2::param_off::REMOTE_SAP] = 0x04;
        for (o, v) in [(0x18, 100u8), (0x19, 10), (0x1a, 1), (0x1b, 10), (0x1c, 1), (0x1d, 2), (0x1f, 1), (0x20, 70), (0x21, 10)] {
            p[o] = v;
        }
        let mut blk = vec![0u8; 0x10];
        blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
        blk[2..4].copy_from_slice(&OPEN_STATION.to_be_bytes());
        blk[4..6].copy_from_slice(&0x40u16.to_be_bytes());
        blk[6..8].copy_from_slice(&4u16.to_be_bytes());
        blk[8..12].copy_from_slice(&0xe2c1_d704u32.to_be_bytes());
        blk[12..16].copy_from_slice(&0x7777u32.to_be_bytes());
        b.ring(llc, &blk, &p, &[]).completed();
        let ls = port.borrow().stations.list[0].handle;
        let cmd12 = |code: u16| {
            let mut blk = vec![0u8; 0x0c];
            blk[0..2].copy_from_slice(&0x0cu16.to_be_bytes());
            blk[2..4].copy_from_slice(&code.to_be_bytes());
            blk[8..12].copy_from_slice(&ls.to_be_bytes());
            blk
        };
        let a = b.ring(llc, &cmd12(CONNECT), &[], &[]);
        assert!(a.status.is_none() && a.halt.is_none());
        let mut ua = crate::lan::DEFAULT_MAC.value().to_vec();
        ua.extend_from_slice(&PEER);
        ua.extend_from_slice(&[0, 3, 0x04, 0x05, 0x73]);
        wire.deliver(ua);
        let later = |b: &mut Bench| {
            b.sink.drain();
            b.step += llc2::TIMER_TICK.value();
            let at = b.step;
            b.settle(at);
            std::mem::replace(&mut b.sink, solstice_bus::sink::Outbox::new())
        };
        later(&mut b);
        assert_eq!(port.borrow().stations.list[0].state, llc2::State::Connected);
        // The cable goes; the system sends an I-field: taken, held for its acknowledgement.
        wire.link(Some("cable pulled"));
        let mut blk = vec![0u8; SEND_ENTRY_LEN];
        blk[0..2].copy_from_slice(&(SEND_ENTRY_LEN as u16).to_be_bytes());
        blk[2..4].copy_from_slice(&SEND.to_be_bytes());
        blk[4..6].copy_from_slice(&4u16.to_be_bytes());
        blk[8..12].copy_from_slice(&ls.to_be_bytes());
        let a = b.ring(llc, &blk, b"PIU1", &[]);
        assert!(a.status.is_none() && a.halt.is_none(), "held: {:?} {:?}", a.status, a.halt);
        // The I-frame and the station's polls lose carrier; the fifth fails the adapter, and
        // from then on nothing of the station's runs: no 0x4d01, the send still waits.
        let mut downs = 0;
        for _ in 0..400 {
            let sink = later(&mut b);
            downs += sink
                .events
                .iter()
                .filter(|e| matches!(e, Event::Posted { kind: "inbound", record, .. } if record.windows(2).any(|w| w == STATION_DOWN.value().to_be_bytes())))
                .count();
            assert!(!sink.events.iter().any(|e| matches!(e, Event::Posted { kind: "command", .. })), "nothing completes");
        }
        let p = port.borrow();
        assert!(p.link.mac_failed, "the adapter failed");
        assert_eq!(p.link.frames_lost, u64::from(LOST_CARRIER_LIMIT.value()), "no frame after the fifth");
        assert_eq!(downs, 0, "no station went down");
        assert_eq!(p.stations.list[0].state, llc2::State::Connected);
        assert_eq!(p.stations.held(), 1, "the send waits");
        assert!(wire.sent.borrow().iter().all(|f| f.len() < 17 || f[14..17] != [0x04, 0x04, 0x00]), "no I-frame reached the wire");
        drop(p);
        // The system fails the line: it closes the SAPs, the station with SAP 04, and the send
        // ends with the SAP-closed status.
        let mut blk = vec![0u8; crate::lan::CLOSE_SAPS_BLOCK_LEN];
        blk[0..2].copy_from_slice(&(crate::lan::CLOSE_SAPS_BLOCK_LEN as u16).to_be_bytes());
        blk[2..4].copy_from_slice(&crate::lan::CLOSE_SAPS.to_be_bytes());
        blk[4..6].copy_from_slice(&4u16.to_be_bytes());
        blk[6..8].copy_from_slice(&1u16.to_be_bytes());
        let a = b.ring(llc, &blk, &0xE2C1_D704u32.to_be_bytes(), &[(IN[0].0, 0x100)]);
        a.completed();
        let before = std::mem::replace(&mut b.sink, solstice_bus::sink::Outbox::new());
        let sink = later(&mut b);
        let ends: Vec<u32> = sink
            .events
            .iter()
            .chain(before.events.iter())
            .filter_map(|e| match e {
                Event::Posted { kind: "command", status, .. } => Some(*status),
                _ => None,
            })
            .collect();
        assert!(ends.contains(&STATUS_SAP_CLOSED.value()), "{ends:x?}");
        let p = port.borrow();
        assert!(p.stations.list.is_empty() && p.stations.held() == 0);
    }
}
