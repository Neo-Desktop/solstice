//! The line's configuration, as the MAC layer fetches it: GetConfig `0x0aa2`.
//!
//! The system does not send a LAN line's configuration with the Activate: the MAC layer asks
//! for it as it starts, before it answers its Activate -- an IOP-originated request on the IOP
//! control connection ([`GET_CONFIG`], [`REQUEST_LEN`]) whose reply area receives the bytes
//! the `0x0c31` answer later reports from its `+0x42` on ([`super::mac_config_off`]).  The
//! control connection holds the MAC-layer Activate (`IopControlIoa::hold_for_config`), the
//! port asks naming that Activate's system name, and the Activate is answered once the answer
//! is in -- with its activation id, or failed when the port refuses the configuration
//! ([`LineConfig::refusal`], [`PROGRAM_STOPPED`]).
//!
//! The configuration ([`off`]): the line's `ADPTADR` (zero = the adapter's own; refused with
//! [`ADDRESS_REFUSED`] when unusable), its `GRPADR` list (at most [`GROUPS_MAX`]), and its
//! `DUPLEX` and `LINESPEED`, which the port reports back as set and as the link in use
//! ([`LanIoa::link_mode`]); the port moves frames as fast as the host lets it, whatever the
//! line names.

use solstice_bus::declared::{Declared, STATUS_COMPLETED};
use solstice_bus::ioa::{InboundRecord, Taken};

use super::{fmt_mac, hex, up_request, LanIoa, FAILED, LAYER_MAC, PROTOCOL_ETHERNET};
use crate::control::AUTOSEND_BLOCK_AT;

/// The group (multicast) bit of an address's first byte.  The configuration carries its
/// addresses in the order they go on the wire (canonical): the system takes
/// `GRPADR(030000000001)` and the port's check of the group list is this bit, and
/// `ADPTADR(02AABBCCDDEE)` arrives as `02 aa bb cc dd ee` -- the same order the port's
/// frames and its address match use.
pub const GROUP_BIT: u8 = 0x01;

/// The request's command halfword.
pub const GET_CONFIG: Declared<u16> = Declared::new(
    0x0aa2,
    "required — GetConfig, the port's request for its layer's configuration on the IOP control connection; the system answers it with the line description's configuration",
);
/// The request block's length.
pub const REQUEST_LEN: Declared<u16> = Declared::new(
    0x1c,
    "required — the GetConfig block is 0x1c bytes: 001c 0aa2, +4 flags, +6 name length, +8 name, +0x18 u32 length asked",
);
/// `+4`: the flag the system requires.
pub const REQUEST_FLAGS: Declared<u8> = Declared::new(
    0x80,
    "required — the system completes a GetConfig without +4 bit 0x80 with 0x03150000",
);
/// `+6`: the length of the name at `+8`.
pub const NAME_LEN: Declared<u16> = Declared::new(
    16,
    "declared — the name is the Activate's system name, given in the block (the system takes up to 16 bytes from +8, more from the request's data); its bytes 0..8 (the system's activate request) and 12..14 (protocol, layer) are what the system matches",
);
/// The bytes the MAC layer asks for, at `+0x18` and in its reply area.
pub const MAC_CONFIG_ASKED: Declared<u16> = Declared::new(
    0x7a,
    "required — the port asks for 0x7a bytes (+0x18 and the reply area's length), what the 0x0c31 answer reports at +0x42..+0xbb; the system sends its 0x76",
);
/// The status for a configured address the port cannot use.
pub const ADDRESS_REFUSED: Declared<u32> = Declared::new(
    0x3300_1a47,
    "declared — the port refuses a configured address of all ones or a group address with 0x33001a47 and its MAC layer stops; the system's line description lets no such address through, so the status is never answered",
);
/// The status for a group-address list not in its form (the answer's `+0x08` not 0).
pub const GROUPS_REFUSED: Declared<u32> = Declared::new(
    0x3300_1a46,
    "declared — the port refuses a configuration whose +0x08 is not 0 with 0x33001a46 and its MAC layer stops; the system sends 0 there, so the status is never answered",
);
/// The status the port answers the held Activate with when the MAC layer would stop (its
/// configuration not given, or refused).
pub const PROGRAM_STOPPED: Declared<u32> = Declared::new(
    0x0301_0000,
    "declared — a MAC layer that stops answers its Activate with an error; this is the IOP's error form (byte 0 = 3, class 1), and the system takes any status whose byte 0 is not 1 as a failed activation",
);
/// The configured duplex byte that is `*AUTO`.
pub const DUPLEX_AUTO: Declared<u8> = Declared::new(
    0xff,
    "declared — the configured duplex (the 0x0c31 answer's +0x9a) is *AUTO at 0xff, half at 0, full at 1 and 0x0f; the port reports the mode its line names back at +0xa4",
);
/// The configured speed byte that is `*AUTO`.
pub const SPEED_AUTO: Declared<u8> = Declared::new(
    0xff,
    "declared — the configured speed (the 0x0c31 answer's +0x9b) is *AUTO at 0xff, 10 Mbps at 0, 100 at 1; the port reports the speed its line names back at +0xa5",
);
/// The most group addresses the MAC layer takes.
pub const GROUPS_MAX: Declared<usize> = Declared::new(
    12,
    "declared — the port takes at most 12 group addresses from the GetConfig answer (+0x09 count, +0x0a addresses); the system's line description's group-address list allows no more",
);

/// Offsets in the configuration the system answers with (the `0x0c31` answer's `+0x42` on).
pub mod off {
    /// The configured adapter address (`ADPTADR`); zero = the adapter's own.
    pub const ADDRESS: usize = 0x00;
    /// Not decoded: 0 whatever the line's `ETHSTD`, which is not here (it reaches the IOP
    /// only as the SAPs the system opens).
    pub const NIBBLE: usize = 0x06;
    /// Must be 0 (else the port refuses the configuration, [`super::GROUPS_REFUSED`]).
    pub const GROUP_FORMAT: usize = 0x08;
    /// How many group addresses (`GRPADR`) follow, and the first of them, 6 bytes each.
    pub const GROUP_COUNT: usize = 0x09;
    pub const GROUPS: usize = 0x0a;
    /// Configured duplex (0 half, 1 and 0x0f full, 0xff `*AUTO`) and speed (0 = 10
    /// Mbps, 1 = 100, 0xff `*AUTO`).
    pub const DUPLEX: usize = 0x58;
    pub const SPEED: usize = 0x59;
}

