//! The IOP's IP assist: its parameters (`0x0700`/`0x0701`), the system's interfaces
//! and its other address lists, and datagrams sent (`0x0720`) and received (`0x4720`).  The
//! ARP cache that resolves their next hops (`0x0710`/`0x0712`) is in `arp.rs`.
//!
//! Reference: RFC 894 (IP over Ethernet II) and RFC 1042 (IP over IEEE 802, the SNAP
//! header) for the two framings (docs/references.md).

use super::*;

/// The most interfaces (parameter `0x0309` entries) the IP assist keeps: 0x80 after the
/// parameter reset (parameter `0x00fe`/`0x00ff`), and no parameter changes it.  One more is
/// refused ([`PARAM_LIST_FULL`]).  The other address lists have their own bounds (see
/// [`AddressList`]).
pub const INTERFACE_MAX: Declared<usize> = Declared::new(
    0x80,
    "declared — the port keeps at most 0x80 entries on the 0x0309 list; one more is refused (0x3300700a); a line carries a handful of interfaces, far below the bound",
);

/// `0x0700`: set parameters.  Block `+4 u16` DATA-OUT length, `+6 u16` count; DATA-OUT
/// is that many `{u16 length, u16 type, value}`.  Answered with status 0, no data.
/// STRTCP sends 00ff, 0102-0105, 0201, 0301 = 1 (the IP assist on), 0302-0307 = 0, 0308 (0,
/// or 1 with IP forwarding on), 030d, 030e, 0501, 0502, 0601, 0602, 0106, then 0309 per
/// interface on the line, 030b `7f000001 ff000000` and one per `*VIRTUALIP` interface, then
/// 0x0310 `e0000001 ffffff00` alone; a second interface started later is one more 0x0309.  At
/// ENDTCP 0x030b `7f000001 00000000`.  A STRTCP after an ENDTCP (no vary-off between) sends
/// its whole list again: its leading 0x00ff resets every list, so naming the same 0x0309 again
/// is no duplicate.  The port passes datagrams through as they are, so it halts if asked to
/// fill checksums in (0x0302 IP header, 0x0304 ICMP, 0x0501 TCP, 0x0601 UDP).
///
/// The port takes the list in order and stops at the first parameter it refuses, answering
/// that parameter's error for the whole command.  Types it does not know it refuses
/// ([`PARAM_UNKNOWN`]); it knows [`param_known`].  The parameters before the refused one stay
/// set, and the command ends with the refusal's status and the blob `{+6 0xc700, +8 u16 the
/// refused parameter's offset in the list}` (the offset of the first parameter not taken)
/// ([`LanIoa::refuse`]).
pub const SET_PARAMETERS: u16 = 0x0700;
pub const CHECKSUM_FILL: [u16; 4] = [0x0302, 0x0304, 0x0501, 0x0601];
/// The parameter types the port takes in `0x0700` (0x00fe-0x0109 but 0x0100, 0x0101 and 0x0107,
/// which it refuses, and 0x0301-0x0310 but 0x030c; the booleans 0x0201, 0x0501, 0x0502,
/// 0x0601, 0x0602).  The port records those it does not act on and completes them; any other
/// type it refuses.
pub fn param_known(t: u16) -> bool {
    ((0x00fe..=0x0109).contains(&t) && !matches!(t, 0x0100 | 0x0101 | 0x0107))
        || ((0x0301..=0x0310).contains(&t) && t != 0x030c)
        || matches!(t, 0x0201 | 0x0501 | 0x0502 | 0x0601 | 0x0602)
}
/// See [`param_known`].
pub const PARAM_KNOWN: &str =
    "0x00fe-0x0109 but 0x0100, 0x0101, 0x0107; 0x0201, 0x0301-0x0310 but 0x030c, 0x0501, 0x0502, 0x0601, 0x0602";
/// `0x4720`: an IPv4 datagram received by the IP assist, IOP-originated to the Ethernet-II
/// type user's connection with the datagram (from its IP header, trimmed to its total
/// length) as its data.  Block: `+0 u16 0x0012, +2 u16 0x4720, +4 u16 the datagram's length,
/// +6 u16 its headers' length (IP, plus UDP's 8 or TCP's own; IP's alone for a fragment), +8
/// the local address it matched, +0x0c protocol, +0x0d count (1), +0x0e kind, +0x0f class,
/// +0x10 and +0x11 zero`.  Kinds: 0 the system's, 3 a fragment of one, 4 another host's to be
/// forwarded, 2 the same with TTL 0.  Classes (what the port writes, [`LanIoa::ip_assist_ip`];
/// no broadcast's class is in a capture): 0 a unicast frame's datagram for the system or to
/// be forwarded; 2 a unicast frame's IP broadcast, or a multicast group's datagram in any
/// frame; 3 a group frame's (MAC broadcast or multicast) IP broadcast.  The port sends one
/// datagram a record (count 1).
pub const IP_RECEIVED: Declared<u16> = Declared::new(
    0x4720,
    "required — the command halfword of a datagram the IP assist passes up on the type user's connection; declared — the class at +0x0f: 0 a unicast frame's datagram for the system, 3 an IP broadcast in a group frame, 2 an IP broadcast in a unicast frame or a multicast group's datagram",
);
pub const IP_RECEIVED_LEN: Declared<usize> = Declared::new(
    0x12,
    "required — the 0x4720 block is 0x12 bytes, its first halfword",
);

/// Parameter `0x0309`: one interface of the system's on this line, `{address, mask}`.  It is
/// a LIST, not a value -- one of five the IP assist keeps (see [`AddressList`]): one per
/// interface on the line at STRTCP, one more at STRTCPIFC, the address with a zero mask at
/// ENDTCPIFC/ENDTCP.  The IP assist answers ARP for these addresses, takes datagrams for them
/// and for their subnets' broadcasts.
///
/// The same address with the same mask again on 0x0309's list is what STRTCP after ENDTCP (no
/// vary-off between) sends, its whole list again, so the port answers that one and changes
/// nothing.  Every other refusal is answered (see [`SET_PARAMETERS`]).
pub const PARAM_INTERFACE: u16 = 0x0309;
/// Parameter `0x030a`: addresses the IP assist neither answers ARP for
/// nor takes datagrams for, nor passes up to be forwarded; an address added here leaves
/// 0x0309's list and one added there leaves this one.  The system's TCP/IP never sends it; the
/// service tools' LAN exerciser does.  The port keeps the list -- its bound, its refusals,
/// the move between the two lists -- and acts on it no further: an address listed here is
/// simply not one of the system's interfaces.
pub const PARAM_INTERFACE_OTHER: u16 = 0x030a;
/// Parameter `0x030b`: the system's other local addresses, `{address, mask}` -- loopback
/// (`7f000001 ff000000`) and each `*VIRTUALIP` interface.  The port keeps and checks the
/// list; it takes datagrams for the interfaces of 0x0309's list only, and answers ARP for
/// those alone.
pub const PARAM_LOCAL: u16 = 0x030b;
/// Parameter `0x030f`: subnets `{network, mask}` the IP assist answers ARP for with the
/// adapter's address (proxy ARP); the system sends it in place of 0x0309 for an interface
/// that names an associated local interface.  The port keeps and checks the list and does no
/// proxy ARP.
pub const PARAM_PROXY_ARP: u16 = 0x030f;
/// Parameter `0x0310`: the multicast groups the IP assist takes, `{group, non-zero}`
/// (`e0000001 ffffff00`, sent on its own after STRTCP's list).  The port keeps and checks the
/// list; it takes every multicast datagram the wire brings, listed or not.
pub const PARAM_GROUPS: u16 = 0x0310;
/// Parameter `0x0308`: IP datagram forwarding: 0 off, 1 on, 2 every unicast frame's datagram
/// up unclassified; other values are refused.  The port records the value and does not
/// forward: a datagram for another host is not the system's, whatever it is set to.
pub const PARAM_FORWARDING: u16 = 0x0308;
/// Parameters `0x00fe`/`0x00ff` (2-byte value, not read): the parameter reset:
/// every address list emptied, every flag to its default -- the IP assist and forwarding off.
/// STRTCP's list begins with 0x00ff.
pub const PARAM_RESET: [u16; 2] = [0x00fe, 0x00ff];

/// The IP assist's address lists, each `{address, mask}` entries set by its own parameter: a
/// non-zero mask adds (or, for 0x030b and 0x030f, replaces the entry of the same address), a
/// zero mask deletes.  The port refuses a value of another length ([`PARAM_BAD_LENGTH`]), an
/// add past the list's bound ([`PARAM_LIST_FULL`]), an address already listed
/// ([`PARAM_LISTED`], but 0x030b/0x030f) and the delete of one not listed
/// ([`PARAM_NOT_LISTED`]) (see [`LanIoa::refuse`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressList {
    /// 0x0309 ([`PARAM_INTERFACE`]): bound 0x80, value 8 or 12 bytes.
    Interfaces,
    /// 0x030a ([`PARAM_INTERFACE_OTHER`]): bound 0x80, 8 or 12 bytes.
    NotForwarded,
    /// 0x030b ([`PARAM_LOCAL`]): bound 0x100, 8 or 12 bytes.
    Local,
    /// 0x030f ([`PARAM_PROXY_ARP`]): bound 0x100, 8 bytes.
    ProxyArp,
    /// 0x0310 ([`PARAM_GROUPS`]): bound 0x20, 8 bytes.
    Groups,
}

impl AddressList {
    pub const ALL: [AddressList; 5] =
        [AddressList::Interfaces, AddressList::NotForwarded, AddressList::Local, AddressList::ProxyArp, AddressList::Groups];

    pub fn of(t: u16) -> Option<AddressList> {
        AddressList::ALL.into_iter().find(|l| l.param() == t)
    }

    pub fn param(self) -> u16 {
        match self {
            AddressList::Interfaces => PARAM_INTERFACE,
            AddressList::NotForwarded => PARAM_INTERFACE_OTHER,
            AddressList::Local => PARAM_LOCAL,
            AddressList::ProxyArp => PARAM_PROXY_ARP,
            AddressList::Groups => PARAM_GROUPS,
        }
    }

    /// The most entries the list holds.
    pub fn bound(self) -> usize {
        match self {
            AddressList::Interfaces => INTERFACE_MAX.value(),
            AddressList::NotForwarded => 0x80,
            AddressList::Local | AddressList::ProxyArp => 0x100,
            AddressList::Groups => 0x20,
        }
    }

    /// Whether a value of `len` bytes is taken (its first 8 bytes are the entry; the rest of a
    /// 12-byte value is not read).
    fn takes_len(self, len: usize) -> bool {
        match self {
            AddressList::ProxyArp | AddressList::Groups => len == 8,
            _ => len == 8 || len == 12,
        }
    }

    /// Whether an address listed already takes the new mask rather than being refused.
    fn replaces(self) -> bool {
        matches!(self, AddressList::Local | AddressList::ProxyArp)
    }

    fn index(self) -> usize {
        self as usize
    }

    fn describe(self) -> &'static str {
        match self {
            AddressList::Interfaces => "interface",
            AddressList::NotForwarded => "unforwarded address",
            AddressList::Local => "local address",
            AddressList::ProxyArp => "proxy-ARP subnet",
            AddressList::Groups => "multicast group",
        }
    }
}

/// Parameter `0x0301`: the IP assist on (1, STRTCP) or off (0): off ends it, as the last SAP
/// closing does.
pub const PARAM_IP_ASSIST: u16 = 0x0301;

