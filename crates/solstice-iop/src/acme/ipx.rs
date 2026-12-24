//! IPX on the 2617: carried as any SAP's unit data, never an IOP task of its own.
//!
//! The CISC system runs IPX itself.  STRIPX activates nothing on the IOP: an IPX circuit
//! registers the line's SAP for its frame type's unit data (`0x0c0f`) and sends and receives its
//! packets as `0x0d11`/`0x4d11`, as TCP/IP's frames go without the IP assist:
//!
//! * `FRAMETYPE(*ETHV2)`: Ethernet II type `0x8137` on SAP 00, the type user;
//! * `FRAMETYPE(*SNAP)`: 802.3 on SAP AA, the data the SNAP header `000000/8137` and the packet;
//! * `FRAMETYPE(*ETHNTW)`, Novell's raw 802.3 (`FF FF`, the IPX checksum, where the LLC header
//!   would be): the circuit registers the type user (SAP 00) and sends on SAP AA as `*SNAP` does.
//!   The adapter turns them into raw 802.3 both ways ([`RAW_8023`]): a raw frame from the wire goes
//!   up on the type user as Ethernet II `0x8137` would, and a send on SAP AA with the SNAP header
//!   `000000/8137` from a connection that holds the type user's unit data and not SAP AA's goes
//!   out raw.
//!
//! So the port takes an IPX frame as it takes any other ([`super::port::received`]), and counts
//! it by its framing ([`crate::lan::ipx::ipx_framing`], the RISC port's) for the run's report.
//! A raw 802.3 frame no connection takes on the type user is dropped, counted and the first
//! noted.  What the system asks of the IOP for an `*SSAP` circuit is not decoded: it fails
//! before the card sees a record.

use crate::lan::ipx::{ipx_framing, IpxFraming};
use solstice_bus::declared::Declared;

/// How the adapter carries Novell's raw 802.3 framing for the system, which has no record of
/// its own for it.
pub const RAW_8023: Declared<&str> = Declared::new(
    "a raw 802.3 IPX frame up on the type user (SAP 00) as Ethernet II 0x8137; SAP AA's SNAP 000000/8137 out raw from a connection holding the type user's unit data and not SAP AA's",
    "declared — V3R2's *ETHNTW circuit registers SAP 00, sends what *SNAP sends, and takes its packets only behind the type 0x8137; with this both ways two *ETHNTW circuits verify each other and the wire carries raw 802.3",
);

/// The SNAP header's last five bytes before an IPX packet: OUI `000000`, type `0x8137`.
pub const SNAP_IPX: [u8; 5] = [0, 0, 0, 0x81, 0x37];

/// A raw 802.3 IPX frame as the type user takes it: the Ethernet II frame with type `0x8137`
/// and the packet the length field bounds.  `None` for any other frame.
pub fn raw_as_type_user(frame: &[u8]) -> Option<Vec<u8>> {
    if ipx_framing(frame) != Some(IpxFraming::Raw8023) {
        return None;
    }
    let n = u16::from_be_bytes([frame[12], frame[13]]) as usize;
    let end = (14 + n).min(frame.len());
    Some([&frame[..12], &SNAP_IPX[3..], &frame[14..end]].concat())
}

/// The raw 802.3 frame from `dst` and `src` for the data of a SAP AA send, `000000/8137` and the
/// packet; `None` when the data is no IPX packet behind that header.
pub fn raw_out(dst: &[u8], src: &[u8; 6], data: &[u8]) -> Option<Vec<u8>> {
    let packet = data.strip_prefix(&SNAP_IPX[..])?;
    if packet.len() < 2 || packet[..2] != [0xff, 0xff] {
        return None;
    }
    Some([dst, &src[..], &(packet.len() as u16).to_be_bytes()[..], packet].concat())
}

/// What the port has done with IPX frames, by framing ([`IpxFraming::index`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcmeIpx {
    /// IPX frames from the wire that went up as unit data.
    pub up: [u64; 4],
    /// IPX frames the system sent.
    pub out: [u64; 4],
    /// Raw 802.3 IPX frames from the wire no connection took on the type user.
    pub dropped: u64,
}

impl AcmeIpx {
    /// Count `frame` up when it is IPX.
    pub fn received(&mut self, frame: &[u8]) {
        if let Some(f) = ipx_framing(frame) {
            self.up[f.index()] += 1;
        }
    }

    /// Count `frame` out when it is IPX.
    pub fn sent(&mut self, frame: &[u8]) {
        if let Some(f) = ipx_framing(frame) {
            self.out[f.index()] += 1;
        }
    }