/// Every value this module asserts rather than derives, with its source.
pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("LAN_GET_CONFIG", format!("{:#06x}", GET_CONFIG.value()), GET_CONFIG.source),
        ("LAN_GET_CONFIG_LEN", format!("{:#x}", REQUEST_LEN.value()), REQUEST_LEN.source),
        ("LAN_GET_CONFIG_FLAGS", format!("{:#04x}", REQUEST_FLAGS.value()), REQUEST_FLAGS.source),
        ("LAN_GET_CONFIG_NAME_LEN", format!("{}", NAME_LEN.value()), NAME_LEN.source),
        ("LAN_MAC_CONFIG_ASKED", format!("{:#x}", MAC_CONFIG_ASKED.value()), MAC_CONFIG_ASKED.source),
        ("LAN_ADDRESS_REFUSED", format!("{:#010x}", ADDRESS_REFUSED.value()), ADDRESS_REFUSED.source),
        ("LAN_GROUPS_REFUSED", format!("{:#010x}", GROUPS_REFUSED.value()), GROUPS_REFUSED.source),
        ("LAN_PROGRAM_STOPPED", format!("{:#010x}", PROGRAM_STOPPED.value()), PROGRAM_STOPPED.source),
        ("LAN_GROUPS_MAX", format!("{}", GROUPS_MAX.value()), GROUPS_MAX.source),
        ("LAN_DUPLEX_AUTO", format!("{:#04x}", DUPLEX_AUTO.value()), DUPLEX_AUTO.source),
        ("LAN_SPEED_AUTO", format!("{:#04x}", SPEED_AUTO.value()), SPEED_AUTO.source),
    ]
}

/// The GetConfig block naming the activation `name` (its system name), asking `len` bytes.
pub fn request_block(name: &[u8], len: u16) -> Vec<u8> {
    let mut b = vec![0u8; REQUEST_LEN.value() as usize];
    b[0x00..0x02].copy_from_slice(&REQUEST_LEN.value().to_be_bytes());
    b[0x02..0x04].copy_from_slice(&GET_CONFIG.value().to_be_bytes());
    b[0x04] = REQUEST_FLAGS.value();
    b[0x06..0x08].copy_from_slice(&NAME_LEN.value().to_be_bytes());
    let n = name.len().min(NAME_LEN.value() as usize);
    b[0x08..0x08 + n].copy_from_slice(&name[..n]);
    b[0x18..0x1c].copy_from_slice(&(len as u32).to_be_bytes());
    b
}

/// The line's MAC-layer configuration, as the system answered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineConfig {
    /// The reply area, [`MAC_CONFIG_ASKED`] bytes (what the system did not fill is zero).
    pub bytes: Vec<u8>,
}

impl LineConfig {
    pub fn new(reply: &[u8]) -> LineConfig {
        let mut bytes = reply.to_vec();
        bytes.resize(MAC_CONFIG_ASKED.value() as usize, 0);
        LineConfig { bytes }
    }

    /// The address the line names; all zero = the adapter's own.
    pub fn address(&self) -> [u8; 6] {
        self.bytes[off::ADDRESS..off::ADDRESS + 6].try_into().expect("six bytes")
    }

    /// The configured address, if the line names one.
    pub fn configured(&self) -> Option<[u8; 6]> {
        Some(self.address()).filter(|a| *a != [0; 6])
    }

    /// The group addresses the line names (`GRPADR`).
    pub fn groups(&self) -> Vec<[u8; 6]> {
        let n = (self.bytes[off::GROUP_COUNT] as usize).min(GROUPS_MAX.value());
        (0..n)
            .map(|i| self.bytes[off::GROUPS + 6 * i..off::GROUPS + 6 * i + 6].try_into().expect("six bytes"))
            .collect()
    }

    /// Why the port refuses this configuration and its MAC layer stops: the configured address
    /// all ones or a group address ([`ADDRESS_REFUSED`]); the group list not in its form (`+0x08`
    /// not 0 -- [`GROUPS_REFUSED`] --, more than 12, one not a group address or all ones).
    pub fn refusal(&self) -> Option<String> {
        let a = self.address();
        if a == [0xff; 6] {
            return Some(format!("the adapter address {} is all ones ({:#010x})", fmt_mac(&a), ADDRESS_REFUSED.value()));
        }
        if a[0] & GROUP_BIT != 0 {
            return Some(format!(
                "the adapter address {} is a group address ({:#010x})",
                fmt_mac(&a),
                ADDRESS_REFUSED.value()
            ));
        }
        if a[0] & 0x80 != 0 {
            return Some(format!(
                "the adapter address {} has bit 0x80 of its first byte set, which the port refuses ({:#010x})",
                fmt_mac(&a),
                ADDRESS_REFUSED.value()
            ));
        }
        if self.bytes[off::GROUP_FORMAT] != 0 {
            return Some(format!("its +0x08 is {:#04x}, not 0 ({:#010x})", self.bytes[off::GROUP_FORMAT], GROUPS_REFUSED.value()));
        }
        if self.bytes[off::GROUP_COUNT] as usize > GROUPS_MAX.value() {
            return Some(format!("it names {} group addresses, more than {}", self.bytes[off::GROUP_COUNT], GROUPS_MAX.value()));
        }
        if let Some(g) = self.groups().into_iter().find(|g| g[0] & GROUP_BIT == 0 || *g == [0xff; 6]) {
            return Some(format!("its group address {} is not one", fmt_mac(&g)));
        }
        None
    }

    pub fn duplex(&self) -> u8 {
        self.bytes[off::DUPLEX]
    }
    pub fn speed(&self) -> u8 {
        self.bytes[off::SPEED]
    }

    /// The duplex the line names: full or not; `None` for `*AUTO` or a byte the MAC layer
    /// does not take as either.
    pub fn duplex_named(&self) -> Option<bool> {
        duplex_named(self.duplex())
    }

    /// The speed the line names, in Mbps; `None` for `*AUTO` or a byte the MAC layer does
    /// not take as a speed.
    pub fn speed_named(&self) -> Option<u16> {
        speed_named(self.speed())
    }

    /// The line's `DUPLEX` and `LINESPEED` in its own words.
    pub fn describe_mode(&self) -> String {
        mode_words(self.duplex(), self.speed())
    }