/// The status of a parameter type the port does not decode, in `0x0700` and `0x0701`.
pub const PARAM_UNKNOWN: Declared<u32> = Declared::new(
    0x3300_7000,
    "declared — the port refuses a parameter type it does not decode with 0x33007000, in 0x0700 and 0x0701; the system sends only types the port decodes, so the status is never answered",
);
/// The refusals of an address-list parameter (see [`AddressList`]).  The system's lists are
/// well formed, but for the duplicate interface (see [`PARAM_INTERFACE`]).
pub const PARAM_BAD_LENGTH: Declared<u32> = Declared::new(
    0x3300_7001,
    "declared — the port refuses a parameter value of a length its type does not take (an address list's, 0x00fe/0x00ff's, 0x0308's) with 0x33007001; every 0x0700 the system sends is well formed, so the status is never answered",
);
pub const PARAM_LIST_FULL: Declared<u32> = Declared::new(
    0x3300_700a,
    "declared — the port refuses an add past an address list's bound with 0x3300700a; a line's addresses never reach a list's bound",
);
pub const PARAM_LISTED: Declared<u32> = Declared::new(
    0x3300_700c,
    "declared — the port refuses an add of an address already on 0x0309, 0x030a or 0x0310 with 0x3300700c; STRTCP's leading 0x00ff resets the lists before it names its addresses again, so it never adds one twice",
);
/// Parameter `0x0308` other than 0, 1 or 2.
pub const PARAM_BAD_VALUE: Declared<u32> = Declared::new(
    0x3300_7002,
    "declared — the port refuses parameter 0x0308 other than 0, 1 or 2 with 0x33007002; the system sends 0 or 1, so the status is never answered",
);
/// A `0x0700` that leaves the IP assist on with no interface: the assist is turned off.
pub const PARAM_NO_INTERFACE: Declared<u32> = Declared::new(
    0x3300_700b,
    "declared — the port turns the IP assist off and refuses a 0x0700 that leaves it on with no 0x0309 interface with 0x3300700b, naming offset 0; STRTCP names its interfaces in the 0x0700 that turns the assist on, so the status is never answered",
);
pub const PARAM_NOT_LISTED: Declared<u32> = Declared::new(
    0x3300_700d,
    "declared — the port refuses the delete of an address not on the list with 0x3300700d; the system deletes only addresses it added, so the status is never answered",
);
/// The status of a `0x0701` whose answer does not fit the DATA-IN the host offers.
pub const PARAM_NO_ROOM: Declared<u32> = Declared::new(
    0x3300_7009,
    "declared — the port refuses a 0x0701 whose next value does not fit the DATA-IN offered with 0x33007009, naming that parameter; the system does not send 0x0701",
);
/// The status of an IP-assist command while the assist is off: `0x0712`, `0x0720`.
pub const IP_ASSIST_OFF: Declared<u32> = Declared::new(
    0x3300_7006,
    "declared — the port refuses 0x0712 and 0x0720 with 0x33007006 while the IP assist is off, before any other check; the system drops a refused 0x0720 quietly",
);

/// `0x0701`: read parameters (the system does not send it).  Block 8 or 0x0c bytes:
/// `+4 u16` DATA-OUT bytes, `+6 u16` count, [`READ_ALL_PARAMETERS`] for every parameter it
/// decodes; DATA-OUT is that many u16 parameter types.  DATA-IN is the values, one
/// `{u16 value length, u16 type, value}` each, as `0x0700` sets them; the blob `{0xc701,
/// u16 the DATA-IN bytes}`.  A type it does not decode it refuses ([`PARAM_UNKNOWN`]), as it
/// refuses a value the DATA-IN has no room left for ([`PARAM_NO_ROOM`]); either names the
/// type in the blob's place of the bytes, and the port then fills no DATA-IN.  The port
/// answers from what the system set (the parameters, the address lists, the ARP timers) and
/// the defaults: a value never set is a zero halfword, an address list its
/// `{address, mask}` entries back to back (the entries as `0x0700` set them).
pub const READ_PARAMETERS: u16 = 0x0701;
pub const READ_ALL_PARAMETERS: u16 = 0xffff;

/// What the system can ask of the IP assist that the port does not model, which the operator is
/// told of once a run (a LAN event, made by the system), when the system first asks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unmodelled {
    /// Parameter `0x0308` non-zero: the port forwards nothing.
    Forwarding,
    /// A `0x030f` subnet: the port does no proxy ARP.
    ProxyArp,
    /// A `0x030a` address, or a `0x030b` one other than loopback (a virtual IP address): the port
    /// answers ARP and takes datagrams for the line's interfaces (`0x0309`) only.
    OtherLocal,
}

/// `0x0720`: send IPv4 datagrams (the IOP's IP assist: the IOP resolves the next
/// hop and frames them).  The block is descriptors of [`IP_SEND_ENTRY_LEN`] bytes, the
/// datagrams back to back in DATA-OUT.  Descriptor: `+0 u16 0x0014, +2 u16 0x0720, +4 u16 0,
/// +6 u16 the IP header's length, +8 u16 the rest of the datagram's, +0x0a flags (0x01 =
/// broadcast), +0x0b priority, +0x0c the next hop's IPv4 address, +0x10 the source address`.
pub const IP_SEND: u16 = 0x0720;
pub const IP_SEND_ENTRY_LEN: usize = 0x14;

/// How the IP assist frames IPv4 and ARP for a station (RFC 894 Ethernet II, RFC 1042 SNAP):
/// [`IpFraming::EthernetII`] is the SAP-00 type user's, [`IpFraming::Snap`] SAP AA's (802.3
/// with `AA AA 03`, OUI 000000 and the type).  The framing follows which of the two SAPs the
/// system has open (`0x0c0d`): a next hop is asked for in each open framing (hardware type 1
/// in Ethernet II, 6 in SNAP), a station's framing is the one its ARP came in, an ARP reply
/// goes the way the request came, and a broadcast or multicast datagram goes in each open
/// framing.  Received Ethernet II on SAP 00, and 802.3 UI to DSAP AA with SNAP type
/// 0800/0806, go to the IP assist when it is on; a datagram goes up as `0x4720` under the
/// receiving SAP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpFraming {
    EthernetII,
    Snap,
}

/// The SAP the IP assist's SNAP frames go on and come in on.
pub const SAP_SNAP: u8 = 0xaa;
/// The SNAP header after the 802.3 length: LLC `AA AA 03` (UI) and OUI 000000.
pub const SNAP_HEADER: Declared<[u8; 6]> = Declared::new(
    [0xaa, 0xaa, 0x03, 0x00, 0x00, 0x00],
    "required — the IP assist's SNAP header, LLC AA AA 03 and OUI 000000 (RFC 1042)",
);
/// The ARP hardware type of the IP assist's SNAP requests (Ethernet II's is 1).
pub const ARP_HARDWARE_SNAP: Declared<u16> = Declared::new(
    6,
    "required — the ARP hardware type the IP assist asks with in SNAP: 6, IEEE 802 networks (RFC 1042)",
);

impl IpFraming {
    /// The SAP whose frames these are.
    pub fn sap(self) -> u8 {
        match self {
            IpFraming::EthernetII => SAP_TYPE_USER,
            IpFraming::Snap => SAP_SNAP,
        }
    }
    /// The ARP hardware type the IP assist asks with: 1 Ethernet, 6 IEEE 802.
    pub fn arp_hardware(self) -> u16 {
        match self {
            IpFraming::EthernetII => 1,
            IpFraming::Snap => ARP_HARDWARE_SNAP.value(),
        }
    }
    pub(super) fn describe(self) -> &'static str {
        match self {
            IpFraming::EthernetII => "Ethernet II",
            IpFraming::Snap => "SNAP",
        }
    }
    /// A frame from `src` to `dst` carrying `payload` of type `ethertype` this way.
    pub fn frame(self, dst: [u8; 6], src: [u8; 6], ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut f = Vec::with_capacity(22 + payload.len());
        f.extend_from_slice(&dst);
        f.extend_from_slice(&src);
        if self == IpFraming::Snap {
            let h = SNAP_HEADER.value();
            f.extend_from_slice(&((h.len() + 2 + payload.len()) as u16).to_be_bytes());
            f.extend_from_slice(&h);
        }
        f.extend_from_slice(&ethertype.to_be_bytes());
        f.extend_from_slice(payload);
        f
    }
    /// A frame's framing, type and payload, if it is Ethernet II or 802.3 UI to DSAP AA
    /// with a SNAP header (the OUI not checked, as the LLC layer does not for IP and
    /// ARP).  An 802.3 payload ends at its length field; one whose length runs past the
    /// frame is not taken.
    pub fn parse(frame: &[u8]) -> Option<(IpFraming, u16, &[u8])> {
        let tl = u16::from_be_bytes([*frame.get(12)?, *frame.get(13)?]);
        if tl >= 0x0600 {
            return Some((IpFraming::EthernetII, tl, &frame[14..]));
        }
        let end = 14 + tl as usize;
        if tl < 8 || end > frame.len() || frame[14] != SAP_SNAP || frame[16] & 0xef != 0x03 {
            return None;
        }
        Some((IpFraming::Snap, u16::from_be_bytes([frame[20], frame[21]]), &frame[22..end]))
    }
}

/// One of the system's interfaces on the line: parameter `0x0309`'s `{address, mask}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interface {
    pub addr: [u8; 4],
    pub mask: [u8; 4],
}

impl Interface {
    /// The subnet's directed broadcast address, if the mask leaves one (not for /31 or /32).
    fn broadcast(&self) -> Option<[u8; 4]> {
        let b: [u8; 4] = std::array::from_fn(|i| self.addr[i] | !self.mask[i]);
        (u32::from_be_bytes(self.mask) < 0xffff_fffe).then_some(b)
    }

    /// Whether `a` is on this interface's subnet.
    fn reaches(&self, a: [u8; 4]) -> bool {
        (0..4).all(|i| a[i] & self.mask[i] == self.addr[i] & self.mask[i])
    }
}

/// The IP assist's state: the address lists and parameters the system set (`0x0700`), and the
/// ARP cache with the datagrams and `0x0710` commands waiting on it.  The port's commands and
/// the frames from the wire act on it through [`LanIoa`]'s methods here, which send and note what
/// it does.
#[derive(Default)]
pub(super) struct IpAssist {
    /// The system's interfaces on this line (parameter 0x0309), in the order added: the IP
    /// assist answers ARP for each and takes datagrams for each.
    pub(super) interfaces: Vec<Interface>,
    /// The LLC layer's other address lists (see [`AddressList`]): 0x030a's, 0x030b's,
    /// 0x030f's and 0x0310's, each in the order added.  Kept and checked for their refusals;
    /// nothing on the wire reads them.
    pub(super) not_forwarded: Vec<Interface>,
    pub(super) locals: Vec<Interface>,
    pub(super) proxied: Vec<Interface>,
    pub(super) groups: Vec<Interface>,
    /// Parameter 0x0301: the IP assist on.
    pub(super) assist: bool,
    /// Parameter 0x0308: datagram forwarding (see [`PARAM_FORWARDING`]); recorded, not acted on.
    pub(super) forwarding: u8,
    /// The ARP timers in effect (parameters 0x0102-0x0105, see [`PARAM_ARP_IDLE`]).
    pub arp_timers: ArpTimers,
    /// The other parameters' values as the system last set them, which `0x0701` reads back
    /// ([`READ_PARAMETERS`]); the parameter reset empties it.
    pub(super) params: HashMap<u16, Vec<u8>>,
    /// What the port does not model that the operator has been told of this run (see
    /// [`Unmodelled`]).
    pub(super) told_unmodelled: Vec<Unmodelled>,
    /// An IP-send found neither IP SAP open, and the trace has been told: told again only once
    /// an IP SAP has been open for one in between.
    pub(super) told_no_ip_sap: bool,
    /// The IP assist's ARP cache: address -> MAC (see [`ARP_CACHE_MAX`]).
    pub(super) arp: HashMap<[u8; 4], ArpEntry>,
    /// The next hops asked for and not answered, each with the datagrams waiting on it.
    pub(super) arp_pending: Vec<ArpPending>,
    /// `0x0710` commands parked on their address's answer; the op-ends due to the bus; the
    /// count their tickets are made from.
    pub(super) arp_asked: Vec<ArpAsked>,
    pub(super) arp_done: Vec<Completion>,
    pub(super) arp_tickets: u64,
    /// The connection the IP assist's traffic goes up on (the one that set it up).
    pub(super) ip_conn: Option<u32>,
}

impl IpAssist {
    /// The group MAC a datagram for next hop `hop` goes to: broadcast or IPv4 multicast.
    fn group_mac(&self, hop: [u8; 4]) -> Option<[u8; 6]> {
        if self.is_broadcast(hop) {
            return Some([0xff; 6]);
        }
        if hop[0] & 0xf0 == 0xe0 {
            return Some([0x01, 0x00, 0x5e, hop[1] & 0x7f, hop[2], hop[3]]);
        }
        None
    }

    /// Whether `a` is the limited broadcast or one of the interfaces' directed broadcasts.
    fn is_broadcast(&self, a: [u8; 4]) -> bool {
        a == [255; 4] || self.interfaces.iter().any(|i| i.broadcast() == Some(a))
    }

    /// Whether the IP assist runs: on (0x0301) and at least one interface listed (0x0309).
    pub(super) fn assist_running(&self) -> bool {
        self.assist && !self.interfaces.is_empty()
    }

    /// Whether `a` is one of the system's addresses on this line.
    pub(super) fn is_ours(&self, a: [u8; 4]) -> bool {
        self.interfaces.iter().any(|i| i.addr == a)
    }