    /// A raw 802.3 IPX frame nothing took: counted dropped; the first says why (the rest are
    /// counted).
    pub fn raw_dropped(&mut self, frame: &[u8], why: &str, step: u64) -> Option<String> {
        self.dropped += 1;
        (self.dropped == 1).then(|| {
            format!(
                "ACME| ! step {step} IPX frame (raw 802.3 FF FF), {} bytes: {why} -- dropped (further ones are counted, not noted)",
                frame.len()
            )
        })
    }

    pub fn up_total(&self) -> u64 {
        self.up.iter().sum()
    }

    pub fn out_total(&self) -> u64 {
        self.out.iter().sum()
    }
}

#[cfg(test)]
mod tests {
    use super::super::port::{received, AcmePort, AcmeSap, UpKind, UpOn};
    use super::*;

    const MAC: [u8; 6] = [0x02, 0x04, 0xac, 0x03, 0x32, 0x32];
    const PARTNER: [u8; 6] = [0x02, 0x04, 0xac, 0x05, 0x99, 0x01];
    /// An IPX header (checksum FFFF, length 30, an NLSP hello's packet type) and no data.
    const IPX: [u8; 30] = [
        0xff, 0xff, 0x00, 0x1e, 0x00, 0x04, 0x00, 0x00, 0xaa, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x04, 0x52, 0x00, 0x00, 0xaa, 0x01, 0x02, 0x04, 0xac,
        0x05, 0x99, 0x01, 0x04, 0x52,
    ];

    /// `rest` after an Ethernet header from the partner to `dst`, the length/type `tl`.
    fn frame(dst: [u8; 6], tl: u16, rest: &[u8]) -> Vec<u8> {
        [&dst[..], &PARTNER[..], &tl.to_be_bytes()[..], rest].concat()
    }

    fn ethernet_ii() -> Vec<u8> {
        frame(MAC, 0x8137, &IPX)
    }

    fn snap() -> Vec<u8> {
        let body = [&[0xaa, 0xaa, 0x03, 0, 0, 0, 0x81, 0x37][..], &IPX[..]].concat();
        frame(MAC, body.len() as u16, &body)
    }

    fn llc() -> Vec<u8> {
        let body = [&[0xe0, 0xe0, 0x03][..], &IPX[..]].concat();
        frame(MAC, body.len() as u16, &body)
    }

    fn raw() -> Vec<u8> {
        frame(MAC, IPX.len() as u16, &IPX)
    }

    /// SAPs 00, AA and E0 open on connection 5; `registered` of them registered for unit data on
    /// 7, as an IPX circuit's start registers its frame type's SAP.
    fn saps(registered: &[u8]) -> Vec<AcmeSap> {
        [0x00, 0xaa, 0xe0]
            .iter()
            .enumerate()
            .map(|(i, &sap)| {
                let r = registered.contains(&sap);
                AcmeSap { sap, kind: 1, flags: 0, correlator: 3 + i as u32, conn: 5, registered: if r { 0x20 } else { 0 }, reg_conn: if r { 7 } else { 0 } }
            })
            .collect()
    }

    #[test]
    fn each_framing_is_told_apart_as_the_risc_port_tells_it() {
        assert_eq!(ipx_framing(&ethernet_ii()), Some(IpxFraming::EthernetII));
        assert_eq!(ipx_framing(&snap()), Some(IpxFraming::Snap));
        assert_eq!(ipx_framing(&llc()), Some(IpxFraming::Llc));
        assert_eq!(ipx_framing(&raw()), Some(IpxFraming::Raw8023));
        assert_eq!(ipx_framing(&frame(MAC, 0x0800, &[0x45; 20])), None);
    }

    /// An `*ETHV2` circuit's frames go up on SAP 00's registered connection with the type
    /// field and the packet as the data; a `*SNAP` circuit's on SAP AA's with the SNAP header
    /// and the packet.  Never dropped, as the RISC port drops them.
    #[test]
    fn ipx_frames_go_up_as_unit_data_on_the_sap_their_circuit_registered() {
        let open = saps(&[0x00]);
        let (b, d, conn) = received(&ethernet_ii(), &open, &MAC).unwrap();
        assert_eq!((conn, &b[2..4], &b[8..12]), (7, &[0x4d, 0x11][..], &3u32.to_be_bytes()[..]));
        assert_eq!(d, [&[0x81, 0x37][..], &IPX[..]].concat());
        let open = saps(&[0xaa]);
        let (b, d, conn) = received(&snap(), &open, &MAC).unwrap();
        assert_eq!((conn, b[0x16], &b[8..12]), (7, 0xaa, &4u32.to_be_bytes()[..]));
        assert_eq!(d, [&[0, 0, 0, 0x81, 0x37][..], &IPX[..]].concat());
        // a broadcast (an NLSP hello, a RIP or SAP broadcast) is taken as well
        let mut b = ethernet_ii();
        b[..6].copy_from_slice(&[0xff; 6]);
        assert_eq!(received(&b, &saps(&[0x00]), &MAC).unwrap().2, 7);
        // with no circuit of that frame type, nothing takes it
        assert!(received(&snap(), &saps(&[0x00]), &MAC).is_err());
    }

