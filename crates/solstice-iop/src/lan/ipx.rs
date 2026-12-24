//! IPX on the port: not supported, and never a halt.
//!
//! The IPX frame types are an IPX-assist task's: Ethernet II type `0x8137`, 802.3 SNAP
//! `000000/8137` on SAP AA, 802.2 to DSAP E0, and Novell's raw 802.3 (`FF FF` where the LLC
//! header would be).  The system hands that task's queue to the LLC layer with `0x0387`
//! [`IPX_QUEUE`].  This port runs no IPX-assist task, so:
//!
//! * an IPX frame from the wire goes nowhere: dropped, counted (`ipx_dropped`), and the
//!   first of each framing noted -- never passed up as unit data (the LLC layer never
//!   gives an Ethernet-II `0x8137` frame to SAP 00);
//! * a `0x0387` is answered as the LLC layer answers it (it takes the queue whatever
//!   runs behind it) and noted: nothing is ever put on that queue.
//!
//! The system does not get that far on its own: STRIPX looks for an IPX-assist port for the
//! line, finds none, activates nothing on the IOP and fails the circuit (CPFE059).  The
//! control connection refuses an Activate for a protocol the IOP has no task for
//! (`control::STATUS_ACTIVATE_REFUSED`), so a guest that does try gets no task to open.

use solstice_bus::declared::Declared;
use solstice_bus::ioa::{Command, Notes, Outcome, Reply};
use solstice_bus::ring::REPLY_BLOB_LEN;

use super::{FAILED, RESPONSE_CODE_BITS, STATUS_PORT_CLEAN};

/// IPX's Ethernet type, in Ethernet II and behind a SNAP header.
pub const IPX_ETHERTYPE: u16 = 0x8137;
/// IPX's 802.2 SAP.
pub const IPX_SAP: u8 = 0xe0;

/// `0x0387`: the system hands the LLC layer the IPX-assist task's queue (block `+8`, a u32
/// naming where the IPX frames go).  The port answers it unconditionally: it completes with
/// status 0 and the response block `{+0 0, +4 0, +8 0, +0x0a 0xc387, +0x0c u32 a word}`.
/// The system sends it only for an IPX-assist port, which it does not find.
pub const IPX_QUEUE: u16 = 0x0387;

/// Whether the port runs an IPX-assist task: it does not.
pub const IPX_ASSIST: Declared<bool> = Declared::new(
    false,
    "declared — no IPX-assist task runs on the port: IPX frames (Ethernet II 8137, SNAP 000000/8137, DSAP E0, raw 802.3 FF FF) are dropped, as the LLC layer drops what no registered task takes; STRIPX finds no IPX-assist port and fails before any IOP command",
);

/// The word the `0x0387` answer carries at its response block's `+0x0c`: not decoded.
pub const IPX_QUEUE_REPLY_WORD: Declared<u32> = Declared::new(
    0,
    "declared — the word at +0x0c of the 0x0387 response block (blob +8): not decoded, 0 here; the system never sends 0x0387 to this port (no IPX-assist port is found)",
);

/// The framings IPX travels in on Ethernet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpxFraming {
    /// Ethernet II, type `0x8137`.
    EthernetII,
    /// 802.3, LLC `AA AA 03`, SNAP `000000/8137`.
    Snap,
    /// 802.3, 802.2 to DSAP E0.
    Llc,
    /// 802.3 with no LLC header: the IPX checksum `FF FF` where DSAP/SSAP would be.
    Raw8023,
}

impl IpxFraming {
    pub const ALL: [IpxFraming; 4] = [IpxFraming::EthernetII, IpxFraming::Snap, IpxFraming::Llc, IpxFraming::Raw8023];

    pub fn describe(self) -> &'static str {
        match self {
            IpxFraming::EthernetII => "Ethernet II 8137",
            IpxFraming::Snap => "SNAP 000000/8137",
            IpxFraming::Llc => "802.2 DSAP E0",
            IpxFraming::Raw8023 => "raw 802.3 FF FF",
        }
    }

    /// Its place in a by-framing count: [`IpxFraming::ALL`]'s order.
    pub fn index(self) -> usize {
        self as usize
    }
}