    /// The system's address an ARP request for `hop` is sent from: the datagram's source when
    /// it is one of the system's addresses, else the interface whose subnet reaches `hop`,
    /// else the first interface added.
    pub(super) fn arp_source(&self, hop: [u8; 4], src: [u8; 4]) -> [u8; 4] {
        if self.is_ours(src) {
            return src;
        }
        self.interfaces
            .iter()
            .find(|i| i.reaches(hop))
            .or(self.interfaces.first())
            .map_or([0; 4], |i| i.addr)
    }

    /// Whether an ARP sender `sip` at `smac` may be in the cache: not a probe (0.0.0.0), not
    /// one of the system's own addresses, and a station a datagram can go to (a unicast MAC, an
    /// address that is no broadcast and no group).
    pub(super) fn learnable(&self, sip: [u8; 4], smac: [u8; 6]) -> bool {
        !(sip == [0; 4] || self.is_ours(sip) || smac[0] & 1 != 0 || self.is_broadcast(sip) || sip[0] & 0xf0 == 0xe0)
    }

    /// The value parameter `t` reads back as (see [`READ_PARAMETERS`]).
    fn parameter_value(&self, t: u16) -> Vec<u8> {
        let half = |v: u32| (v.min(0xffff) as u16).to_be_bytes().to_vec();
        if let Some(list) = AddressList::of(t) {
            let l = match list {
                AddressList::Interfaces => &self.interfaces,
                AddressList::NotForwarded => &self.not_forwarded,
                AddressList::Local => &self.locals,
                AddressList::ProxyArp => &self.proxied,
                AddressList::Groups => &self.groups,
            };
            return l.iter().flat_map(|e| e.addr.into_iter().chain(e.mask)).collect();
        }
        match t {
            PARAM_IP_ASSIST => half(self.assist as u32),
            PARAM_FORWARDING => half(self.forwarding as u32),
            PARAM_ARP_IDLE => half(self.arp_timers.idle / ARP_IDLE_UNIT.value()),
            PARAM_ARP_DELETE => half(self.arp_timers.delete as u32),
            PARAM_ARP_INTERVAL => half(self.arp_timers.interval),
            PARAM_ARP_RETRIES => half(self.arp_timers.retries),
            _ => self.params.get(&t).cloned().unwrap_or_else(|| half(0)),
        }
    }
}

impl LanIoa {
    /// The ways the IP assist asks for a next hop and sends a broadcast or multicast datagram:
    /// Ethernet II when SAP 00 is open, then SNAP too when SAP AA is; SNAP alone otherwise
    /// (see [`IpFraming`]).
    pub(super) fn ip_framings(&self) -> Vec<IpFraming> {
        let open = |sap: u8| self.saps.iter().any(|s| s.sap == sap);
        if !open(SAP_TYPE_USER) {
            return vec![IpFraming::Snap];
        }
        if open(SAP_SNAP) {
            vec![IpFraming::EthernetII, IpFraming::Snap]
        } else {
            vec![IpFraming::EthernetII]
        }
    }

    /// `0x0720`: frame each datagram for its next hop, asking for an unknown one.
    pub(super) fn send_ip(&mut self, cmd: &Command<'_>) -> Outcome {
        // The IP assist frames a datagram from an interface of the system's (0x0309) with the
        // assist on (0x0301).  Without them the LLC layer refuses the command before any other
        // check, sending nothing.
        if !self.ip.assist_running() {
            let why = format!(
                "IP-send while the IP assist is not running ({}): nothing sent",
                if self.ip.interfaces.is_empty() { "no interface: parameter 0x0309 named none" } else { "parameter 0x0301 is off" },
            );
            return self.refuse(cmd, IP_ASSIST_OFF.value(), Reply::Blob(response_blob(IP_SEND, [0, 0, 0])), why);
        }
        let len = cmd.block.len();
        if len == 0 || len % IP_SEND_ENTRY_LEN != 0 {
            return Outcome::Halt(format!("LAN| IP-send block of {len:#x} bytes is not whole descriptors: {}", cmd.dump()));
        }
        // It frames on SAP 00 (Ethernet II) or SAP AA (SNAP), whichever are open (see
        // IpFraming).  With neither it frames SNAP as if SAP AA were open (STRTCP opens the
        // SAPs first, so the system does not send this), and says so -- once, not for every
        // datagram, until an IP SAP is open again.
        if !self.saps.iter().any(|s| s.sap == SAP_TYPE_USER || s.sap == SAP_SNAP) {
            if !self.ip.told_no_ip_sap {
                self.ip.told_no_ip_sap = true;
                self.notes.push(format!(
                    "{FAILED}step {} IP-send with neither SAP 00 (Ethernet II) nor SAP AA (SNAP) open: no IP SAP was open; framed as SNAP, SAP AA's path, as the LLC layer frames it unchecked (told once until an IP SAP opens)",
                    cmd.step
                ));
            }
        } else {
            self.ip.told_no_ip_sap = false;
        }
        self.ip.ip_conn.get_or_insert(cmd.conn);
        let mut data = cmd.data_out;
        for e in cmd.block.chunks(IP_SEND_ENTRY_LEN) {
            let n = u16::from_be_bytes([e[6], e[7]]) as usize + u16::from_be_bytes([e[8], e[9]]) as usize;
            let broadcast = e[0x0a] & 0x01 != 0;
            if data.len() < n || n < 20 {
                return Outcome::Halt(format!("LAN| IP-send descriptor asks {n:#x} bytes of {:#x}: {}", data.len(), cmd.dump()));
            }
            let hop = [e[0x0c], e[0x0d], e[0x0e], e[0x0f]];
            let src = [e[0x10], e[0x11], e[0x12], e[0x13]];
            let (dgram, rest) = data.split_at(n);
            data = rest;
            let group = if broadcast { Some([0xff; 6]) } else { self.ip.group_mac(hop) };
            if let Some(dst) = group {
                for f in self.ip_framings() {
                    let frame = f.frame(dst, self.address(), 0x0800, dgram);
                    self.transmit(&frame, cmd.step, &format!("IPv4 {} bytes via {} ({})", n, fmt_ip(hop), f.describe()));
                }
            } else if let Some(e) = self.arp_lookup(hop, cmd.step) {
                let frame = e.framing.frame(e.mac, self.address(), 0x0800, dgram);
                self.transmit(&frame, cmd.step, &format!("IPv4 {} bytes via {} ({})", n, fmt_ip(hop), e.framing.describe()));
            } else {
                let from = self.ip.arp_source(hop, src);
                self.arp_hold(hop, from, dgram.to_vec(), cmd.step);
            }
        }
        Outcome::Complete { status: STATUS_PORT_CLEAN.value() }
    }

    /// A frame the IP assist looks at (IPv4 or ARP on its SAP): the SAP counts it received,
    /// its bytes from the type field (Ethernet II) or after the LLC header (SNAP), counted
    /// before deciding what to do with it.
    pub(super) fn assisted_frame(&mut self, framing: IpFraming, frame: &[u8]) {
        let n = match framing {
            IpFraming::EthernetII => frame.len().saturating_sub(12),
            IpFraming::Snap => {
                let tl = u16::from_be_bytes([frame[12], frame[13]]) as usize;
                tl.min(frame.len().saturating_sub(14)).saturating_sub(3)
            }
        };
        self.sap_count(framing.sap(), SapCounter::FramesReceived, 1);
        self.sap_count(framing.sap(), SapCounter::BytesReceived, n as u32);
    }

    /// An IPv4 datagram `d` from the wire, come `framing` in a frame to a group address
    /// (`group`: MAC broadcast or multicast) or to the adapter's own, in the IP assist: the
    /// record that carries it up under the receiving SAP, if it is for the system.  It is the
    /// wire's: a datagram whose header does not hold together is dropped, never read past.
    pub(super) fn ip_assist_ip(&mut self, framing: IpFraming, group: bool, d: &[u8]) -> Taken {
        let Some(first) = self.ip.interfaces.first().map(|i| i.addr) else {
            let th = self.thresholds;
            self.port_stats.discard(&th);
            return Taken::Dropped(None);
        };
        // A datagram longer than a 1514-byte frame carries (1500 bytes) is not the adapter's:
        // never read, never composed into a record.
        if d.len() > MAX_FRAME - 14 {
            return Taken::Dropped(Some(format!("a {}-byte datagram, longer than the adapter's {MAX_FRAME}-byte frame carries", d.len())));
        }
        // A version other than 4, or a header shorter than 20 bytes, is a header error and a
        // discard on the SAP, as the LLC layer counts it.
        if d.len() < 20 || d[0] >> 4 != 4 || d[0] & 0x0f < 5 {
            self.mib.ip.in_hdr_error();
            self.sap_count(framing.sap(), SapCounter::FramesDiscarded, 1);
            return Taken::Dropped(Some(format!(
                "an IPv4 frame with {} bytes of datagram, version {} and a {}-byte header",
                d.len(),
                d.first().map_or(0, |b| b >> 4),
                d.first().map_or(0, |b| (b & 0x0f) * 4)
            )));
        }
        let ihl = ((d[0] & 0x0f) as usize) * 4;
        let total = u16::from_be_bytes([d[2], d[3]]) as usize;
        if ihl < 20 || total < 20 || total < ihl || total > d.len() {
            return Taken::Dropped(Some(format!(
                "an IPv4 datagram whose header is {ihl} bytes and total length {total}, in {} bytes of frame",
                d.len()
            )));
        }
        let d = &d[..total];
        let dst = [d[16], d[17], d[18], d[19]];
        let multicast = dst[0] & 0xf0 == 0xe0;
        let bcast = self.ip.is_broadcast(dst) || multicast;
        // The local address the datagram matched: its destination when that is one of the
        // system's, the interface whose directed broadcast it is, else (the limited broadcast,
        // a multicast group) the first interface added.
        let local = if self.ip.is_ours(dst) {
            dst
        } else if bcast {
            self.ip.interfaces.iter().find(|i| i.broadcast() == Some(dst)).map_or(first, |i| i.addr)
        } else {
            return Taken::NotOurs;
        };
        let proto = d[9];
        let fragment = u16::from_be_bytes([d[6], d[7]]) & 0x3fff != 0;
        let headers = if fragment {
            ihl
        } else {
            match proto {
                17 => ihl + 8,
                6 if d.len() >= ihl + 13 => ihl + ((d[ihl + 12] >> 4) as usize) * 4,
                _ => ihl,
            }
        };
        let mut b = vec![0u8; IP_RECEIVED_LEN.value()];
        b[0x00..0x02].copy_from_slice(&(IP_RECEIVED_LEN.value() as u16).to_be_bytes());
        b[0x02..0x04].copy_from_slice(&IP_RECEIVED.value().to_be_bytes());
        b[0x04..0x06].copy_from_slice(&(total as u16).to_be_bytes());
        b[0x06..0x08].copy_from_slice(&(headers.min(total) as u16).to_be_bytes());
        b[0x08..0x0c].copy_from_slice(&local);
        b[0x0c] = proto;
        b[0x0d] = 1;
        b[0x0e] = if fragment { 3 } else { 0 };
        // The class (see [`IP_RECEIVED`]): a group frame's IP broadcast is 3, any other
        // broadcast or a multicast group's datagram 2, a unicast datagram 0.
        b[0x0f] = match (bcast, multicast, group) {
            (false, _, _) => 0,
            (true, false, true) => 3,
            _ => 2,
        };
        let Some(conn) = self.saps.iter().find(|s| s.sap == framing.sap()).map(|s| s.conn).or(self.ip.ip_conn) else {
            self.sap_count(framing.sap(), SapCounter::FramesDiscarded, 1);
            return Taken::Dropped(None);
        };
        let src = [d[12], d[13], d[14], d[15]];
        let why = format!("IPv4 {total} bytes protocol {proto} from {} to {} ({})", fmt_ip(src), fmt_ip(dst), framing.describe());
        Taken::Up(up_record(&b, d, conn, why))
    }

    /// The IP assist ends: the system's address, the ARP cache, the datagrams held for an
    /// address and the connection its traffic went up on are forgotten, so nothing answers
    /// for the system once its line or its IP assist is gone.  `at` heads the note.
    pub(super) fn end_ip_assist(&mut self, at: &str, why: &str) {
        if self.ip.interfaces.is_empty()
            && !self.ip.assist
            && self.ip.ip_conn.is_none()
            && self.ip.arp.is_empty()
            && self.ip.arp_pending.is_empty()
            && self.ip.arp_asked.is_empty()
        {
            return;
        }
        let held: usize = self.ip.arp_pending.iter().map(|p| p.held.len()).sum();
        self.frames_dropped += held as u64;
        self.notes.push(format!(
            "{FAILED}{at} IP assist ended ({why}): addresses {} forgotten, {} ARP entries, {held} held datagrams dropped",
            if self.ip.interfaces.is_empty() {
                "none".to_string()
            } else {
                self.ip.interfaces.iter().map(|i| fmt_ip(i.addr)).collect::<Vec<_>>().join(", ")
            },
            self.ip.arp.len()
        ));
        // The LLC layer frees its table so: a pending entry's commands
        // complete unresolved.
        for a in std::mem::take(&mut self.ip.arp_asked) {
            self.arp_cache_give_up(a, at, "the IP assist ended");
        }
        self.ip.interfaces.clear();
        self.ip.assist = false;
        self.ip.arp.clear();
        self.ip.arp_pending.clear();
        self.ip.ip_conn = None;
    }