    pub fn describe(&self) -> String {
        let groups = self.groups();
        format!(
            "address {}, groups [{}], duplex {:#04x}, speed {:#04x} ({})",
            self.configured().map(|a| fmt_mac(&a)).unwrap_or_else(|| "*ADPT (zero)".into()),
            groups.iter().map(|g| fmt_mac(g)).collect::<Vec<_>>().join(" "),
            self.duplex(),
            self.speed(),
            self.describe_mode()
        )
    }
}

/// A configured duplex byte as full or not; `None` for `*AUTO` or a byte the MAC layer does
/// not take as either.
pub fn duplex_named(b: u8) -> Option<bool> {
    match b {
        0 => Some(false),
        1 | 0x0f => Some(true),
        _ => None,
    }
}

/// A configured speed byte in Mbps; `None` for `*AUTO` or a byte the MAC layer does not take
/// as a speed.
pub fn speed_named(b: u8) -> Option<u16> {
    match b {
        0 => Some(10),
        1 => Some(100),
        _ => None,
    }
}

/// A line's configured duplex and speed bytes in the line description's words.
pub fn mode_words(duplex: u8, speed: u8) -> String {
    let d = match duplex_named(duplex) {
        Some(true) => "*FULL".to_string(),
        Some(false) => "*HALF".to_string(),
        None if duplex == DUPLEX_AUTO.value() => "*AUTO".to_string(),
        None => format!("{duplex:#04x} (not one the MAC layer knows)"),
    };
    let s = match speed_named(speed) {
        Some(m) => format!("{m}M"),
        None if speed == SPEED_AUTO.value() => "*AUTO".to_string(),
        None => format!("{speed:#04x} (not one the MAC layer knows)"),
    };
    format!("DUPLEX {d}, LINESPEED {s}")
}

/// What the port knows of its line's configuration.
#[derive(Debug, Default)]
pub struct Fetch {
    /// The MAC activations the port asked for and has had no answer for yet, each with the
    /// name it asked by, oldest first.  An entry goes when its answer comes in, or when its
    /// Activate is no longer held (answered, or its activation ended): the name's bytes 0..8
    /// are the system's activate request, which the system can use again for a later Activate
    /// (a line varied off and on again names the same request), so an entry left behind would
    /// take that Activate's answer.
    asked: Vec<(u32, Vec<u8>)>,
    /// The configuration the system answered, and the activation it is for.
    pub config: Option<(u32, LineConfig)>,
    /// For the report: requests sent, answered with a configuration, not answered with one
    /// (or refused by the MAC layer).
    pub sent: u64,
    pub answered: u64,
    pub failed: u64,
    /// The duplex and speed bytes the line last named, for telling the operator when they are
    /// first set and when they change (kept across an IOP reset: a change is a change).
    pub line_mode: Option<(u8, u8)>,
}

impl Fetch {
    /// The system started over with the IOP: nothing it answered names a live activation.
    pub fn reset(&mut self) {
        self.asked.clear();
        self.config = None;
    }
}

impl LanIoa {
    /// The MAC activation whose Activate the control connection holds and the port has not
    /// asked the configuration of yet: its id, the connection to ask on, its system name.
    fn config_unasked(&self) -> Option<(u32, u32, Vec<u8>)> {
        self.activations
            .borrow()
            .iter()
            .filter(|a| !a.ended && a.protocol == PROTOCOL_ETHERNET && a.layer == LAYER_MAC && a.held == Some(None))
            .filter(|a| !self.fetch.asked.iter().any(|(id, _)| *id == a.id))
            .find_map(|a| a.conn.map(|c| (a.id, c, a.name.clone())))
    }

    /// The step the port wants to ask at: now, when a MAC activation has not asked yet.
    pub(super) fn config_deadline(&self) -> Option<u64> {
        self.config_unasked().map(|_| 0)
    }

    /// Is activation `id` a live one whose Activate is held, unanswered?
    fn activate_held(&self, id: u32) -> bool {
        self.activations.borrow().iter().any(|a| a.id == id && !a.ended && a.held == Some(None))
    }

    /// Ask for the configuration of every MAC activation that has not asked yet.
    pub(super) fn config_tick(&mut self, step: u64) -> Vec<InboundRecord> {
        let mut out = Vec::new();
        // A request whose Activate is no longer held names nothing the system will answer.
        let mut asked = std::mem::take(&mut self.fetch.asked);
        asked.retain(|(id, _)| self.activate_held(*id));
        self.fetch.asked = asked;
        while let Some((id, conn, name)) = self.config_unasked() {
            let block = request_block(&name, MAC_CONFIG_ASKED.value());
            self.fetch.asked.push((id, block[8..0x18].to_vec()));
            self.fetch.sent += 1;
            self.notes.push(format!(
                "LAN| step {step} GetConfig for the MAC layer (activation {id:#010x}, its Activate held) on connection {conn}: {}",
                hex(&block)
            ));
            out.push(up_request(
                &block,
                &[],
                conn,
                format!("GetConfig for activation {id:#010x}"),
                Some(MAC_CONFIG_ASKED.value()),
            ));
        }
        out
    }

    /// Answer the held Activate of activation `id` with `status`.
    fn release_activate(&mut self, id: u32, status: u32) {
        if let Some(a) = self.activations.borrow_mut().iter_mut().find(|a| a.id == id && a.held == Some(None)) {
            a.held = Some(Some(status));
        }
    }

    /// The system answered a record: if it was a GetConfig, take the configuration and let
    /// the held Activate be answered.  Returns whether it was one.
    pub(super) fn config_taken(&mut self, t: &Taken<'_>) -> bool {
        let at = AUTOSEND_BLOCK_AT;
        let Some(block) = t.buffer.get(at..at + REQUEST_LEN.value() as usize) else { return false };
        if block[0..4] != [0x00, REQUEST_LEN.value() as u8, 0x0a, 0xa2] {
            return false;
        }
        // The newest request by that name whose Activate is still held: an older one by the
        // same name belongs to an Activate answered or ended (the system uses its request again).
        let at = self.fetch.asked.iter().rposition(|(id, n)| n[..] == block[8..0x18] && self.activate_held(*id));
        let Some(at) = at else {
            self.notes.push(format!(
                "{FAILED}step {} the system answered a GetConfig this port no longer waits for (its Activate answered or ended, or the IOP started over): {}",
                t.step,
                hex(block)
            ));
            return true;
        };
        let (id, _) = self.fetch.asked.remove(at);
        let ext_hex = t.ext.map(|e| hex(&e)).unwrap_or_else(|| "none".into());
        // What counts as an answer: a completed response.
        if t.status() != 0 || t.error() {
            self.fetch.failed += 1;
            self.release_activate(id, PROGRAM_STOPPED.value());
            self.notes.push(format!(
                "{FAILED}step {} GetConfig for activation {id:#010x} refused by the system (status {:#010x}, extended status {ext_hex}): the MAC layer stops -- its Activate fails ({:#010x})",
                t.step,
                t.status(),
                PROGRAM_STOPPED.value()
            ));
            return true;
        }
        let c = LineConfig::new(t.reply);
        self.notes.push(format!(
            "LAN| step {} GetConfig answered for activation {id:#010x}: {} -- {}",
            t.step,
            c.describe(),
            hex(&c.bytes)
        ));
        if let Some(why) = c.refusal() {
            self.fetch.failed += 1;
            self.release_activate(id, PROGRAM_STOPPED.value());
            self.notes.push(format!(
                "{FAILED}step {} the line's configuration is refused by the MAC layer: {why} -- it stops, and its Activate fails ({:#010x})",
                t.step,
                PROGRAM_STOPPED.value()
            ));
            return true;
        }
        self.fetch.answered += 1;
        self.release_activate(id, STATUS_COMPLETED.value());
        let mode = (c.duplex(), c.speed());
        self.fetch.config = Some((id, c));
        self.note_line_mode(mode, t.step);
        true
    }