/// The IPX framing `frame` is in, or `None` when it is not IPX.
pub fn ipx_framing(frame: &[u8]) -> Option<IpxFraming> {
    if frame.len() < 14 {
        return None;
    }
    let tl = u16::from_be_bytes([frame[12], frame[13]]);
    if tl >= 0x0600 {
        return (tl == IPX_ETHERTYPE).then_some(IpxFraming::EthernetII);
    }
    let llc = &frame[14..];
    if llc.len() >= 2 && llc[0] == 0xff && llc[1] == 0xff {
        return Some(IpxFraming::Raw8023);
    }
    if !llc.is_empty() && llc[0] == IPX_SAP {
        return Some(IpxFraming::Llc);
    }
    if llc.len() >= 8 && llc[0..3] == [0xaa, 0xaa, 0x03] && llc[3..6] == [0, 0, 0] && llc[6..8] == IPX_ETHERTYPE.to_be_bytes() {
        return Some(IpxFraming::Snap);
    }
    None
}

/// What the port has done with IPX.
#[derive(Debug, Default, Clone)]
pub struct Ipx {
    /// IPX frames from the wire, dropped, by framing.
    pub dropped: [u64; 4],
    /// `0x0387`s answered.
    pub queues: u32,
}

impl Ipx {
    pub fn dropped_total(&self) -> u64 {
        self.dropped.iter().sum()
    }

    /// Count one IPX frame dropped; the first of its framing says why (the rest are counted).
    pub fn drop_frame(&mut self, framing: IpxFraming) -> Option<String> {
        let n = &mut self.dropped[framing.index()];
        *n += 1;
        (*n == 1).then(|| {
            format!(
                "IPX frame ({}): the port runs no IPX-assist task, IPX is not supported -- dropped (further {} frames are counted, not noted)",
                framing.describe(),
                framing.describe()
            )
        })
    }

    /// `0x0387`, on any of the port's connections: answered as the LLC layer answers it.
    pub fn queue(&mut self, cmd: &Command<'_>, role: &str, notes: &mut Notes) -> Outcome {
        self.queues += 1;
        let queue = cmd.u32_at(0x08);
        notes.push(format!(
            "{FAILED}step {} 0x0387 on {role}: the system hands over an IPX-assist queue ({}); no IPX-assist task runs here, \
             so nothing is ever posted to it -- answered as the LLC layer answers it",
            cmd.step,
            queue.map(|q| format!("{q:#010x}")).unwrap_or_else(|| "block too short to name it".into())
        ));
        Outcome::CompleteWith { status: STATUS_PORT_CLEAN.value(), reply: Reply::Blob(queue_blob()) }
    }
}

/// The `0x0387` answer's reply blob: the response block's `+4` onward, `{+0 0, +4 0,
/// +6 0xc387, +8 u32 [`IPX_QUEUE_REPLY_WORD`]}`.
pub fn queue_blob() -> [u8; REPLY_BLOB_LEN] {
    let mut b = [0u8; REPLY_BLOB_LEN];
    b[0x06..0x08].copy_from_slice(&(IPX_QUEUE | RESPONSE_CODE_BITS.value()).to_be_bytes());
    b[0x08..0x0c].copy_from_slice(&IPX_QUEUE_REPLY_WORD.value().to_be_bytes());
    b
}

pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("LAN_IPX_ASSIST", format!("{}", IPX_ASSIST.value()), IPX_ASSIST.source),
        ("LAN_IPX_QUEUE_REPLY_WORD", format!("{:#010x}", IPX_QUEUE_REPLY_WORD.value()), IPX_QUEUE_REPLY_WORD.source),
    ]
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Ipx { dropped, queues });

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(tl: u16, rest: &[u8]) -> Vec<u8> {
        let mut f = vec![0xff; 6];
        f.extend_from_slice(&[2, 0, 0, 0, 0, 1]);
        f.extend_from_slice(&tl.to_be_bytes());
        f.extend_from_slice(rest);
        f
    }

    #[test]
    fn each_ipx_framing_is_told_apart() {
        assert_eq!(ipx_framing(&frame(0x8137, &[0xff, 0xff, 0, 30])), Some(IpxFraming::EthernetII));
        assert_eq!(ipx_framing(&frame(38, &[0xaa, 0xaa, 3, 0, 0, 0, 0x81, 0x37, 0xff, 0xff])), Some(IpxFraming::Snap));
        assert_eq!(ipx_framing(&frame(33, &[0xe0, 0xe0, 3, 0xff, 0xff])), Some(IpxFraming::Llc));
        assert_eq!(ipx_framing(&frame(30, &[0xff, 0xff, 0, 30])), Some(IpxFraming::Raw8023));
    }

    #[test]
    fn other_traffic_is_not_ipx() {
        assert_eq!(ipx_framing(&frame(0x0800, &[0x45; 20])), None);
        assert_eq!(ipx_framing(&frame(0x0806, &[0; 28])), None);
        assert_eq!(ipx_framing(&frame(38, &[0xaa, 0xaa, 3, 0, 0, 0, 0x08, 0x00])), None, "SNAP IPv4");
        assert_eq!(ipx_framing(&frame(3, &[0x04, 0x04, 0x03])), None, "SNA SAP 04");
        assert_eq!(ipx_framing(&frame(3, &[0xaa, 0xaa])), None, "a SNAP header cut short");
        assert_eq!(ipx_framing(&[0u8; 13]), None);
    }

    #[test]
    fn the_first_frame_of_each_framing_is_noted_the_rest_counted() {
        let mut ipx = Ipx::default();
        assert!(ipx.drop_frame(IpxFraming::EthernetII).is_some());
        assert!(ipx.drop_frame(IpxFraming::EthernetII).is_none());
        assert!(ipx.drop_frame(IpxFraming::Raw8023).is_some());
        assert_eq!(ipx.dropped, [2, 0, 0, 1]);
        assert_eq!(ipx.dropped_total(), 3);
    }

    /// A port on a fake wire with SAP 00 (the Ethernet-II type user) and SAP AA open.
    fn port_with_wire() -> (super::super::LanIoa, solstice_devices::FakePort) {
        use super::super::{ActivationLog, LanIoa, Sap, SapStats, SAP_TYPE_USER};
        let wire = solstice_devices::FakePort::new();
        let mut lan = LanIoa::new(ActivationLog::default()).with_wire(Box::new(wire.clone()));
        lan.saps.push(Sap { sap: SAP_TYPE_USER, kind: 1, flags: 0x0320, correlator: 5, conn: 8, stats: SapStats::default() });
        lan.saps.push(Sap { sap: 0xaa, kind: 1, flags: crate::lan::SAP_OWNS_UNIT_DATA, correlator: 3, conn: 8, stats: SapStats::default() });
        (lan, wire)
    }

    /// `rest` after an Ethernet header from 02:00:00:00:00:01 to the adapter.
    fn to_port(tl: u16, rest: &[u8]) -> Vec<u8> {
        let mut f = super::super::DEFAULT_MAC.value().to_vec();
        f.extend_from_slice(&[2, 0, 0, 0, 0, 1]);
        f.extend_from_slice(&tl.to_be_bytes());
        f.extend_from_slice(rest);
        f.resize(60, 0);
        f
    }

    #[test]
    fn ipx_frames_from_the_wire_are_dropped_and_counted_never_passed_up() {
        use solstice_bus::ioa::Ioa;
        let (mut lan, wire) = port_with_wire();
        let ipx = [0xff, 0xff, 0, 30, 0, 4];
        let mut snap = vec![0xaa, 0xaa, 3, 0, 0, 0, 0x81, 0x37];
        snap.extend_from_slice(&ipx);
        let mut llc = vec![0xe0, 0xe0, 3];
        llc.extend_from_slice(&ipx);
        // Two of each framing, broadcast and to the adapter.
        for _ in 0..2 {
            wire.deliver(to_port(IPX_ETHERTYPE, &ipx));
            wire.deliver(to_port(46, &snap));
            wire.deliver(to_port(46, &llc));
            wire.deliver(to_port(46, &ipx));
        }
        let mut b = to_port(IPX_ETHERTYPE, &ipx);
        b[0..6].copy_from_slice(&[0xff; 6]);
        wire.deliver(b);
        assert!(lan.tick(1).is_empty(), "nothing goes up");
        assert_eq!(lan.ipx.dropped, [3, 2, 2, 2]);
        assert_eq!((lan.frames_in, lan.frames_dropped, lan.rx_undelivered), (0, 9, 9));
        let noted: Vec<String> = lan.notes.lines().filter(|l| l.contains("IPX frame")).map(String::from).collect();
        assert_eq!(noted.len(), 4, "the first of each framing: {noted:?}");
        assert!(noted.iter().all(|l| l.starts_with(FAILED) || l.contains(FAILED)), "{noted:?}");
        let report = lan.report();
        assert!(report.contains(&("ipx_dropped", 9)), "{report:?}");
    }

    #[test]
    fn other_ethernet_ii_types_still_go_up_to_the_type_user() {
        use solstice_bus::ioa::Ioa;
        let (mut lan, wire) = port_with_wire();
        wire.deliver(to_port(0x88b5, &[0x11; 46]));
        assert_eq!(lan.tick(1).len(), 1);
        assert_eq!(lan.ipx.dropped_total(), 0);
    }

    #[test]
    fn the_queue_hand_over_is_answered_on_the_llc_data_connection_not_halted() {
        use super::super::{LanIoa, LAYER_LLC, LAYER_MAC, PROTOCOL_ETHERNET};
        use crate::control::{code, IopControlIoa, FIRST_ACTIVATION_ID};
        use crate::declarations::{Resource, Topology};
        use crate::testing::{block12, Bench, Shared};
        use solstice_bus::ipcf::ServiceSelector;
        use solstice_bus::ring::{OFF_REPLY_BLOB, OFF_REPLY_GATE, REPLY_GATE_VAL};

        let control = IopControlIoa::new(Topology::new(vec![Resource::storage(0xFFFF_FFFF, "6756", "", "")]));
        let lan = LanIoa::new(control.activations());
        let (control, _) = Shared::new(control);
        let (lan, port) = Shared::new(lan);
        let mut b = Bench::new(Box::new(control));
        b.bus.units[0].ioas.insert(0, Box::new(lan));
        b.bus.units[0].ioas.push(Box::new(solstice_bus::ioa::LastResortIoa));
        let c = b.open(ServiceSelector::IOP_CONTROL, 0x0001_c002);
        for layer in [LAYER_MAC, LAYER_LLC] {
            let mut d = vec![0u8; 0x14];
            d[0x0c] = PROTOCOL_ETHERNET;
            d[0x0d] = layer;
            b.ring(c, &block12(code::ACTIVATE, 0, 0), &d, &[]).completed();
        }
        let llc = b.open_to(ServiceSelector::new(0x20, 0x20), FIRST_ACTIVATION_ID + 1, 0x0001_c00a);
        let mut block = vec![0u8; 0x0c];
        block[0..2].copy_from_slice(&0x0cu16.to_be_bytes());
        block[2..4].copy_from_slice(&IPX_QUEUE.to_be_bytes());
        block[8..12].copy_from_slice(&0x1234_5678u32.to_be_bytes());
        let a = b.ring(llc, &block, &[], &[]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        let rec = a.record.expect("an op-end");
        assert_eq!(rec[OFF_REPLY_GATE], REPLY_GATE_VAL);
        assert_eq!(&rec[OFF_REPLY_BLOB..OFF_REPLY_BLOB + REPLY_BLOB_LEN], &queue_blob());
        assert!(!b.sink.events.iter().any(|e| matches!(e, solstice_bus::sink::Event::Halt(_))));
        assert_eq!(port.borrow().ipx.queues, 1);
    }

    #[test]
    fn the_queue_answer_names_its_command_with_the_response_bits() {
        let b = queue_blob();
        assert_eq!(&b[0..6], &[0; 6]);
        assert_eq!(&b[6..8], &[0xc3, 0x87]);
        assert_eq!(&b[8..12], &IPX_QUEUE_REPLY_WORD.value().to_be_bytes());
    }
}