    /// `0x0700`.  The list is taken in order into a copy of the port's state; a parameter
    /// the LLC layer refuses ends the list there, and what was taken before it becomes the
    /// port's.  What the port does not do (checksums filled in) halts and changes nothing.
    pub(super) fn set_parameters(&mut self, cmd: &Command<'_>) -> Outcome {
        let len = cmd.u16_at(4).unwrap_or(0) as usize;
        let count = cmd.u16_at(6).unwrap_or(0) as usize;
        if len == 0 || count == 0 || cmd.data_out.len() < len {
            return Outcome::Halt(format!("LAN| set-parameters block not as decoded: {}", cmd.dump()));
        }
        let d = &cmd.data_out[..len];
        let (mut at, mut seen, mut changes) = (0usize, Vec::new(), Vec::new());
        let mut lists: [Vec<Interface>; 5] = [
            self.ip.interfaces.clone(),
            self.ip.not_forwarded.clone(),
            self.ip.locals.clone(),
            self.ip.proxied.clone(),
            self.ip.groups.clone(),
        ];
        let (mut assist, mut assist_set, mut forwarding) = (self.ip.assist, false, self.ip.forwarding);
        let (mut timers, mut params) = (self.ip.arp_timers, self.ip.params.clone());
        let mut interface_added = false;
        // The first refusal: its status, the offset of the parameter refused, and why.
        let mut refused: Option<(u32, usize, String)> = None;
        for _ in 0..count {
            if at + 4 > d.len() {
                return Outcome::Halt(format!("LAN| set-parameters list runs short: {}", cmd.dump()));
            }
            let l = u16::from_be_bytes([d[at], d[at + 1]]) as usize;
            let t = u16::from_be_bytes([d[at + 2], d[at + 3]]);
            if at + 4 + l > d.len() {
                return Outcome::Halt(format!("LAN| set-parameters value of {t:#06x} runs short: {}", cmd.dump()));
            }
            let v = &d[at + 4..at + 4 + l];
            if !param_known(t) {
                let why = format!("parameter {t:#06x} is not one the LLC layer decodes ({PARAM_KNOWN})");
                refused = Some((PARAM_UNKNOWN.value(), at, why));
                break;
            }
            if CHECKSUM_FILL.contains(&t) && v.iter().any(|b| *b != 0) {
                return Outcome::Halt(format!(
                    "LAN| set-parameters asks the IOP to fill checksums in ({t:#06x}), which this port does not do: {}",
                    cmd.dump()
                ));
            }
            if PARAM_RESET.contains(&t) {
                if l != 2 {
                    refused = Some((PARAM_BAD_LENGTH.value(), at, format!("parameter {t:#06x} of {l} bytes; the port takes 2")));
                    break;
                }
                lists.iter_mut().for_each(Vec::clear);
                params.clear();
                (assist, assist_set, forwarding) = (false, true, 0);
                changes.push(format!("parameter {t:#06x}: every address list emptied, the IP assist and forwarding off"));
            }
            if let Some(list) = AddressList::of(t) {
                match Self::list_parameter(&mut lists, list, v) {
                    Ok(change) => changes.push(change),
                    Err((status, why)) => {
                        refused = Some((status, at, why));
                        break;
                    }
                }
                interface_added |= list == AddressList::Interfaces && v[4..8] != [0; 4];
            }
            if t == PARAM_FORWARDING {
                // A halfword 0, 1 or 2.
                match (l, v.get(..2).map(|h| u16::from_be_bytes([h[0], h[1]]))) {
                    (2, Some(f @ 0..=2)) => forwarding = f as u8,
                    (2, Some(f)) => {
                        refused = Some((PARAM_BAD_VALUE.value(), at, format!("parameter 0x0308 = {f}; the port takes 0, 1 or 2")));
                        break;
                    }
                    _ => {
                        refused = Some((PARAM_BAD_LENGTH.value(), at, format!("parameter 0x0308 of {l} bytes; the port takes 2")));
                        break;
                    }
                }
            }
            if t == PARAM_IP_ASSIST && !v.is_empty() {
                assist = v.iter().any(|b| *b != 0);
                assist_set = true;
            }
            // The ARP timers: the value's last four bytes at most, big-endian.
            let n = v.iter().skip(v.len().saturating_sub(4)).fold(0u32, |a, b| a << 8 | *b as u32);
            match t {
                PARAM_ARP_IDLE => timers.idle = n.saturating_mul(ARP_IDLE_UNIT.value()),
                PARAM_ARP_DELETE => timers.delete = n == 1,
                PARAM_ARP_INTERVAL => timers.interval = n,
                PARAM_ARP_RETRIES => timers.retries = n,
                _ if AddressList::of(t).is_none() && !PARAM_RESET.contains(&t) => {
                    params.insert(t, v.to_vec());
                }
                _ => {}
            }
            seen.push(format!("{t:04x}={}", hex(v)));
            at += 4 + l;
        }
        // Checked once the whole list is taken: the assist left on with no interface is
        // turned off, and the command refused (offset 0).
        if refused.is_none() && assist && lists[AddressList::Interfaces.index()].is_empty() {
            assist = false;
            assist_set = true;
            refused = Some((PARAM_NO_INTERFACE.value(), 0, "the IP assist is left on with no interface: turned off".into()));
        }
        if !seen.is_empty() {
            self.notes.push(format!("LAN| step {} parameters set: {}", cmd.step, seen.join(" ")));
        }
        for c in &changes {
            self.notes.push(format!("LAN| step {} {c}", cmd.step));
        }
        let was = self.ip.assist;
        let [interfaces, not_forwarded, locals, proxied, groups] = lists;
        (self.ip.interfaces, self.ip.not_forwarded, self.ip.locals, self.ip.proxied, self.ip.groups) =
            (interfaces, not_forwarded, locals, proxied, groups);
        self.ip.assist = assist;
        self.ip.forwarding = forwarding;
        (self.ip.arp_timers, self.ip.params) = (timers, params);
        self.tell_unmodelled(cmd.step);
        if interface_added || (assist_set && assist) {
            self.ip.ip_conn = Some(cmd.conn);
        }
        if assist_set && !assist && (was || !self.ip.interfaces.is_empty()) {
            self.end_ip_assist(&format!("step {}", cmd.step), "parameter 0x0301 turned it off");
        }
        // The LLC layer answers {status, 0, 0, 0xC700, 0} (the last, the refused
        // parameter's offset in the list on an error); the system checks for 0xC700.
        if let Some((status, off, why)) = refused {
            let blob = Reply::Blob(response_blob(SET_PARAMETERS, [off as u16, 0, 0]));
            return self.refuse(cmd, status, blob, format!("set-parameters: {why} (at offset {off:#x})"));
        }
        Outcome::CompleteWith { status: STATUS_PORT_CLEAN.value(), reply: Reply::Blob(response_blob(SET_PARAMETERS, [0, 0, 0])) }
    }

    /// One address-list parameter (`list`'s, value `v`) applied to `lists`: what changed, or
    /// why the LLC layer refuses it (see [`AddressList`]).
    fn list_parameter(lists: &mut [Vec<Interface>; 5], list: AddressList, v: &[u8]) -> Result<String, (u32, String)> {
        let t = list.param();
        if !list.takes_len(v.len()) {
            return Err((PARAM_BAD_LENGTH.value(), format!(
                "parameter {t:#06x} of {} bytes; the LLC layer takes {}",
                v.len(),
                if list.takes_len(12) { "8 or 12" } else { "8" }
            )));
        }
        let e = Interface { addr: [v[0], v[1], v[2], v[3]], mask: [v[4], v[5], v[6], v[7]] };
        let what = list.describe();
        let k = list.index();
        let listed = lists[k].iter().position(|x| x.addr == e.addr);
        if e.mask == [0; 4] {
            let Some(at) = listed else {
                return Err((PARAM_NOT_LISTED.value(), format!(
                    "parameter {t:#06x} deletes {}, which is not an {what} it holds; the LLC layer refuses it",
                    fmt_ip(e.addr)
                )));
            };
            lists[k].remove(at);
            return Ok(format!("{what} {} deleted ({t:#06x})", fmt_ip(e.addr)));
        }
        match listed {
            Some(at) if list.replaces() => {
                let old = std::mem::replace(&mut lists[k][at], e);
                Ok(format!("{what} {} mask {} -> {} ({t:#06x})", fmt_ip(e.addr), fmt_ip(old.mask), fmt_ip(e.mask)))
            }
            // The same address with the same mask again.  An address listed already is
            // refused (0x3300700c), but this is what the system sends: ENDTCP deletes only
            // 0x030b's loopback entry, and the next STRTCP -- no vary-off between -- sends its
            // whole list again, this 0x0309 in it.  So it is answered and changes nothing.
            Some(at) if lists[k][at].mask == e.mask => {
                Ok(format!("{what} {} named again with its mask (STRTCP after ENDTCP): nothing to change", fmt_ip(e.addr)))
            }
            _ if lists[k].len() >= list.bound() => Err((PARAM_LIST_FULL.value(), format!(
                "parameter {t:#06x} adds {} to {} entries, the most its list holds; the LLC layer refuses it",
                fmt_ip(e.addr),
                lists[k].len()
            ))),
            Some(at) => Err((PARAM_LISTED.value(), format!(
                "parameter {t:#06x} adds {} with mask {}, which is already an {what} with mask {}; the LLC layer refuses it",
                fmt_ip(e.addr),
                fmt_ip(e.mask),
                fmt_ip(lists[k][at].mask)
            ))),
            None => {
                // An address added to 0x0309's list leaves 0x030a's, and the other way.
                let other = match list {
                    AddressList::Interfaces => Some(AddressList::NotForwarded),
                    AddressList::NotForwarded => Some(AddressList::Interfaces),
                    _ => None,
                };
                let mut moved = String::new();
                if let Some(o) = other {
                    let n = lists[o.index()].len();
                    lists[o.index()].retain(|x| x.addr != e.addr);
                    if lists[o.index()].len() != n {
                        moved = format!(", leaving the {} list", o.describe());
                    }
                }
                lists[k].push(e);
                Ok(format!("{what} {}/{} added ({t:#06x}){moved}", fmt_ip(e.addr), fmt_ip(e.mask)))
            }
        }
    }

    /// Tell the operator, once a run each, what the system has asked of the IP assist that the
    /// port does not model ([`Unmodelled`]): a [`FAILED`] line the system makes a LAN event.
    fn tell_unmodelled(&mut self, step: u64) {
        let nets = |l: &[Interface]| l.iter().map(|e| format!("{}/{}", fmt_ip(e.addr), fmt_ip(e.mask))).collect::<Vec<_>>().join(", ");
        let others: Vec<Interface> =
            self.ip.not_forwarded.iter().chain(self.ip.locals.iter().filter(|e| e.addr[0] != 127)).copied().collect();
        let mut lines = Vec::new();
        if self.ip.forwarding != 0 {
            lines.push((Unmodelled::Forwarding, format!(
                "IP forwarding was turned on (parameter 0x0308 = {}): the LAN port does not model forwarding; datagrams for other hosts are dropped",
                self.ip.forwarding
            )));
        }
        if !self.ip.proxied.is_empty() {
            lines.push((Unmodelled::ProxyArp, format!(
                "a proxy-ARP list was set (parameter 0x030f: {}): the LAN port does not model proxy ARP; it answers ARP only for the system's interfaces on the line",
                nets(&self.ip.proxied)
            )));
        }
        if !others.is_empty() {
            lines.push((Unmodelled::OtherLocal, format!(
                "other local addresses were named (parameters 0x030a/0x030b: {}): the LAN port does not model them; it answers ARP and takes datagrams only for the line's interfaces (parameter 0x0309)",
                nets(&others)
            )));
        }
        for (kind, line) in lines {
            if !self.ip.told_unmodelled.contains(&kind) {
                self.ip.told_unmodelled.push(kind);
                self.notes.push(format!("{FAILED}step {step} {line}"));
            }
        }
    }