    /// The line's duplex and speed bytes are `mode` now: tell the operator when they are set
    /// for the first time this run or differ from the last line's (an informational line, which
    /// the system makes a LAN event).
    fn note_line_mode(&mut self, mode: (u8, u8), step: u64) {
        let before = self.fetch.line_mode.replace(mode);
        if before == Some(mode) {
            return;
        }
        let (full, speed) = self.link_mode();
        let defaulted = duplex_named(mode.0).is_none() || speed_named(mode.1).is_none();
        self.notes.push(format!(
            "LAN| step {step} the line's duplex and speed {}: {}{} -- reported to the system as {} duplex at {speed} Mbps{} (only reported: the port moves frames as fast as it can, whatever the line names)",
            if before.is_some() { "changed" } else { "are set" },
            mode_words(mode.0, mode.1),
            before.map(|(d, s)| format!(" (was {})", mode_words(d, s))).unwrap_or_default(),
            if full { "full" } else { "half" },
            if defaulted { ", the default for what the line does not name" } else { "" },
        ));
    }

    /// The duplex (full or not) and speed (Mbps) the port reports for its link: the line's own
    /// when it names them, else full duplex ([`LanIoa::full_duplex`]) at 10 Mbps
    /// ([`super::counters::MAC_SPEED`]).  Only what is reported: the port moves frames as fast
    /// as it can.
    pub fn link_mode(&self) -> (bool, u16) {
        let c = self.line_config();
        (
            c.and_then(|c| c.duplex_named()).unwrap_or(self.full_duplex),
            c.and_then(|c| c.speed_named()).unwrap_or(super::counters::MAC_SPEED.value()),
        )
    }

    /// The configuration of the live MAC activation, if the system answered it.
    pub fn line_config(&self) -> Option<&LineConfig> {
        let (id, c) = self.fetch.config.as_ref()?;
        let live = self
            .activations
            .borrow()
            .iter()
            .any(|a| a.id == *id && !a.ended && a.protocol == PROTOCOL_ETHERNET && a.layer == LAYER_MAC);
        live.then_some(c)
    }

    /// The address the adapter sends from and answers to: the line's configured address when
    /// it names one, else the burned-in one.
    pub fn address(&self) -> [u8; 6] {
        self.line_config().and_then(|c| c.configured()).unwrap_or(self.mac)
    }