    #[test]
    fn other_ethernet_ii_types_go_up_as_before() {
        let (_, d, conn) = received(&frame(MAC, 0x88b5, &[0x11; 46]), &saps(&[0x00]), &MAC).unwrap();
        assert_eq!((conn, &d[..2]), (7, &[0x88, 0xb5][..]));
    }

    #[test]
    fn the_port_counts_ipx_up_and_out_by_framing() {
        let mut p = AcmePort::new(MAC, 0);
        p.saps = saps(&[0x00, 0xaa]);
        p.receive(&ethernet_ii(), 1);
        p.receive(&snap(), 2);
        p.receive(&ethernet_ii(), 3);
        p.receive(&frame(MAC, 0x0800, &[0x45; 20]), 4);
        p.receive(&raw(), 5);
        assert_eq!(p.up.iter().filter(|u| u.kind == UpKind::UnitData && u.on == UpOn::Conn(7)).count(), 5);
        assert_eq!((p.ipx.up, p.ipx.dropped), ([2, 1, 0, 1], 0));
        let report = p.report();
        assert!(report.contains(&("ipx_up", 4)) && report.contains(&("ipx_raw_dropped", 0)), "{report:?}");
    }

    /// An `*ETHNTW` circuit holds the type user: a raw 802.3 frame goes up on it as Ethernet II
    /// `0x8137` would, the packet as long as the length field says (a short frame's padding is
    /// not the packet's).
    #[test]
    fn a_raw_802_3_frame_goes_up_on_the_type_user_as_type_8137() {
        let mut padded = raw();
        padded.extend_from_slice(&[0; 16]);
        let mut p = AcmePort::new(MAC, 0);
        p.saps = saps(&[0x00]);
        p.receive(&padded, 1);
        let u = &p.up[0];
        assert_eq!((u.on, u.kind), (UpOn::Conn(7), UpKind::UnitData));
        assert_eq!(&u.block[8..12], &3u32.to_be_bytes(), "SAP 00's correlator");
        assert_eq!(u.data, [&[0x81, 0x37][..], &IPX[..]].concat());
        assert_eq!(raw_as_type_user(&raw()), Some(ethernet_ii()));
        assert_eq!(raw_as_type_user(&snap()), None);
    }

    /// With no connection on the type user (a `*SNAP` circuit only) a raw frame is dropped,
    /// counted, the first noted.
    #[test]
    fn a_raw_802_3_frame_nothing_takes_is_dropped_and_counted() {
        let mut p = AcmePort::new(MAC, 0);
        p.saps = saps(&[0xaa]);
        p.receive(&raw(), 5);
        p.receive(&raw(), 6);
        assert!(p.up.is_empty());
        assert_eq!((p.ipx.dropped, p.counts.frames_discarded), (2, 2));
        let noted: Vec<&String> = p.notes.iter().filter(|l| l.contains("raw 802.3")).collect();
        assert_eq!(noted.len(), 1, "{noted:?}");
        assert!(p.report().contains(&("ipx_raw_dropped", 2)));
    }

    /// The RISC port refuses an Activate for a task it does not run (IPX's assist among them);
    /// the 2617 answers one for a program other than its LLC and MAC completed and starts
    /// nothing: no activation id, no configuration asked for, nothing to open.
    #[test]
    fn an_activate_of_a_program_the_port_does_not_run_starts_nothing() {
        use solstice_bus::ioa::{Command, Outcome};
        use solstice_bus::ipcf::ServiceSelector;
        let mut p = AcmePort::new(MAC, 0);
        let mut block = vec![0u8; 0x2c];
        block[0..4].copy_from_slice(&[0x00, 0x2c, 0x0a, 0xa3]);
        block[0x18..0x1c].copy_from_slice(&0xa140_0050u32.to_be_bytes());
        let cmd = Command { code: 0x0aa3, block: &block, data_out: &[0xc9; 16], conn: 2, selector: ServiceSelector::IOP_CONTROL, activation: 0, request_id: 1, step: 5 };
        assert!(matches!(p.activate(&cmd), Outcome::Complete { status } if status == super::super::port::ACTIVATED.value()));
        assert!(p.activation.is_none() && p.mac_activation.is_none() && p.up.is_empty());
        assert!(p.notes.iter().any(|l| l.contains("0xa1400050") && l.contains("no layer started")), "{:?}", p.notes);
    }