    /// `0x0701` (see [`READ_PARAMETERS`]).
    pub(super) fn read_parameters(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        let len = cmd.u16_at(4).unwrap_or(0) as usize;
        let count = cmd.u16_at(6).unwrap_or(0);
        if !matches!(cmd.block.len(), 8 | 0x0c) {
            return Outcome::Halt(format!("LAN| read-parameters block not as decoded: {}", cmd.dump()));
        }
        let types: Vec<u16> = if count == READ_ALL_PARAMETERS {
            (0..=0xffffu16).filter(|t| param_known(*t)).collect()
        } else {
            let n = count as usize * 2;
            if len < n || cmd.data_out.len() < n {
                return Outcome::Halt(format!(
                    "LAN| read-parameters names {count} types in {len:#x} bytes of DATA-OUT ({:#x} sent): {}",
                    cmd.data_out.len(),
                    cmd.dump()
                ));
            }
            cmd.data_out[..n].chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect()
        };
        let room = data_in.capacity();
        let mut out = Vec::new();
        for t in types {
            let blob = Reply::Blob(response_blob(READ_PARAMETERS, [t, 0, 0]));
            if !param_known(t) {
                let why = format!("read-parameters: parameter {t:#06x} is not one the LLC layer decodes ({PARAM_KNOWN})");
                return self.refuse(cmd, PARAM_UNKNOWN.value(), blob, why);
            }
            let v = self.ip.parameter_value(t);
            if out.len() + 4 + v.len() > room {
                let why = format!(
                    "read-parameters: parameter {t:#06x}'s {} bytes do not fit the {room:#x} bytes of DATA-IN offered",
                    4 + v.len()
                );
                return self.refuse(cmd, PARAM_NO_ROOM.value(), blob, why);
            }
            out.extend_from_slice(&(v.len() as u16).to_be_bytes());
            out.extend_from_slice(&t.to_be_bytes());
            out.extend_from_slice(&v);
        }
        data_in.put(&out);
        self.notes.push(format!("LAN| step {} parameters read: {}", cmd.step, hex(&out)));
        Outcome::CompleteWith {
            status: STATUS_PORT_CLEAN.value(),
            reply: Reply::Blob(response_blob(READ_PARAMETERS, [out.len() as u16, 0, 0])),
        }
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_enum!(Unmodelled { Forwarding, ProxyArp, OtherLocal });
solstice_formats::state_enum!(IpFraming { EthernetII, Snap });
solstice_formats::state_struct!(Interface { addr, mask });
solstice_formats::state_struct!(IpAssist {
    interfaces, not_forwarded, locals, proxied, groups, assist, forwarding, arp_timers, params, told_unmodelled,
    told_no_ip_sap, arp, arp_pending, arp_asked, arp_done, arp_tickets, ip_conn
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::tests::*;

    #[test]
    fn a_datagram_for_the_system_goes_up_as_4720_with_its_headers() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let mut f = DEFAULT_MAC.value().to_vec();
        f.extend_from_slice(&[2, 0, 0x0a, 0x63, 0, 1, 0x08, 0x00]);
        // IPv4 ICMP echo, 84 bytes, 10.99.0.1 -> 10.99.0.2
        let mut ip = vec![0x45, 0, 0, 84, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 0, 1, 10, 99, 0, 2];
        ip.resize(84, 0x08);
        f.extend_from_slice(&ip);
        wire.deliver(f);
        let out = lan.tick(1);
        assert_eq!(out.len(), 1);
        let b = &out[0].buffer[AUTOSEND_BLOCK_AT..AUTOSEND_BLOCK_AT + IP_RECEIVED_LEN.value()];
        assert_eq!(b, &[0x00, 0x12, 0x47, 0x20, 0, 84, 0, 20, 10, 99, 0, 2, 1, 1, 0, 0, 0, 0]);
        assert_eq!(out[0].conn, 8);
    }

    /// The class byte at +0x0f of 0x4720 (see [`IP_RECEIVED`]): 0 a
    /// unicast datagram, 2 an IP broadcast in a unicast frame or a multicast group's datagram
    /// in any frame, 3 an IP broadcast in a group frame.
    #[test]
    fn a_4720_record_classes_its_datagram_by_its_address_and_its_frame() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let dgram = |dst: [u8; 4]| {
            let mut ip = vec![0x45, 0, 0, 28, 0, 1, 0, 0, 64, 17, 0, 0, 10, 99, 0, 1];
            ip.extend_from_slice(&dst);
            ip.resize(28, 0);
            ip
        };
        let in_frame = |mac: [u8; 6], ip: &[u8]| {
            let mut f = mac.to_vec();
            f.extend_from_slice(&ipv4_frame(ip)[6..]);
            f
        };
        let own = DEFAULT_MAC.value();
        wire.deliver(in_frame(own, &dgram([10, 99, 0, 2])));
        wire.deliver(in_frame(own, &dgram([10, 99, 0, 255])));
        wire.deliver(in_frame([0xff; 6], &dgram([10, 99, 0, 255])));
        wire.deliver(in_frame([0xff; 6], &dgram([255, 255, 255, 255])));
        wire.deliver(in_frame([0x01, 0x00, 0x5e, 0, 0, 1], &dgram([224, 0, 0, 1])));
        wire.deliver(in_frame(own, &dgram([224, 0, 0, 1])));
        let out = lan.tick(1);
        let class: Vec<u8> = out.iter().map(|r| r.buffer[AUTOSEND_BLOCK_AT + 0x0f]).collect();
        assert_eq!(class, [0, 2, 3, 3, 2, 2]);
    }

    #[test]
    fn set_parameters_records_the_interface_address_and_mask() {
        let mut lan = LanIoa::new(ActivationLog::default());
        let mut out = param(0x0301, &[1]);
        out.extend(param(PARAM_INTERFACE, &[10, 99, 0, 2, 255, 255, 0, 0]));
        for t in CHECKSUM_FILL {
            out.extend(param(t, &[0]));
        }
        let blk = counted_block(SET_PARAMETERS, out.len(), 6);
        let cmd = crate::testing::fake_command(SET_PARAMETERS, &blk, &out, ServiceSelector::new(0x20, 0x20));
        assert_eq!(
            lan.set_parameters(&cmd),
            Outcome::CompleteWith {
                status: STATUS_PORT_CLEAN.value(),
                reply: Reply::Blob([0, 0, 0, 0, 0, 0, 0xc7, 0x00, 0, 0, 0, 0, 0, 0, 0, 0])
            }
        );
        assert_eq!(lan.ip.interfaces, [Interface { addr: [10, 99, 0, 2], mask: [255, 255, 0, 0] }]);
        assert!(lan.ip.assist);
        assert_eq!(lan.ip.ip_conn, Some(cmd.conn), "the IP assist's traffic goes up where it was set up");
    }

    #[test]
    fn set_parameters_halts_when_asked_to_fill_checksums_in() {
        for t in CHECKSUM_FILL {
            let mut lan = LanIoa::new(ActivationLog::default());
            let out = param(t, &[1]);
            let blk = counted_block(SET_PARAMETERS, out.len(), 1);
            let cmd = crate::testing::fake_command(SET_PARAMETERS, &blk, &out, ServiceSelector::new(0x20, 0x20));
            match lan.set_parameters(&cmd) {
                Outcome::Halt(why) => assert!(why.contains(&format!("{t:#06x}")), "{why}"),
                other => panic!("parameter {t:#06x} on: {other:?}"),
            }
        }
    }

    #[test]
    fn a_broadcast_datagram_goes_to_the_broadcast_address_without_arp() {
        let (mut lan, wire) = port_with_wire();
        lan.saps.retain(|s| s.sap == SAP_TYPE_USER);
        assist_on(&mut lan, [10, 99, 0, 2]);
        let mut block = vec![0u8; IP_SEND_ENTRY_LEN];
        block[0..2].copy_from_slice(&0x14u16.to_be_bytes());
        block[2..4].copy_from_slice(&IP_SEND.to_be_bytes());
        block[6..8].copy_from_slice(&20u16.to_be_bytes());
        block[8..10].copy_from_slice(&8u16.to_be_bytes());
        block[0x0a] = 0x01;
        block[0x0c..0x10].copy_from_slice(&[10, 99, 0, 1]);
        let dgram = [0x45u8; 28];
        let cmd = crate::testing::fake_command(IP_SEND, &block, &dgram, ServiceSelector::new(0x20, 0x20));
        assert_eq!(lan.send_ip(&cmd), Outcome::Complete { status: STATUS_PORT_CLEAN.value() });
        let sent = wire.sent.borrow();
        assert_eq!(sent.len(), 1, "no ARP request");
        assert_eq!(&sent[0][0..6], &[0xff; 6]);
        assert_eq!(&sent[0][12..14], &[0x08, 0x00]);
        assert!(lan.ip.arp_pending.is_empty());
    }

    #[test]
    fn a_datagram_for_another_host_is_not_passed_up() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let mut f = DEFAULT_MAC.value().to_vec();
        f.extend_from_slice(&[2, 0, 0x0a, 0x63, 0, 1, 0x08, 0x00]);
        let mut ip = vec![0x45, 0, 0, 84, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 0, 1, 10, 99, 0, 7];
        ip.resize(84, 0x08);
        f.extend_from_slice(&ip);
        wire.deliver(f);
        assert!(lan.tick(1).is_empty());
        assert_eq!((lan.frames_in, lan.frames_dropped, lan.frames_ignored), (0, 0, 1), "not for the system: ignored");
    }