    /// Is a frame to `dst` the adapter's: its address in use, the broadcast address, or one of
    /// the line's group addresses?
    pub fn for_adapter(&self, dst: &[u8]) -> bool {
        dst == self.address()
            || dst == [0xff; 6]
            || self.line_config().is_some_and(|c| c.groups().iter().any(|g| g[..] == *dst))
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(LineConfig { bytes });
solstice_formats::state_struct!(Fetch { asked, config, sent, answered, failed, line_mode });

#[cfg(test)]
mod tests {
    use super::super::{mac_config_off as mo, Sap, SapStats, DEFAULT_MAC, LAYER_LLC, READ_MAC_CONFIG, SAP_OWNS_UNIT_DATA, SAP_TYPE_USER};
    use super::*;
    use crate::control::{Activation, ActivationLog, IopControlIoa, FIRST_ACTIVATION_ID};
    use crate::declarations::{Resource, Topology};
    use crate::testing::{block12, Answer, Bench, Shared};
    use solstice_bus::ipcf::ServiceSelector;
    use solstice_bus::ring::{OFF_REPLY_BLOB, OFF_REPLY_GATE, REPLY_GATE_VAL};
    use solstice_bus::Ioa;
    use solstice_devices::FakePort;
    use std::cell::RefCell;
    use std::rc::Rc;

    const CONFIGURED: [u8; 6] = [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
    const GROUP: [u8; 6] = [0x03, 0, 0, 0, 0, 0x01];

    /// A reply area as the system fills it (0x76 bytes): `address`, `groups`, `duplex`, speed
    /// 0 (10M), and the bytes the system sends beside them for every line (`ETHSTD` `*ALL`,
    /// `*IEEE8023` and `*ETHV2` alike: +0x06 is 0).
    fn reply(address: [u8; 6], groups: &[[u8; 6]], duplex: u8) -> Vec<u8> {
        let mut r = vec![0u8; 0x76];
        r[off::ADDRESS..off::ADDRESS + 6].copy_from_slice(&address);
        for (at, v) in [(0x5b, 0x08), (0x5d, 0x10), (0x65, 0x03), (0x6a, 0x02), (0x6b, 0x5c), (0x75, 0x1e)] {
            r[at] = v;
        }
        r[off::GROUP_COUNT] = groups.len() as u8;
        for (i, g) in groups.iter().enumerate() {
            r[off::GROUPS + 6 * i..off::GROUPS + 6 * i + 6].copy_from_slice(g);
        }
        r[off::DUPLEX] = duplex;
        r
    }

    /// The system name a MAC-layer Activate carries as its DATA-OUT.
    const NAME_MAC: [u8; 0x14] = [0xea, 0xde, 0xd8, 0xe9, 0x83, 0x05, 0x9e, 0x80, 0, 0, 0, 0, 9, 4, 0, 0, 0, 0, 0, 0];

    /// An Activate as the system sends it: block `+6` the name's length, 0x14, the name the DATA-OUT.
    fn activate(b: &mut Bench, c: u32, layer: u8) -> Answer {
        let mut blk = vec![0u8; 0x2c];
        blk[0..4].copy_from_slice(&[0x00, 0x2c, 0x0a, 0xa3]);
        blk[6..8].copy_from_slice(&0x14u16.to_be_bytes());
        let mut name = NAME_MAC;
        name[13] = layer;
        b.ring(c, &blk, &name, &[])
    }

    /// The control connection (holding MAC activates for their configuration) and the port on
    /// one bench, the control connection open.
    fn bench() -> (Bench, u32, Rc<RefCell<LanIoa>>) {
        let mut control = IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_FFFF, "6756", "", "")]));
        control.hold_for_config(true);
        let (lan, port) = Shared::new(LanIoa::new(control.activations()));
        let (control, _) = Shared::new(control);
        let mut b = Bench::new(Box::new(control));
        b.bus.units[0].ioas.insert(0, Box::new(lan));
        b.bus.units[0].ioas.push(Box::new(solstice_bus::ioa::LastResortIoa));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        (b, c, port)
    }

    /// The MAC layer activated with `answer` given to its GetConfig: the Activate's own
    /// answer (the ring posts the GetConfig and the bench answers it; the op-end follows).
    fn activate_mac(b: &mut Bench, c: u32, status: u32, answer: Vec<u8>) -> (Answer, Answer) {
        let mut ext = [0u8; 16];
        ext[0..4].copy_from_slice(&status.to_be_bytes());
        b.answers.push_back((ext, answer));
        let asked = activate(b, c, LAYER_MAC);
        // The answer lets the Activate go at the next tick; its op-end is posted after it.
        b.settle(b.step + 200_000);
        let done = b.settle(b.step + 400_000);
        (asked, done)
    }

    /// The run's trace lines that `f` picks.
    fn traced(b: &Bench, f: impl Fn(&str) -> bool) -> Vec<String> {
        b.sink
            .events
            .iter()
            .filter_map(|e| match e {
                solstice_bus::sink::Event::Trace(t) if f(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_request_names_the_activation_and_sets_the_flag_the_system_requires() {
        assert_eq!(
            hex(&request_block(&NAME_MAC, 0x7a)),
            "001c0aa2 8000 0010 eaded8e983059e80 00000000 09040000 0000007a".replace(' ', "")
        );
    }

    #[test]
    fn a_mac_activate_is_held_until_its_getconfig_is_answered_and_then_gets_its_id() {
        let (mut b, c, port) = bench();
        let (asked, done) = activate_mac(&mut b, c, 0, reply(CONFIGURED, &[], 0));
        assert_ne!(asked.status, Some(solstice_bus::declared::STATUS_COMPLETED.value()), "no op-end before the answer");
        assert_eq!(done.status, Some(solstice_bus::declared::STATUS_COMPLETED.value()), "the Activate answered once the configuration is in");
        let rec = done.record.expect("the Activate's op-end");
        assert_eq!(rec[OFF_REPLY_GATE], REPLY_GATE_VAL);
        assert_eq!(&rec[OFF_REPLY_BLOB..OFF_REPLY_BLOB + 4], &FIRST_ACTIVATION_ID.to_be_bytes());
        let p = port.borrow();
        assert_eq!((p.fetch.sent, p.fetch.answered, p.fetch.failed), (1, 1, 0));
        assert_eq!(p.address(), CONFIGURED);
        assert_eq!(p.mac, DEFAULT_MAC.value(), "the burned-in address stays");
    }

    #[test]
    fn the_getconfig_goes_on_the_control_connection_naming_the_activates_system_name() {
        let (mut b, c, _) = bench();
        b.answers.push_back(([0; 16], reply(CONFIGURED, &[], 1)));
        activate(&mut b, c, LAYER_MAC);
        let asked = traced(&b, |l| l.contains("GetConfig for the MAC layer"));
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert!(asked[0].contains(&format!("on connection {c}:")), "{asked:?}");
        assert!(asked[0].ends_with(&hex(&request_block(&NAME_MAC, 0x7a))), "{asked:?}");
        assert_eq!(traced(&b, |l| l.contains("GetConfig answered") && l.contains("02:aa:bb:cc:dd:ee")).len(), 1);
    }

    #[test]
    fn the_llc_layers_activate_is_answered_at_once_and_asks_nothing_of_the_port() {
        let (mut b, c, port) = bench();
        activate_mac(&mut b, c, 0, reply([0; 6], &[], 1));
        let a = activate(&mut b, c, LAYER_LLC);
        assert_eq!(a.completed(), solstice_bus::declared::STATUS_COMPLETED.value());
        assert_eq!(port.borrow().fetch.sent, 1);
    }

    #[test]
    fn without_a_port_that_fetches_an_activate_is_answered_at_once() {
        let (control, _) = Shared::new(IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_FFFF, "6756", "", "")])));
        let mut b = Bench::new(Box::new(control));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        assert_eq!(activate(&mut b, c, LAYER_MAC).completed(), solstice_bus::declared::STATUS_COMPLETED.value());
    }

    #[test]
    fn the_mac_configuration_reports_the_configured_address_as_in_use_and_the_configured_duplex() {
        let (mut b, c, port) = bench();
        activate_mac(&mut b, c, 0, reply(CONFIGURED, &[], 0));
        let m = port.borrow().mac_config();
        assert_eq!(&m[mo::BURNED_IN..mo::BURNED_IN + 6], &DEFAULT_MAC.value());
        assert_eq!(&m[mo::IN_USE..mo::IN_USE + 6], &CONFIGURED);
        assert_eq!(&m[mo::CONFIGURED..mo::CONFIGURED + 6], &CONFIGURED);
        assert_eq!(m[0x48], 0, "the system sends 0 there whatever the ETHSTD");
        assert_eq!(m[mo::DUPLEX_CONFIGURED], 0, "*HALF, as configured");
        assert_eq!(m[mo::DUPLEX_IN_USE], 0, "and reported as the link's: half duplex");
        assert_eq!((m[mo::SPEED_CONFIGURED], m[mo::SPEED_IN_USE]), (0, 0));
        assert_eq!(&m[mo::TAIL..mo::TAIL + 2], &[0x00, 0x1e]);
        // The same through the bus: 0x0c31 on the MAC layer's data connection.
        let mac = b.open_to(ServiceSelector::new(0x03, 0x03), FIRST_ACTIVATION_ID, 0x0001_c00c);
        b.ring(mac, &block12(READ_MAC_CONFIG, 0x00b8_0000, 0), &[], &[(crate::testing::IN[0].0, 0xb8)]).completed();
        assert_eq!(&b.snapshot(0, 0xb8)[..], &m[..]);
    }

    #[test]
    fn a_line_with_no_address_keeps_the_adapters_own() {
        let (mut b, c, port) = bench();
        activate_mac(&mut b, c, 0, reply([0; 6], &[], 1));
        let p = port.borrow();
        assert_eq!(p.fetch.answered, 1);
        assert_eq!(p.address(), DEFAULT_MAC.value());
        let m = p.mac_config();
        assert_eq!(&m[mo::IN_USE..mo::IN_USE + 6], &DEFAULT_MAC.value());
        assert_eq!(&m[mo::CONFIGURED..mo::CONFIGURED + 6], &[0; 6]);
        assert_eq!((m[mo::DUPLEX_CONFIGURED], m[mo::DUPLEX_IN_USE]), (1, 1));
    }

    /// The Activate `done` answered failed, the port as it was, and a failure line naming `what`.
    fn assert_activate_failed(b: &Bench, done: &Answer, port: &Rc<RefCell<LanIoa>>, what: &str) {
        assert_eq!(done.status, Some(PROGRAM_STOPPED.value()), "the Activate fails as the MAC layer stops");
        let p = port.borrow();
        assert_eq!((p.fetch.answered, p.fetch.failed), (0, 1));
        assert_eq!(p.address(), DEFAULT_MAC.value());
        assert!(p.activations.borrow().iter().all(|a| a.ended), "a failed activate names no activation");
        assert_eq!(traced(b, |l| l.starts_with(FAILED) && l.contains(what)).len(), 1, "{what}");
    }

    #[test]
    fn a_getconfig_the_system_refuses_fails_the_activate() {
        let (mut lan, _) = held_port();
        let out = lan.tick(1);
        // What the system answered live when +4 bit 0x80 was clear.
        let wire12 = [0, 0, 0x80, 2, 0, 0, 0, 1, 0x03, 0x15, 0, 0];
        assert!(lan.config_taken(&Taken { conn: 1, step: 2, wire: &wire12, buffer: &out[0].buffer, ext: Some([0; 16]), reply: &[] }));
        assert_eq!(lan.activations.borrow()[0].held, Some(Some(PROGRAM_STOPPED.value())));
        assert_eq!((lan.fetch.answered, lan.fetch.failed), (0, 1));
        assert_eq!(lan.address(), DEFAULT_MAC.value());
        assert!(lan.notes.lines().any(|l| l.starts_with(FAILED) && l.contains("0x03150000")));
    }

    #[test]
    fn a_group_or_all_ones_address_is_refused_and_the_activate_fails() {
        // In the configuration's (the wire's) bit order a group address has bit 0x01 of its
        // first byte set -- the bit the group list is checked by; the MAC layer also refuses
        // bit 0x80.  An individual address with neither is the adapter's.
        for (bad, why) in [
            ([0xff; 6], "all ones"),
            ([0x03, 0, 0, 0, 0, 1], "a group address"),
            ([0x01, 0, 0x5e, 0, 0, 1], "a group address"),
            ([0x82, 1, 2, 3, 4, 5], "bit 0x80"),
        ] {
            let got = LineConfig::new(&reply(bad, &[], 1)).refusal();
            assert!(got.as_deref().is_some_and(|g| g.contains(why) && g.contains("0x33001a47")), "{bad:02x?}: {got:?}");
        }
        for good in [[0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee], [0x06, 0, 0, 0, 0, 1], [0x7e, 1, 2, 3, 4, 5]] {
            assert_eq!(LineConfig::new(&reply(good, &[], 1)).refusal(), None, "{good:02x?}");
        }
        // The group the line names, and the adapter's address, are matched in the same order
        // the frames carry them.
        let (lan, _) = configured_port(reply(CONFIGURED, &[[0x03, 0, 0, 0, 0, 1]], 1));
        assert!(lan.for_adapter(&[0x03, 0, 0, 0, 0, 1]) && lan.for_adapter(&CONFIGURED));
        assert!(!lan.for_adapter(&[0xc0, 0, 0, 0, 0, 0]), "the same group in the other bit order");
        let (mut b, c, port) = bench();
        let (_, done) = activate_mac(&mut b, c, 0, reply([0x81, 1, 2, 3, 4, 5], &[], 1));
        assert_activate_failed(&b, &done, &port, "0x33001a47");
    }

    #[test]
    fn a_group_list_not_in_its_form_is_refused() {
        let mut too_many = reply([0; 6], &[], 1);
        too_many[off::GROUP_COUNT] = 13;
        let mut format = reply([0; 6], &[], 1);
        format[off::GROUP_FORMAT] = 1;
        for (r, why) in [
            (reply([0; 6], &[[0x02, 0, 0, 0, 0, 1]], 1), "not one"),
            (reply([0; 6], &[[0xff; 6]], 1), "not one"),
            (too_many, "more than 12"),
            (format, "not 0"),
        ] {
            let got = LineConfig::new(&r).refusal();
            assert!(got.as_deref().is_some_and(|g| g.contains(why)), "{got:?} for {why}");
        }
        assert_eq!(LineConfig::new(&reply([0; 6], &[GROUP], 1)).refusal(), None);
    }

    /// A port whose MAC layer (activation 7, activated on connection 1) waits for its
    /// configuration, on a test wire with SAP 00 open.
    fn held_port() -> (LanIoa, FakePort) {
        let log = ActivationLog::default();
        log.borrow_mut().push(Activation {
            id: 7,
            ended: false,
            protocol: PROTOCOL_ETHERNET,
            layer: LAYER_MAC,
            conn: Some(1),
            name: NAME_MAC.to_vec(),
            held: Some(None),
        });
        let wire = FakePort::new();
        let mut lan = LanIoa::new(log).with_wire(Box::new(wire.clone()));
        lan.saps.push(Sap { sap: SAP_TYPE_USER, kind: 1, flags: SAP_OWNS_UNIT_DATA, correlator: 5, conn: 8, stats: SapStats::default() });
        (lan, wire)
    }

    /// The same, the system's answer given: `reply`.
    fn configured_port(reply: Vec<u8>) -> (LanIoa, FakePort) {
        let (mut lan, wire) = held_port();
        let out = lan.tick(1);
        assert_eq!(out.len(), 1, "the GetConfig");
        assert_eq!(out[0].conn, 1, "on the connection the Activate came on");
        assert_eq!(out[0].answer.and_then(|a| a.reply_desc_at).map(|d| out[0].buffer[d + 2..d + 4].to_vec()), Some(vec![0, 0x7a]));
        let wire12 = [0, 0, 0x80, 2, 0, 0, 0, 1, 0, 0, 0, 0];
        assert!(lan.config_taken(&Taken { conn: 1, step: 2, wire: &wire12, buffer: &out[0].buffer, ext: Some([0; 16]), reply: &reply }));
        assert_eq!(lan.activations.borrow()[0].held, Some(Some(solstice_bus::declared::STATUS_COMPLETED.value())));
        (lan, wire)
    }

    /// A 42-byte Ethernet II frame to `dst` with type `kind`.
    fn frame_to(dst: [u8; 6], kind: [u8; 2]) -> Vec<u8> {
        let mut f = dst.to_vec();
        f.extend_from_slice(&[2, 0, 0x0a, 0x63, 0, 1]);
        f.extend_from_slice(&kind);
        f.extend_from_slice(&[0x22; 28]);
        f
    }

    #[test]
    fn the_adapter_sends_from_and_takes_frames_for_the_configured_address_only() {
        use super::super::{UNIT_DATA_ENTRY_LEN, UNIT_DATA_SEND};
        let (mut lan, wire) = configured_port(reply(CONFIGURED, &[], 1));
        let mut block = vec![0u8; UNIT_DATA_ENTRY_LEN];
        block[0..2].copy_from_slice(&(UNIT_DATA_ENTRY_LEN as u16).to_be_bytes());
        block[2..4].copy_from_slice(&UNIT_DATA_SEND.to_be_bytes());
        block[4..6].copy_from_slice(&30u16.to_be_bytes());
        block[8..12].copy_from_slice(&0xE2C1_D700u32.to_be_bytes());
        block[0x0c..0x12].copy_from_slice(&[0xff; 6]);
        block[0x18..0x1a].copy_from_slice(&30u16.to_be_bytes());
        let mut data = vec![0x08, 0x06];
        data.extend_from_slice(&[0x11; 28]);
        let cmd = crate::testing::fake_command(UNIT_DATA_SEND, &block, &data, ServiceSelector::new(0x20, 0x20));
        lan.send_unit_data(&cmd);
        assert_eq!(&wire.sent.borrow()[0][6..12], &CONFIGURED, "sent from the configured address");
        for (step, dst, taken) in [(10_000_000, CONFIGURED, true), (20_000_000, DEFAULT_MAC.value(), false)] {
            wire.deliver(frame_to(dst, [0x08, 0x06]));
            assert_eq!(lan.tick(step).len(), taken as usize, "a frame for {dst:02x?}");
        }
    }

    #[test]
    fn a_frame_sent_to_the_configured_address_counts_as_received_by_the_mac_and_one_to_the_burned_in_does_not() {
        // The adapter receives its own copy of a frame it sends to the address it answers to:
        // with ADPTADR set that is the configured address, not the burned-in one.
        let (mut lan, wire) = configured_port(reply(CONFIGURED, &[], 1));
        let to_self = frame_to(CONFIGURED, [0x08, 0x06]);
        assert!(lan.transmit(&to_self, 10, "to the configured address"));
        assert_eq!((lan.mac_stats.tx_frames, lan.mac_stats.rx_frames), (1, 1), "its own copy counted in");
        assert_eq!(lan.mac_stats.rx_bytes as usize, to_self.len().max(60) + 4, "the bytes as the adapter counts them");
        assert!(lan.transmit(&frame_to(DEFAULT_MAC.value(), [0x08, 0x06]), 11, "to the burned-in address"));
        assert_eq!((lan.mac_stats.tx_frames, lan.mac_stats.rx_frames), (2, 1), "not an address the adapter answers to");
        assert_eq!(wire.sent.borrow().len(), 2);
    }

    #[test]
    fn frames_to_the_lines_group_addresses_are_taken_and_other_groups_are_not() {
        let (mut lan, wire) = configured_port(reply([0; 6], &[GROUP], 1));
        assert!(lan.for_adapter(&GROUP));
        for (step, dst, taken) in [(10_000_000, GROUP, true), (20_000_000, [0x03, 0, 0, 0, 0, 2], false)] {
            wire.deliver(frame_to(dst, [0x80, 0xd5]));
            assert_eq!(lan.tick(step).len(), taken as usize, "a frame for {dst:02x?}");
        }
        // No line configuration, no group: the adapter's own and the broadcast address alone.
        let (lan, _) = held_port();
        assert!(!lan.for_adapter(&GROUP));
        assert!(lan.for_adapter(&[0xff; 6]) && lan.for_adapter(&DEFAULT_MAC.value()));
    }

    #[test]
    fn the_configured_address_and_groups_go_with_their_activation() {
        let (lan, _) = configured_port(reply(CONFIGURED, &[GROUP], 1));
        assert_eq!(lan.address(), CONFIGURED);
        lan.activations.borrow_mut()[0].ended = true;
        assert_eq!(lan.address(), DEFAULT_MAC.value(), "the line varied off: the adapter's own again");
        assert!(!lan.for_adapter(&GROUP));
        assert_eq!(&lan.mac_config()[mo::IN_USE..mo::IN_USE + 6], &DEFAULT_MAC.value());
    }

    /// A Deactivate of activation `id`, as the system sends it at vary-off.
    fn deactivate(b: &mut Bench, c: u32, id: u32) {
        let mut blk = vec![0u8; 0x0c];
        blk[0..4].copy_from_slice(&[0x00, 0x0c, 0x0a, 0xa4]);
        blk[8..12].copy_from_slice(&id.to_be_bytes());
        b.ring(c, &blk, &[], &[]).completed();
    }

    /// The activation id an Activate's op-end names.
    fn id_of(done: &Answer) -> u32 {
        let rec = done.record.as_ref().expect("the Activate's op-end");
        u32::from_be_bytes(rec[OFF_REPLY_BLOB..OFF_REPLY_BLOB + 4].try_into().unwrap())
    }

    #[test]
    fn a_second_activate_by_the_same_name_gets_its_own_answer() {
        // A line varied off and on names the same activate request (eaded8e983063280) twice;
        // the second answer must not be taken as the first's.
        let (mut b, c, port) = bench();
        let (_, first) = activate_mac(&mut b, c, 0, reply(CONFIGURED, &[], 1));
        assert_eq!(first.status, Some(STATUS_COMPLETED.value()));
        let (_, second) = activate_mac(&mut b, c, 0, reply(CONFIGURED, &[GROUP], 1));
        assert_eq!(second.status, Some(STATUS_COMPLETED.value()), "the second Activate answered");
        assert_eq!(id_of(&second), id_of(&first) + 1);
        assert_eq!(
            traced(&b, |l| l.contains(&format!("GetConfig answered for activation {:#010x}", id_of(&second)))).len(),
            1,
            "the answer names the second activation"
        );
        let p = port.borrow();
        assert_eq!((p.fetch.sent, p.fetch.answered, p.fetch.failed), (2, 2, 0));
        assert!(p.fetch.asked.is_empty(), "nothing is left waiting");
        assert!(p.for_adapter(&GROUP), "the second answer's configuration is the one in use");
        assert!(p.activations.borrow().iter().all(|a| a.held.is_none()), "no Activate is held");
    }

    #[test]
    fn vary_off_and_on_three_times_answers_every_activate_and_tells_a_mode_change() {
        let (mut b, c, port) = bench();
        let mut ids = Vec::new();
        let mut set = Vec::new();
        for (round, duplex) in [(0, 0), (1, 0), (2, 1)] {
            let mut r = reply(CONFIGURED, &[], duplex);
            r[off::SPEED] = duplex; // half at 10M, then full at 100M
            let (_, done) = activate_mac(&mut b, c, 0, r);
            assert_eq!(done.status, Some(STATUS_COMPLETED.value()), "vary-on {round}");
            let id = id_of(&done);
            assert_eq!(port.borrow().link_mode(), if duplex == 1 { (true, 100) } else { (false, 10) });
            ids.push(id);
            set.extend(traced(&b, |l| l.contains("the line's duplex and speed")));
            deactivate(&mut b, c, id);
            assert_eq!(port.borrow().link_mode(), (true, 10), "varied off: the default again");
        }
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 3);
        assert_eq!(port.borrow().fetch.answered, 3);
        assert_eq!(set.len(), 2, "once when set, once when changed: {set:?}");
        assert!(set[0].contains("are set: DUPLEX *HALF, LINESPEED 10M -- reported to the system as half duplex at 10 Mbps"), "{set:?}");
        assert!(
            set[1].contains("changed: DUPLEX *FULL, LINESPEED 100M (was DUPLEX *HALF, LINESPEED 10M) -- reported to the system as full duplex at 100 Mbps"),
            "{set:?}"
        );
        assert!(set.iter().all(|l| !l.starts_with(FAILED)), "informational, not a failure");
    }

    #[test]
    fn duplex_and_speed_are_reported_as_the_line_sets_them() {
        use super::super::counters::MAC_SPEED;
        // (duplex byte, speed byte) -> (full duplex, Mbps) reported.
        for ((d, s), want) in [
            ((0, 0), (false, 10)),
            ((1, 1), (true, 100)),
            ((0x0f, 0), (true, 10)),
            ((DUPLEX_AUTO.value(), SPEED_AUTO.value()), (true, MAC_SPEED.value())),
            ((0, SPEED_AUTO.value()), (false, 10)),
        ] {
            let mut r = reply([0; 6], &[], d);
            r[off::SPEED] = s;
            let (lan, _) = configured_port(r);
            assert_eq!(lan.link_mode(), want, "{d:#04x}/{s:#04x}");
            let m = lan.mac_config();
            assert_eq!((m[mo::DUPLEX_CONFIGURED], m[mo::SPEED_CONFIGURED]), (d, s), "configured, as set");
            assert_eq!((m[mo::DUPLEX_IN_USE], m[mo::SPEED_IN_USE]), (want.0 as u8, (want.1 == 100) as u8), "in use");
            let area = lan.mac_stats.area(lan.link_mode());
            assert_eq!(u16::from_be_bytes([area[0x4a], area[0x4b]]), want.1, "the statistics' speed");
            assert_eq!(area[0x4f], want.0 as u8, "the statistics' duplex");
            let report: std::collections::HashMap<_, _> = lan.report().into_iter().collect();
            assert_eq!((report["link_full_duplex"], report["link_speed_mbps"]), (want.0 as u64, want.1 as u64));
            let told: Vec<_> = lan.notes.lines().filter(|l| l.contains("the line's duplex and speed are set")).collect();
            assert_eq!(told.len(), 1, "{told:?}");
            assert_eq!(told[0].contains("the default for what the line does not name"), d == DUPLEX_AUTO.value() || s == SPEED_AUTO.value());
        }
        // No line configuration at all: full duplex at 10 Mbps.
        let (lan, _) = held_port();
        assert_eq!(lan.link_mode(), (true, 10));
        let report: std::collections::HashMap<_, _> = lan.report().into_iter().collect();
        assert_eq!(report["link_mode_named"], 0);
    }

    #[test]
    fn an_answer_for_an_activate_no_longer_held_is_not_taken() {
        let (mut lan, _) = held_port();
        let out = lan.tick(1);
        // The activation ends (its connection closed) before the system answers.
        lan.activations.borrow_mut()[0].ended = true;
        let wire12 = [0, 0, 0x80, 2, 0, 0, 0, 1, 0, 0, 0, 0];
        let r = reply(CONFIGURED, &[], 1);
        assert!(lan.config_taken(&Taken { conn: 1, step: 2, wire: &wire12, buffer: &out[0].buffer, ext: Some([0; 16]), reply: &r }));
        assert_eq!(lan.fetch.answered, 0);
        assert!(lan.notes.lines().any(|l| l.starts_with(FAILED) && l.contains("no longer waits for")));
        // And the next tick forgets the request.
        lan.tick(3);
        assert!(lan.fetch.asked.is_empty());
    }

    #[test]
    fn a_mac_activation_asks_once_and_one_not_held_asks_nothing() {
        let (mut lan, _) = configured_port(reply([0; 6], &[], 1));
        assert!(lan.tick(20).is_empty(), "asked once");
        assert_eq!(lan.config_deadline(), None);
        let log = ActivationLog::default();
        log.borrow_mut().push(Activation {
            id: 7,
            ended: false,
            protocol: PROTOCOL_ETHERNET,
            layer: LAYER_MAC,
            conn: Some(1),
            name: NAME_MAC.to_vec(),
            held: None,
        });
        let mut lan = LanIoa::new(log);
        assert!(lan.tick(1).is_empty());
    }
}