    #[test]
    fn the_systems_ipx_unit_data_goes_out_in_its_circuits_framing_and_is_counted() {
        use solstice_bus::ioa::{Command, Outcome};
        use solstice_bus::ipcf::ServiceSelector;
        use solstice_bus::cisc::CiscRequest;
        use solstice_bus::FlatMemory;
        let mut p = AcmePort::new(MAC, 0);
        p.link.mac = MAC;
        p.saps = saps(&[0x00, 0xaa]);
        // the system's records, as V3R2 sends an NLSP hello: on SAP 00 the type and the packet
        // (+4 the Ethernet-II count); on SAP AA to DSAP AA the SNAP header's last five bytes and
        // the packet (+0x18 the data length)
        let entry = |sap: u8, count: u16, dl: u16| {
            let mut e = vec![0u8; 0x1a];
            e[0..4].copy_from_slice(&[0x00, 0x1a, 0x0d, 0x11]);
            e[4..6].copy_from_slice(&count.to_be_bytes());
            e[8..12].copy_from_slice(&(0xe2c1_d700u32 | sap as u32).to_be_bytes());
            e[0x0c..0x12].copy_from_slice(&[0xff; 6]);
            e[0x12] = sap;
            e[0x18..0x1a].copy_from_slice(&dl.to_be_bytes());
            e
        };
        let send = |p: &mut AcmePort, block: &[u8], data: &[u8]| {
            let cmd = Command { code: 0x0d11, block, data_out: data, conn: 7, selector: ServiceSelector::new(0x80, 0x80), activation: 0, request_id: 1, step: 9 };
            let mut mem = FlatMemory::new();
            assert!(matches!(p.command(&cmd, &mut CiscRequest::data_in_over(&[], &mut mem)), Outcome::Complete { status: 0 }));
        };
        let ii = [&[0x81, 0x37][..], &IPX[..]].concat();
        send(&mut p, &entry(0x00, ii.len() as u16, 0), &ii);
        let sn = [&[0, 0, 0, 0x81, 0x37][..], &IPX[..]].concat();
        send(&mut p, &entry(0xaa, 0, sn.len() as u16), &sn);
        assert_eq!(p.tx.len(), 2);
        assert_eq!(&p.tx[0][..14], &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02, 0x04, 0xac, 0x03, 0x32, 0x32, 0x81, 0x37]);
        assert_eq!(&p.tx[0][14..], &IPX);
        assert_eq!(ipx_framing(&p.tx[1]), Some(IpxFraming::Snap));
        assert_eq!(&p.tx[1][12..22], &[0x00, 0x26, 0xaa, 0xaa, 0x03, 0, 0, 0, 0x81, 0x37]);
        assert_eq!((p.ipx.out, p.ipx.out_total()), ([1, 1, 0, 0], 2));
        // an *ETHNTW circuit's connection holds the type user alone: its SAP AA send goes out
        // raw, the length field the packet's; a *SNAP circuit's (SAP AA held) stays SNAP
        p.saps = saps(&[0x00]);
        send(&mut p, &entry(0xaa, 0, sn.len() as u16), &sn);
        assert_eq!(p.tx[2], [&[0xff; 6][..], &MAC[..], &(IPX.len() as u16).to_be_bytes()[..], &IPX[..]].concat());
        p.saps = saps(&[0xaa]);
        send(&mut p, &entry(0xaa, 0, sn.len() as u16), &sn);
        assert_eq!(ipx_framing(&p.tx[3]), Some(IpxFraming::Snap));
        // another connection's hold of the type user is not the sender's
        p.saps = saps(&[0x00]);
        p.saps[0].reg_conn = 9;
        send(&mut p, &entry(0xaa, 0, sn.len() as u16), &sn);
        assert_eq!(ipx_framing(&p.tx[4]), Some(IpxFraming::Snap));
        assert_eq!(p.ipx.out, [1, 3, 0, 1]);
    }

    #[test]
    fn raw_out_takes_only_an_ipx_packet_behind_the_snap_header() {
        let sn = [&SNAP_IPX[..], &IPX[..]].concat();
        assert_eq!(raw_out(&MAC, &PARTNER, &sn), Some(frame(MAC, IPX.len() as u16, &IPX)));
        assert_eq!(raw_out(&MAC, &PARTNER, &[&[0, 0, 0, 0x80, 0xf3][..], &IPX[..]].concat()), None);
        assert_eq!(raw_out(&MAC, &PARTNER, &[&SNAP_IPX[..], &[0x12, 0x34][..]].concat()), None);
    }
}