    #[test]
    fn an_ipv4_header_that_does_not_hold_together_is_dropped_not_read_past() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let mut good = vec![0x45, 0, 0, 20, 0, 1, 0, 0, 64, 17, 0, 0, 10, 99, 0, 1, 10, 99, 0, 2];
        // IHL 0, total 4: the case that indexed past the slice.
        let mut ihl0 = good.clone();
        ihl0[0] = 0x40;
        ihl0[3] = 4;
        // IHL 4 (16 bytes), total 20.
        let mut ihl16 = good.clone();
        ihl16[0] = 0x44;
        // Total 4 with IHL 20.
        let mut short = good.clone();
        short[3] = 4;
        // Total longer than the frame.
        let mut long = good.clone();
        long[3] = 200;
        // A header longer than the total.
        let mut over = good.clone();
        over[0] = 0x4f;
        over.resize(60, 0);
        over[3] = 40;
        for ip in [&ihl0, &ihl16, &short, &long, &over] {
            wire.deliver(ipv4_frame(ip));
        }
        assert!(lan.tick(1).is_empty());
        assert_eq!((lan.frames_in, lan.frames_dropped), (0, 5));
        let notes = lan.notes.lines().filter(|l| l.contains("dropped from the wire")).count();
        assert_eq!(notes, 5, "each drop is noted");
        // The well-formed one still goes up.
        good.resize(28, 0);
        good[3] = 28;
        wire.deliver(ipv4_frame(&good));
        assert_eq!(lan.tick(1 + WIRE_POLL.value()).len(), 1);
    }

    #[test]
    fn a_parameter_whose_value_runs_past_the_list_halts() {
        let mut lan = LanIoa::new(ActivationLog::default());
        let mut out = param(PARAM_INTERFACE, &[10, 99, 0, 2, 255, 255, 0, 0]);
        out.truncate(8);
        let blk = counted_block(SET_PARAMETERS, out.len(), 1);
        let cmd = crate::testing::fake_command(SET_PARAMETERS, &blk, &out, ServiceSelector::new(0x20, 0x20));
        match lan.set_parameters(&cmd) {
            Outcome::Halt(why) => assert!(why.contains("runs short"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(lan.ip.interfaces, []);
    }

    /// A `0x0701` naming `types` (or all, with `None`).
    fn read_params(b: &mut Bench, conn: u32, types: Option<&[u16]>, room: u16) -> crate::testing::Answer {
        let out: Vec<u8> = types.unwrap_or(&[]).iter().flat_map(|t| t.to_be_bytes()).collect();
        let count = types.map_or(READ_ALL_PARAMETERS, |t| t.len() as u16);
        b.ring(conn, &counted_block(READ_PARAMETERS, out.len(), count), &out, &[(crate::testing::IN[0].0, room)])
    }

    #[test]
    fn read_parameters_answers_what_0700_set_and_the_defaults() {
        let (mut b, _, llc, _) = line_up();
        // Before anything is set: the LLC layer's ARP defaults, zero for the rest.
        let a = read_params(&mut b, llc, Some(&[PARAM_ARP_IDLE, PARAM_ARP_RETRIES, 0x0306, PARAM_INTERFACE]), 0x100);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), response_blob(READ_PARAMETERS, [0x16, 0, 0]));
        assert_eq!(
            &filled(&b, READ_PARAMETERS)[..0x16],
            &[0, 2, 0x01, 0x02, 0, 40, 0, 2, 0x01, 0x05, 0, 10, 0, 2, 0x03, 0x06, 0, 0, 0, 0, 0x03, 0x09]
        );
        // STRTCP's list, then read back.
        open_type_user(&mut b, llc);
        start_ip_assist(&mut b, llc);
        assert_eq!(set(&mut b, llc, &[param(0x0306, &[0, 0x0a])]).completed(), STATUS_PORT_CLEAN.value());
        let types = [PARAM_ARP_IDLE, PARAM_ARP_DELETE, PARAM_ARP_INTERVAL, PARAM_ARP_RETRIES, PARAM_IP_ASSIST, 0x0306, PARAM_INTERFACE];
        let a = read_params(&mut b, llc, Some(&types), 0x100);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        let want: Vec<u8> = [
            param(PARAM_ARP_IDLE, &[0, 0x3c]),
            param(PARAM_ARP_DELETE, &[0, 1]),
            param(PARAM_ARP_INTERVAL, &[0, 2]),
            param(PARAM_ARP_RETRIES, &[0, 6]),
            param(PARAM_IP_ASSIST, &[0, 1]),
            param(0x0306, &[0, 0x0a]),
            param(PARAM_INTERFACE, &[10, 99, 0, 2, 255, 255, 255, 0]),
        ]
        .concat();
        assert_blob(a.record.as_ref().unwrap(), response_blob(READ_PARAMETERS, [want.len() as u16, 0, 0]));
        assert_eq!(&filled(&b, READ_PARAMETERS)[..want.len()], &want[..]);
        // All of them: every type the port decodes, in order.
        let a = read_params(&mut b, llc, None, 0x400);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        let got = filled(&b, READ_PARAMETERS);
        let mut at = 0;
        let mut seen = Vec::new();
        while at + 4 <= got.len() && got[at + 2..at + 4] != [0, 0] {
            seen.push(u16::from_be_bytes([got[at + 2], got[at + 3]]));
            at += 4 + u16::from_be_bytes([got[at], got[at + 1]]) as usize;
        }
        assert_eq!(seen, (0..=0xffffu16).filter(|t| param_known(*t)).collect::<Vec<_>>());
        // A type the port does not decode: 0x33007000, naming it; too little room: 0x33007009,
        // naming the first that does not fit.
        let (status, blob) = refused_with(read_params(&mut b, llc, Some(&[PARAM_ARP_IDLE, 0x0107]), 0x100));
        assert_eq!((status, blob), (PARAM_UNKNOWN.value(), response_blob(READ_PARAMETERS, [0x0107, 0, 0])));
        let (status, blob) = refused_with(read_params(&mut b, llc, Some(&[PARAM_ARP_IDLE, PARAM_INTERFACE]), 8));
        assert_eq!((status, blob), (PARAM_NO_ROOM.value(), response_blob(READ_PARAMETERS, [PARAM_INTERFACE, 0, 0])));
    }

    #[test]
    fn the_ip_assist_turned_on_with_no_interface_is_turned_off_and_refused() {
        let (mut b, port, llc, _) = line_up();
        let (status, blob) = refused_with(set(&mut b, llc, &[param(PARAM_IP_ASSIST, &[0, 1])]));
        assert_eq!((status, blob), (0x3300_700b, response_blob(SET_PARAMETERS, [0, 0, 0])));
        assert!(!port.borrow().ip.assist, "turned back off");
    }

    #[test]
    fn what_the_port_does_not_model_is_told_once_a_run_each() {
        let (mut b, port, llc, _) = line_up();
        start_ip_assist(&mut b, llc);
        // Each command's lines told the operator.
        let told = |b: &Bench| -> Vec<String> {
            b.sink
                .events
                .iter()
                .filter_map(|e| match e {
                    solstice_bus::sink::Event::Trace(t) if t.starts_with(FAILED) && t.contains("does not model") => Some(t.clone()),
                    _ => None,
                })
                .collect()
        };
        // Loopback alone is modelled: nothing told.
        set(&mut b, llc, &[param(PARAM_LOCAL, &[0x7f, 0, 0, 1, 0xff, 0, 0, 0])]).completed();
        assert!(told(&b).is_empty());
        let mut lines = Vec::new();
        for _ in 0..2 {
            for p in [
                param(PARAM_FORWARDING, &[0, 1]),
                param(PARAM_PROXY_ARP, &[10, 1, 0, 0, 255, 255, 0, 0]),
                param(PARAM_LOCAL, &[10, 77, 0, 1, 255, 255, 255, 255]),
                param(PARAM_INTERFACE_OTHER, &[10, 78, 0, 1, 255, 255, 255, 255]),
            ] {
                set(&mut b, llc, &[p]).completed();
                lines.extend(told(&b));
            }
        }
        assert_eq!(lines.len(), 3, "one line per kind: {lines:#?}");
        assert!(lines[0].ends_with(
            "IP forwarding was turned on (parameter 0x0308 = 1): the LAN port does not model forwarding; datagrams for other hosts are dropped"
        ));
        assert!(lines[1].contains("a proxy-ARP list was set (parameter 0x030f: 10.1.0.0/255.255.0.0): the LAN port does not model proxy ARP"));
        assert!(lines[2].contains("other local addresses were named (parameters 0x030a/0x030b: 10.77.0.1/255.255.255.255)"));
        assert_eq!(port.borrow().ip.told_unmodelled, [Unmodelled::Forwarding, Unmodelled::ProxyArp, Unmodelled::OtherLocal]);
    }

    #[test]
    fn the_ip_assist_ends_when_the_last_sap_closes_and_answers_arp_no_more() {
        let (mut b, port, llc, _) = line_up();
        let wire = solstice_devices::FakePort::new();
        port.borrow_mut().wire = Some(Box::new(wire.clone()));
        open_type_user(&mut b, llc);
        start_ip_assist(&mut b, llc);
        port.borrow_mut().ip.arp.insert([10, 99, 0, 1], ArpEntry { mac: [2, 0, 0x0a, 0x63, 0, 1], framing: IpFraming::EthernetII, learned: 0, refresh: None });
        assert_eq!(port.borrow().ip.ip_conn, Some(llc));
        assert!(!port.borrow().busy_reasons().is_empty());
        // The line varies off: every SAP closes, and the IP assist with them.
        let a = b.ring(llc, &counted_block(CLOSE_SAPS, 0, CLOSE_ALL_SAPS), &[], &[(crate::testing::IN[0].0, 0x12c)]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        {
            let p = port.borrow();
            assert_eq!((p.ip.interfaces.len(), p.ip.ip_conn, p.ip.arp.len()), (0, None, 0));
            let why = p.busy_reasons();
            assert!(why.iter().all(|r| !r.contains("SAPs") && !r.contains("IP assist")), "{why:?}");
        }
        // A question for the system's old address goes unanswered.
        wire.deliver(arp_request([10, 99, 0, 2]));
        let step = b.step + 1_000_000;
        port.borrow_mut().tick(step);
        assert!(wire.sent.borrow().is_empty(), "nothing answers for the system");
        assert_eq!(port.borrow().frames_discarded, 1);
    }

    #[test]
    fn parameter_0301_off_ends_the_ip_assist() {
        let (mut b, port, llc, _) = line_up();
        open_type_user(&mut b, llc);
        start_ip_assist(&mut b, llc);
        port.borrow_mut().ip.arp_pending.push(ArpPending {
            hop: [10, 99, 0, 1],
            from: [10, 99, 0, 2],
            tries: 1,
            next_try: u64::MAX,
            held: vec![vec![0; 20]],
        });
        let out = param(PARAM_IP_ASSIST, &[0]);
        b.ring(llc, &counted_block(SET_PARAMETERS, out.len(), 1), &out, &[]).completed();
        let p = port.borrow();
        assert_eq!((p.ip.interfaces.len(), p.ip.ip_conn, p.ip.arp_pending.len()), (0, None, 0));
        assert_eq!(p.frames_dropped, 1, "the held datagram is dropped");
        assert_eq!(p.saps.len(), 2, "the SAPs stay open");
    }

    #[test]
    fn the_ip_assist_ends_when_its_connection_closes() {
        let (mut b, port, llc, _) = line_up();
        open_type_user(&mut b, llc);
        // A second data connection sets the IP assist up: it is the one its traffic
        // goes up on, the one named last.
        let other = b.open_to(ServiceSelector::new(0x20, 0x20), crate::control::FIRST_ACTIVATION_ID + 1, 0x0001_c00e);
        start_ip_assist(&mut b, llc);
        let on = param(PARAM_IP_ASSIST, &[1]);
        b.ring(other, &counted_block(SET_PARAMETERS, on.len(), 1), &on, &[]).completed();
        assert_eq!(port.borrow().ip.ip_conn, Some(other), "assigned, not kept from the first");
        b.close(other);
        let p = port.borrow();
        assert_eq!((p.ip.interfaces.len(), p.ip.ip_conn), (0, None));
        assert_eq!(p.saps.len(), 2, "the SAPs were the other connection's");
    }

    #[test]
    fn a_second_0309_adds_an_interface_and_the_ip_assist_answers_for_both() {
        let (mut b, port, llc, _) = line_up();
        let wire = solstice_devices::FakePort::new();
        port.borrow_mut().wire = Some(Box::new(wire.clone()));
        open_type_user(&mut b, llc);
        start_ip_assist(&mut b, llc);
        // A second interface, on another subnet.
        assert_eq!(set(&mut b, llc, &[ifc([10, 98, 0, 2], [255, 255, 0, 0])]).completed(), STATUS_PORT_CLEAN.value());
        assert_eq!(
            port.borrow().ip.interfaces,
            [
                Interface { addr: [10, 99, 0, 2], mask: [255, 255, 255, 0] },
                Interface { addr: [10, 98, 0, 2], mask: [255, 255, 0, 0] }
            ]
        );
        // ARP for either address is answered, from that address.
        for tip in [[10, 99, 0, 2], [10, 98, 0, 2]] {
            wire.deliver(arp_request(tip));
        }
        wire.deliver(arp_request([10, 99, 0, 3]));
        let step = b.step + 1_000_000;
        port.borrow_mut().tick(step);
        {
            let sent = wire.sent.borrow();
            assert_eq!(sent.len(), 2, "one reply per address of the system's, none for another's");
            assert_eq!(&sent[0][28..32], &[10, 99, 0, 2]);
            assert_eq!(&sent[1][28..32], &[10, 98, 0, 2]);
        }
        // A datagram for the second address goes up naming it; one for the second subnet's
        // broadcast, in a MAC-broadcast frame, goes up as a group frame's IP broadcast
        // (class 3) under the second address.
        let mut dg = vec![0x45, 0, 0, 28, 0, 1, 0, 0, 64, 17, 0, 0, 10, 98, 0, 1, 10, 98, 0, 2];
        dg.resize(28, 0);
        wire.deliver(ipv4_frame(&dg));
        let mut bc = dg.clone();
        bc[16..20].copy_from_slice(&[10, 98, 255, 255]);
        let mut f = vec![0xff; 6];
        f.extend_from_slice(&ipv4_frame(&bc)[6..]);
        wire.deliver(f);
        let out = port.borrow_mut().tick(step + 2 * WIRE_POLL.value());
        assert_eq!(out.len(), 2);
        let block = |r: &InboundRecord| r.buffer[AUTOSEND_BLOCK_AT..AUTOSEND_BLOCK_AT + IP_RECEIVED_LEN.value()].to_vec();
        assert_eq!(&block(&out[0])[8..12], &[10, 98, 0, 2]);
        assert_eq!(block(&out[0])[0x0f], 0, "unicast");
        assert_eq!(&block(&out[1])[8..12], &[10, 98, 0, 2]);
        assert_eq!(block(&out[1])[0x0f], 3, "a group frame's IP broadcast");
    }

    #[test]
    fn a_zero_mask_deletes_one_interface_and_the_others_stay() {
        let (mut b, port, llc, _) = line_up();
        start_ip_assist(&mut b, llc);
        set(&mut b, llc, &[ifc([10, 98, 0, 2], [255, 255, 0, 0])]).completed();
        assert_eq!(set(&mut b, llc, &[ifc([10, 99, 0, 2], [0; 4])]).completed(), STATUS_PORT_CLEAN.value());
        let p = port.borrow();
        assert_eq!(p.ip.interfaces, [Interface { addr: [10, 98, 0, 2], mask: [255, 255, 0, 0] }]);
        assert!(p.ip.assist_running());
    }

    #[test]
    fn what_the_llc_layer_refuses_in_0309_ends_the_list_there_with_its_offset() {
        let (mut b, port, llc, _) = line_up();
        start_ip_assist(&mut b, llc);
        // The same address again after a new one: the new one is taken, the list ends at the
        // second parameter (offset 0x0c), 0x3300700c.
        let (status, blob) =
            refused_with(set(&mut b, llc, &[ifc([10, 97, 0, 2], [255, 255, 255, 0]), ifc([10, 99, 0, 2], [255, 255, 0, 0])]));
        assert_eq!((status, blob), (0x3300_700c, response_blob(SET_PARAMETERS, [0x0c, 0, 0])));
        assert_eq!(
            port.borrow().ip.interfaces,
            [
                Interface { addr: [10, 99, 0, 2], mask: [255, 255, 255, 0] },
                Interface { addr: [10, 97, 0, 2], mask: [255, 255, 255, 0] }
            ],
            "what was taken before the refusal stays"
        );
        // Deleting an address that is not listed: at offset 0.
        let (status, blob) = refused_with(set(&mut b, llc, &[ifc([10, 96, 0, 2], [0; 4])]));
        assert_eq!((status, blob), (0x3300_700d, response_blob(SET_PARAMETERS, [0, 0, 0])));
        // Deleting the last ones with the IP assist on: the port takes the list, turns the
        // assist off and refuses the command (offset 0).
        let (status, blob) = refused_with(set(&mut b, llc, &[ifc([10, 99, 0, 2], [0; 4]), ifc([10, 97, 0, 2], [0; 4])]));
        assert_eq!((status, blob), (0x3300_700b, response_blob(SET_PARAMETERS, [0, 0, 0])));
        let p = port.borrow();
        assert!(p.ip.interfaces.is_empty());
        assert!(!p.ip.assist_running(), "the IP assist is off");
    }

    #[test]
    fn with_the_ip_assist_turned_off_in_the_same_command_the_last_interface_goes() {
        let (mut b, port, llc, _) = line_up();
        start_ip_assist(&mut b, llc);
        assert_eq!(
            set(&mut b, llc, &[param(PARAM_IP_ASSIST, &[0]), ifc([10, 99, 0, 2], [0; 4])]).completed(),
            STATUS_PORT_CLEAN.value()
        );
        assert!(port.borrow().ip.interfaces.is_empty());
    }

    /// A 12-byte 0x0309 and 0x030a are lists the LLC layer keeps (the IP edges: its first 8
    /// bytes are the entry), so they are answered; a type the port does not decode it refuses.
    #[test]
    fn a_12_byte_0309_and_0x030a_are_taken_and_an_unknown_parameter_is_refused() {
        let (mut b, port, llc, _) = line_up();
        let twelve = [10, 99, 0, 2, 255, 255, 255, 0, 0, 0, 0, 0];
        assert_eq!(set(&mut b, llc, &[param(PARAM_INTERFACE, &twelve)]).completed(), STATUS_PORT_CLEAN.value());
        assert_eq!(port.borrow().ip.interfaces, vec![Interface { addr: [10, 99, 0, 2], mask: [255, 255, 255, 0] }]);
        // The same address in 0x030a's list leaves 0x0309's.
        let other = [10, 99, 0, 2, 255, 255, 255, 0];
        assert_eq!(set(&mut b, llc, &[param(PARAM_INTERFACE_OTHER, &other)]).completed(), STATUS_PORT_CLEAN.value());
        assert!(port.borrow().ip.interfaces.is_empty());
        assert_eq!(port.borrow().ip.not_forwarded, vec![Interface { addr: [10, 99, 0, 2], mask: [255, 255, 255, 0] }]);
        // A type the port does not decode it refuses, 0x33007000, at its offset.
        for t in [0x030c, 0x0400, 0x0100 - 3] {
            let (status, blob) = refused_with(set(&mut b, llc, &[param(0x0103, &[0, 1]), param(t, &[1])]));
            assert_eq!((status, blob), (0x3300_7000, response_blob(SET_PARAMETERS, [6, 0, 0])), "{t:#06x}");
        }
    }

    #[test]
    fn more_interfaces_than_the_port_keeps_are_refused() {
        let (mut b, port, llc, _) = line_up();
        start_ip_assist(&mut b, llc);
        for i in 1..INTERFACE_MAX.value() {
            set(&mut b, llc, &[ifc([10, 50, i as u8, 2], [255, 255, 255, 0])]).completed();
        }
        assert_eq!(port.borrow().ip.interfaces.len(), INTERFACE_MAX.value());
        let (status, blob) = refused_with(set(&mut b, llc, &[ifc([10, 51, 0, 2], [255, 255, 255, 0])]));
        assert_eq!((status, blob), (0x3300_700a, response_blob(SET_PARAMETERS, [0, 0, 0])));
        assert_eq!(port.borrow().ip.interfaces.len(), INTERFACE_MAX.value());
    }

    /// STRTCP's list (the second STRTCP of a run, after an ENDTCP with no vary-off between),
    /// then 0x0310 on its own.
    fn strtcp_list() -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let mut l = vec![
            param(0x00ff, &[0, 0]),
            param(0x0102, &[0, 0x3c]),
            param(0x0103, &[0, 1]),
            param(0x0104, &[0, 2]),
            param(0x0105, &[0, 6]),
            param(0x0201, &[0, 0]),
            param(PARAM_IP_ASSIST, &[0, 1]),
        ];
        l.extend((0x0302..=0x0308).map(|t| param(t, &[0, 0])));
        l.push(ifc([10, 99, 0, 2], [255, 255, 255, 0]));
        l.push(param(0x030b, &[0x7f, 0, 0, 1, 0xff, 0, 0, 0]));
        (l, vec![param(0x0310, &[0xe0, 0, 0, 1, 0xff, 0xff, 0xff, 0])])
    }

    #[test]
    fn strtcp_after_endtcp_names_the_same_interface_again_and_the_ip_assist_goes_on() {
        let (mut b, port, llc, _) = line_up();
        let wire = solstice_devices::FakePort::new();
        port.borrow_mut().wire = Some(Box::new(wire.clone()));
        open_type_user(&mut b, llc);
        let (strtcp, multicast) = strtcp_list();
        assert_eq!(set(&mut b, llc, &strtcp).completed(), STATUS_PORT_CLEAN.value());
        assert_eq!(set(&mut b, llc, &multicast).completed(), STATUS_PORT_CLEAN.value());
        // ENDTCP: only 0x030b's loopback entry deleted.
        assert_eq!(set(&mut b, llc, &[param(0x030b, &[0x7f, 0, 0, 1, 0, 0, 0, 0])]).completed(), STATUS_PORT_CLEAN.value());
        // STRTCP again: the whole list, 0x0309 and 0x0301 = 1 included, then 0x0310.
        assert_eq!(set(&mut b, llc, &strtcp).completed(), STATUS_PORT_CLEAN.value());
        assert_eq!(set(&mut b, llc, &multicast).completed(), STATUS_PORT_CLEAN.value());
        assert_eq!(port.borrow().ip.interfaces, [Interface { addr: [10, 99, 0, 2], mask: [255, 255, 255, 0] }]);
        assert!(port.borrow().ip.assist_running());
        // ARP for 10.99.0.2 is answered, and a datagram for it goes up.
        wire.deliver(arp_request([10, 99, 0, 2]));
        let mut dg = vec![0x45, 0, 0, 28, 0, 1, 0, 0, 64, 17, 0, 0, 10, 99, 0, 1, 10, 99, 0, 2];
        dg.resize(28, 0);
        wire.deliver(ipv4_frame(&dg));
        let out = port.borrow_mut().tick(b.step + 1_000_000);
        assert_eq!(wire.sent.borrow().len(), 1);
        assert_eq!(&wire.sent.borrow()[0][20..22], &[0, 2], "an ARP reply");
        assert_eq!(&wire.sent.borrow()[0][28..32], &[10, 99, 0, 2]);
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0].buffer[AUTOSEND_BLOCK_AT + 8..AUTOSEND_BLOCK_AT + 12], &[10, 99, 0, 2]);
    }

    #[test]
    fn strtcps_parameters_and_endtcps_are_answered() {
        let (mut b, port, llc, _) = line_up();
        // STRTCP: the IP assist, the interface, loopback, multicast, the checksum offloads off.
        let mut strtcp = vec![
            param(PARAM_IP_ASSIST, &[1]),
            ifc([10, 99, 0, 2], [255, 255, 255, 0]),
            param(0x030b, &[0x7f, 0, 0, 1, 0xff, 0, 0, 0]),
            param(0x0310, &[0xe0, 0, 0, 1, 0xff, 0xff, 0xff, 0]),
        ];
        strtcp.extend(CHECKSUM_FILL.iter().map(|t| param(*t, &[0])));
        assert_eq!(set(&mut b, llc, &strtcp).completed(), STATUS_PORT_CLEAN.value());
        // ENDTCP: only the loopback entry deleted.
        assert_eq!(set(&mut b, llc, &[param(0x030b, &[0x7f, 0, 0, 1, 0, 0, 0, 0])]).completed(), STATUS_PORT_CLEAN.value());
        assert!(port.borrow().ip.assist_running());
    }

    /// An ARP packet from `smac`/`sip` for `tip`, hardware type `hw`, framed `framing`.
    fn arp_framed(framing: IpFraming, hw: u16, op: u16, smac: [u8; 6], sip: [u8; 4], tip: [u8; 4], dst: [u8; 6]) -> Vec<u8> {
        let mut a = hw.to_be_bytes().to_vec();
        a.extend_from_slice(&[8, 0, 6, 4]);
        a.extend_from_slice(&op.to_be_bytes());
        a.extend_from_slice(&smac);
        a.extend_from_slice(&sip);
        a.extend_from_slice(&[0; 6]);
        a.extend_from_slice(&tip);
        framing.frame(dst, smac, 0x0806, &a)
    }

    #[test]
    fn with_sap_aa_alone_the_ip_assist_asks_and_sends_in_snap() {
        let (mut lan, wire) = port_with_wire();
        lan.saps.retain(|s| s.sap == SAP_SNAP);
        assist_on(&mut lan, [10, 99, 0, 2]);
        ip_send(&mut lan, [10, 99, 0, 1], 10);
        {
            let sent = wire.sent.borrow();
            assert_eq!(sent.len(), 1, "one request, in SNAP");
            let f = &sent[0];
            assert_eq!(&f[0..6], &[0xff; 6]);
            assert_eq!(&f[12..14], &[0x00, 0x24], "802.3 length: SNAP header 8 + ARP 28");
            assert_eq!(&f[14..22], &[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x06]);
            assert_eq!(&f[22..24], &[0, 6], "hardware type IEEE 802");
            assert_eq!(&f[28..30], &[0, 1]);
            assert_eq!(f.len(), 60);
        }
        let host = [2, 0, 0x0a, 0x63, 0, 1];
        wire.deliver(arp_framed(IpFraming::Snap, 6, 2, host, [10, 99, 0, 1], [10, 99, 0, 2], DEFAULT_MAC.value()));
        assert!(lan.tick(10 + WIRE_POLL_ACTIVE.value()).is_empty(), "ARP stays on the IOP");
        assert_eq!(lan.ip.arp.get(&[10, 99, 0, 1]).map(|e| (e.mac, e.framing)), Some((host, IpFraming::Snap)));
        let sent = wire.sent.borrow();
        assert_eq!(sent.len(), 2);
        let f = &sent[1];
        assert_eq!(&f[0..6], &host, "the datagram that waited");
        assert_eq!(&f[12..14], &[0x00, 36], "802.3 length: SNAP header 8 + the 28-byte datagram");
        assert_eq!(&f[14..22], &[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x00]);
        assert_eq!(&f[22..50], &[0x45; 28]);
    }

    #[test]
    fn with_no_ip_sap_open_an_ip_send_is_framed_as_snap_and_told_not_halted() {
        let (mut lan, wire) = port_with_wire();
        lan.saps.clear();
        assist_on(&mut lan, [10, 99, 0, 2]);
        ip_send(&mut lan, [10, 99, 0, 1], 10);
        assert!(lan.notes.lines().any(|l| l.starts_with(FAILED) && l.contains("step 10") && l.contains("no IP SAP was open")));
        let sent = wire.sent.borrow();
        assert_eq!(sent.len(), 1, "one request, in SNAP alone");
        assert_eq!(&sent[0][14..22], &[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x06]);
        assert_eq!(&sent[0][22..24], &[0, 6], "hardware type IEEE 802");
        assert_eq!(lan.ip.arp_pending.len(), 1, "the datagram waits on its answer");
        // A broadcast goes at once, in SNAP alone.
        drop(sent);
        ip_send(&mut lan, [255; 4], 11);
        let sent = wire.sent.borrow();
        assert_eq!(sent.len(), 2);
        assert_eq!(&sent[1][0..6], &[0xff; 6]);
        assert_eq!(&sent[1][14..22], &[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x00]);
    }

    #[test]
    fn with_no_ip_sap_open_the_trace_is_told_once_not_for_every_send_until_one_opens_again() {
        let (mut lan, _wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        // SAPs AA and 00 closed, SAP 04 left open, the assist still on.
        lan.saps.clear();
        lan.saps.push(Sap { sap: 0x04, kind: 3, flags: 0, correlator: 1, conn: 8, stats: SapStats::default() });
        let told = |lan: &LanIoa| lan.notes.lines().filter(|l| l.starts_with(FAILED) && l.contains("no IP SAP was open")).count();
        for step in 0..100 {
            ip_send(&mut lan, [255; 4], step);
        }
        assert_eq!(told(&lan), 1, "one line for 100 sends");
        // An IP SAP opens: sends are framed as usual, nothing told.
        lan.saps.push(Sap { sap: SAP_SNAP, kind: 1, flags: SAP_OWNS_UNIT_DATA, correlator: 3, conn: 8, stats: SapStats::default() });
        ip_send(&mut lan, [255; 4], 100);
        assert_eq!(told(&lan), 1);
        // It closes again: told again, once.
        lan.saps.retain(|s| s.sap != SAP_SNAP);
        for step in 101..110 {
            ip_send(&mut lan, [255; 4], step);
        }
        assert_eq!(told(&lan), 2);
    }

    #[test]
    fn with_both_saps_open_a_question_and_a_broadcast_go_both_ways_and_the_answer_picks_one() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        ip_send(&mut lan, [10, 99, 0, 1], 10);
        {
            let sent = wire.sent.borrow();
            assert_eq!(sent.len(), 2);
            assert_eq!((&sent[0][12..14], &sent[0][14..16]), (&[0x08u8, 0x06][..], &[0u8, 1][..]), "Ethernet II first, type 1");
            assert_eq!((&sent[1][14..20], &sent[1][22..24]), (&SNAP_HEADER.value()[..], &[0u8, 6][..]), "then SNAP, type 6");
        }
        // The host answers in Ethernet II: its datagrams go that way only.
        let host = [2, 0, 0x0a, 0x63, 0, 1];
        wire.deliver(arp_framed(IpFraming::EthernetII, 1, 2, host, [10, 99, 0, 1], [10, 99, 0, 2], DEFAULT_MAC.value()));
        lan.tick(10 + WIRE_POLL_ACTIVE.value());
        assert_eq!(wire.sent.borrow().len(), 3);
        assert_eq!(&wire.sent.borrow()[2][12..14], &[0x08, 0x00]);
        // A broadcast datagram: Ethernet II, then SNAP.
        let mut block = vec![0u8; IP_SEND_ENTRY_LEN];
        block[0..2].copy_from_slice(&0x14u16.to_be_bytes());
        block[2..4].copy_from_slice(&IP_SEND.to_be_bytes());
        block[6..8].copy_from_slice(&20u16.to_be_bytes());
        block[8..10].copy_from_slice(&8u16.to_be_bytes());
        block[0x0a] = 0x01;
        let cmd = crate::testing::fake_command(IP_SEND, &block, &[0x45u8; 28], ServiceSelector::new(0x20, 0x20));
        assert_eq!(lan.send_ip(&cmd), Outcome::Complete { status: STATUS_PORT_CLEAN.value() });
        let sent = wire.sent.borrow();
        assert_eq!(sent.len(), 5);
        assert_eq!((&sent[3][0..6], &sent[3][12..14]), (&[0xffu8; 6][..], &[0x08u8, 0x00][..]));
        assert_eq!((&sent[4][0..6], &sent[4][14..22]), (&[0xffu8; 6][..], &[0xaau8, 0xaa, 3, 0, 0, 0, 8, 0][..]));
    }

    #[test]
    fn a_snap_arp_request_is_answered_in_snap_with_its_hardware_type() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let host = [2, 0, 0x0a, 0x63, 0, 1];
        for (k, hw) in [6u16, 1].into_iter().enumerate() {
            wire.deliver(arp_framed(IpFraming::Snap, hw, 1, host, [10, 99, 0, 1], [10, 99, 0, 2], [0xff; 6]));
            lan.tick(10 + k as u64 * WIRE_POLL.value());
            let sent = wire.sent.borrow();
            let r = sent.last().unwrap();
            assert_eq!(&r[0..6], &host);
            let (framing, kind, a) = IpFraming::parse(r).unwrap();
            assert_eq!((framing, kind), (IpFraming::Snap, 0x0806));
            assert_eq!(u16::from_be_bytes([a[0], a[1]]), hw, "the request's hardware type echoed");
            assert_eq!((&a[6..8], &a[14..18], &a[18..24]), (&[0u8, 2][..], &[10u8, 99, 0, 2][..], &host[..]));
        }
        assert_eq!(lan.ip.arp[&[10, 99, 0, 1]].framing, IpFraming::Snap);
    }

    /// An 802.3 SNAP frame for the adapter carrying the IPv4 ICMP datagram 10.99.0.1 -> .2.
    fn snap_ip_frame() -> Vec<u8> {
        let mut ip = vec![0x45, 0, 0, 84, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 0, 1, 10, 99, 0, 2];
        ip.resize(84, 0x08);
        IpFraming::Snap.frame(DEFAULT_MAC.value(), [2, 0, 0x0a, 0x63, 0, 1], 0x0800, &ip)
    }

    #[test]
    fn a_snap_datagram_goes_up_as_4720_under_sap_aa() {
        let (mut lan, wire) = port_with_wire();
        lan.saps.iter_mut().find(|s| s.sap == SAP_SNAP).unwrap().conn = 9;
        assist_on(&mut lan, [10, 99, 0, 2]);
        wire.deliver(snap_ip_frame());
        let out = lan.tick(1);
        assert_eq!(out.len(), 1);
        let b = &out[0].buffer[AUTOSEND_BLOCK_AT..AUTOSEND_BLOCK_AT + IP_RECEIVED_LEN.value()];
        assert_eq!(b, &[0x00, 0x12, 0x47, 0x20, 0, 84, 0, 20, 10, 99, 0, 2, 1, 1, 0, 0, 0, 0]);
        assert_eq!(out[0].conn, 9, "the receiving SAP's connection");
    }

    #[test]
    fn snap_ip_goes_up_as_unit_data_on_sap_aa_while_the_assist_is_off() {
        let (mut lan, wire) = port_with_wire();
        wire.deliver(snap_ip_frame());
        let out = lan.tick(1);
        assert_eq!(out.len(), 1);
        let b = &out[0].buffer[AUTOSEND_BLOCK_AT..AUTOSEND_BLOCK_AT + UNIT_DATA_RECEIVED_LEN.value()];
        assert_eq!(&b[0..4], &[0x00, 0x1c, 0x4d, 0x11]);
        assert_eq!(&b[8..12], &3u32.to_be_bytes(), "SAP AA's correlator");
        assert_eq!(u16::from_be_bytes([b[0x1a], b[0x1b]]), 5 + 84, "from the SNAP OUI on");
    }

    #[test]
    fn ethernet_ii_ip_is_not_taken_while_sap_00_is_closed() {
        let (mut lan, wire) = port_with_wire();
        lan.saps.retain(|s| s.sap == SAP_SNAP);
        assist_on(&mut lan, [10, 99, 0, 2]);
        let mut ip = vec![0x45, 0, 0, 84, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 0, 1, 10, 99, 0, 2];
        ip.resize(84, 0x08);
        wire.deliver(IpFraming::EthernetII.frame(DEFAULT_MAC.value(), [2, 0, 0x0a, 0x63, 0, 1], 0x0800, &ip));
        wire.deliver(arp_framed(IpFraming::EthernetII, 1, 1, [2, 0, 0x0a, 0x63, 0, 1], [10, 99, 0, 1], [10, 99, 0, 2], [0xff; 6]));
        assert!(lan.tick(1).is_empty());
        assert!(wire.sent.borrow().is_empty(), "no ARP answer in Ethernet II");
        assert_eq!(lan.frames_dropped, 2);
    }

    #[test]
    fn an_802_3_frame_whose_length_runs_past_it_is_not_parsed() {
        let mut f = snap_ip_frame();
        f.truncate(50);
        assert_eq!(IpFraming::parse(&f), None);
        f[12..14].copy_from_slice(&7u16.to_be_bytes());
        assert_eq!(IpFraming::parse(&f), None, "shorter than a SNAP header");
        assert_eq!(IpFraming::parse(&[0; 13]), None);
    }

    #[test]
    fn ip_send_while_the_ip_assist_is_not_running_is_refused_and_sends_nothing() {
        let (mut lan, wire) = port_with_wire();
        let mut block = vec![0u8; IP_SEND_ENTRY_LEN];
        block[0..2].copy_from_slice(&0x14u16.to_be_bytes());
        block[2..4].copy_from_slice(&IP_SEND.to_be_bytes());
        block[6..8].copy_from_slice(&20u16.to_be_bytes());
        block[8..10].copy_from_slice(&8u16.to_be_bytes());
        block[0x0a] = 0x01;
        let dgram = [0x45u8; 28];
        let cmd = crate::testing::fake_command(IP_SEND, &block, &dgram, ServiceSelector::new(0x20, 0x20));
        // No interface; then an interface, the assist off: 0x33007006 and the blob
        // {0xc720, 0, 0, 0}, nothing sent -- even for a block that is not whole descriptors.
        let refused = Outcome::CompleteWith { status: IP_ASSIST_OFF.value(), reply: Reply::Blob(response_blob(IP_SEND, [0, 0, 0])) };
        assert_eq!(lan.send_ip(&cmd), refused);
        let odd = crate::testing::fake_command(IP_SEND, &block[..0x10], &dgram, ServiceSelector::new(0x20, 0x20));
        assert_eq!(lan.send_ip(&odd), refused);
        lan.ip.interfaces = vec![Interface { addr: [10, 99, 0, 2], mask: [255, 255, 255, 0] }];
        assert_eq!(lan.send_ip(&cmd), refused);
        assert!(wire.sent.borrow().is_empty());
        assert!(lan.notes.lines().any(|l| l.starts_with(FAILED) && l.contains("parameter 0x0301 is off")));
        // The assist on, but neither IP SAP open: framed as SNAP, as the LLC layer frames it
        // unchecked, and told.
        lan.ip.assist = true;
        lan.saps.retain(|s| s.sap != SAP_TYPE_USER && s.sap != SAP_SNAP);
        lan.saps.push(Sap { sap: 0x04, kind: 3, flags: 0, correlator: 1, conn: 8, stats: SapStats::default() });
        assert_eq!(lan.send_ip(&cmd), Outcome::Complete { status: STATUS_PORT_CLEAN.value() });
        assert!(lan.notes.lines().any(|l| l.starts_with(FAILED) && l.contains("no IP SAP was open")));
        let sent = wire.sent.borrow();
        assert_eq!(sent.len(), 1, "the broadcast, in SNAP alone");
        assert_eq!(&sent[0][14..22], &[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x00]);
    }

    #[test]
    fn an_ip_send_that_is_not_as_decoded_halts_and_sends_nothing() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let mut d = vec![0u8; IP_SEND_ENTRY_LEN];
        d[0..2].copy_from_slice(&0x14u16.to_be_bytes());
        d[2..4].copy_from_slice(&IP_SEND.to_be_bytes());
        d[6..8].copy_from_slice(&20u16.to_be_bytes());
        d[8..10].copy_from_slice(&28u16.to_be_bytes());
        d[0x0a] = 0x01;
        let mut tiny = d.clone();
        tiny[6..8].copy_from_slice(&10u16.to_be_bytes());
        tiny[8..10].copy_from_slice(&0u16.to_be_bytes());
        for (block, data, why) in [
            (d[..IP_SEND_ENTRY_LEN - 1].to_vec(), vec![0x45u8; 48], "is not whole descriptors"),
            (d.clone(), vec![0x45u8; 28], "asks 0x30 bytes of 0x1c"),
            (tiny, vec![0x45u8; 10], "asks 0xa bytes of 0xa"),
        ] {
            let cmd = crate::testing::fake_command(IP_SEND, &block, &data, ServiceSelector::new(0x20, 0x20));
            match lan.send_ip(&cmd) {
                Outcome::Halt(w) => assert!(w.contains(why), "{why}: {w}"),
                other => panic!("{why}: {other:?}"),
            }
        }
        assert!(wire.sent.borrow().is_empty());
    }
}
