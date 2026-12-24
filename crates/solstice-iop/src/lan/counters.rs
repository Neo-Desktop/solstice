//! The port's counters: the LLC layer's MIB (`0x0730`, tree 1: the interface group's counters
//! and a few IP-level ones), its statistics records (`0x0442`: the port's, each SAP's, each
//! link station's) and the MAC layer's adapter counters (`0x0442` on the MAC layer, `0x0730`
//! tree 0x12).
//!
//! What each counter counts, its width and when it starts over:
//!
//! * The MIB's counters are 31 variables of tree 1, entries 0-30 in this order: ifInOctets, ifInUcastPkts, ifInNUcastPkts, ifInDiscards, ifInErrors,
//!   ifOutOctets, ifOutUcastPkts, ifOutNUcastPkts, ifOutDiscards, ifOutErrors, (the
//!   atTable's three), ipInHdrErrors, ipInAddrErrors, ipInDiscards, ipOutDiscards,
//!   ipReasmTimeout, ipReasmReqds, ipReasmOKs, ipReasmFails, ipFragOKs, ipFragFails,
//!   ipFragCreates, (ipNetToMedia's four), icmpInErrors, tcpInErrs, udpInErrors.  They are
//!   plain u32s that are never reset: they wrap at 2^32.
//! * The statistics records' counters start over at a threshold: a u32 counter reaching the
//!   u32 threshold, or a u16 one reaching the u16 threshold, zeroes every counter of its
//!   record and adds one to the record's wrap count (a SAP's, a station's, the port's).  The
//!   port sends no `0x0984` record with the counters it zeroed (see [`THRESHOLD_U32`]).
//!
//! ifOutOctets counts a frame from its destination address to its last data byte -- the
//! 14-byte header in, the FCS and the pad to 60 bytes out (an ARP reply counts 42); a received
//! frame counts its length on the wire less the FCS, so at least 60 (a 42-byte UDP datagram's
//! frame counts 60); broadcasts count as non-unicast both ways.

use solstice_bus::declared::Declared;

/// The u32 threshold a statistics record's u32 counters start over at.
pub const THRESHOLD_U32: Declared<u32> = Declared::new(
    0x7fff_0000,
    "declared — the u32 statistics threshold until 0x0442 type 0x1001 sets one; no counter reaches it in a run, so no record starts over.  Reaching it zeroes the record and adds to its wrap count; no 0x0984 record is sent",
);
/// The u16 threshold a statistics record's u16 counters start over at (compared signed).
pub const THRESHOLD_U16: Declared<u16> = Declared::new(
    0x7ff0,
    "declared — the u16 statistics threshold (compared as a signed halfword) until 0x0442 type 0x1000 sets one from the low halfword of the block's +8 word; no counter reaches it in a run, so no record starts over",
);
/// The fewest octets a received frame counts in ifInOctets.
pub const RX_MIN_OCTETS: Declared<usize> = Declared::new(
    60,
    "declared — a received frame counts its length on the wire less the FCS, at least 60 (IEEE 802.3's shortest frame); a TAP hands the port frames unpadded",
);

/// The statistics thresholds (`0x0442` types 0x1000 / 0x1001).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    pub u32: u32,
    pub u16: u16,
}

impl Default for Thresholds {
    fn default() -> Thresholds {
        Thresholds { u32: THRESHOLD_U32.value(), u16: THRESHOLD_U16.value() }
    }
}

impl Thresholds {
    /// Whether a u32 counter now at `v` has reached the threshold (`threshold <= v`,
    /// unsigned).
    pub fn u32_reached(&self, v: u32) -> bool {
        self.u32 <= v
    }

    /// Whether a u16 counter now at `v` has reached the threshold (the threshold a signed
    /// halfword, the counter an unsigned one).
    pub fn u16_reached(&self, v: u16) -> bool {
        (self.u16 as i16 as i32) <= v as i32
    }
}

/// The interface group's counters (MIB-II `ifTable`, the LLC layer's tree 1 entries 0-9).
/// Reference: RFC 1213, the interfaces group (docs/references.md).
///
/// In: every frame the adapter took from the wire (its own address, broadcast, a group it
/// takes) -- whatever becomes of it after.  Out: every frame the LLC layer handed the
/// adapter; a frame it could not hand over (the adapter failed) is an out-discard instead.
/// Unicast or not by the destination's group bit.
///
/// ifInErrors counts frames found malformed after the adapter took them (an 802.2 header that
/// cannot be parsed, a frame longer than its SAP's largest), which the port counts
/// ([`Interface::in_errors`]); ifOutErrors is never counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Interface {
    pub in_octets: u32,
    pub in_ucast: u32,
    pub in_nucast: u32,
    pub in_discards: u32,
    pub in_errors: u32,
    pub out_octets: u32,
    pub out_ucast: u32,
    pub out_nucast: u32,
    pub out_discards: u32,
    pub out_errors: u32,
}

impl Interface {
    /// A frame of `len` bytes (FCS off) the adapter took, to destination `dst`.
    pub fn received(&mut self, len: usize, dst: &[u8]) {
        self.in_octets = self.in_octets.wrapping_add(len.max(RX_MIN_OCTETS.value()) as u32);
        if is_group(dst) {
            self.in_nucast = self.in_nucast.wrapping_add(1);
        } else {
            self.in_ucast = self.in_ucast.wrapping_add(1);
        }
    }

    /// A frame of `len` bytes (header and data, unpadded) handed to the adapter.
    pub fn sent(&mut self, len: usize, dst: &[u8]) {
        self.out_octets = self.out_octets.wrapping_add(len as u32);
        if is_group(dst) {
            self.out_nucast = self.out_nucast.wrapping_add(1);
        } else {
            self.out_ucast = self.out_ucast.wrapping_add(1);
        }
    }

    pub fn in_discard(&mut self) {
        self.in_discards = self.in_discards.wrapping_add(1);
    }

    pub fn in_error(&mut self) {
        self.in_errors = self.in_errors.wrapping_add(1);
    }

    pub fn out_discard(&mut self) {
        self.out_discards = self.out_discards.wrapping_add(1);
    }
}

/// Whether a MAC address is a group address (its I/G bit, the first bit on the wire).
pub fn is_group(mac: &[u8]) -> bool {
    mac.first().is_some_and(|b| b & 1 == 1)
}

/// The IP-level counters the LLC layer's IP assist keeps (tree 1 entries 13-30).
///
/// Kept: ipInHdrErrors, a datagram the IP assist took whose version is not 4 or whose header
/// is shorter than 20 bytes.  At 0, as the port does nothing that
/// counts them: ipInAddrErrors, ipInDiscards and ipOutDiscards (the port routes and queues
/// nothing: it passes up only datagrams for the system's addresses), the reassembly and
/// fragmentation counters (the port neither reassembles nor fragments: the system hands it
/// datagrams that fit the line), and icmpInErrors, tcpInErrs and udpInErrors (the port
/// checks no transport checksums; frames from a TAP carry good ones).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ip {
    pub in_hdr_errors: u32,
}

impl Ip {
    pub fn in_hdr_error(&mut self) {
        self.in_hdr_errors = self.in_hdr_errors.wrapping_add(1);
    }
}

/// `ip.13`, ipReasmTimeout: the one variable of tree 1 that is not a counter.
pub const MIB_REASM_TIMEOUT: Declared<u32> = Declared::new(
    60,
    "required — ipReasmTimeout (tree 1 entry 17): the port answers 0x3c (60 s) for it, and nothing changes it",
);

/// A MIB value: `(flag, type, value)` as a `0x0730` answer carries it -- flag 1 type 1 a
/// Counter, flag 0 type 2 an Integer.
pub type MibValue = (u8, u8, u32);

/// The LLC layer's variables in tree 1, by name, as sub-identifiers under mib-2 (a prefix
/// of the OID asked: a table column's instance follows it), in tree 1's entry order less the
/// atTable's and ipNetToMediaTable's columns, which are not answered from here.
pub const LLC_MIB: [(&str, &[u32]); 24] = [
    ("ifInOctets", &[2, 2, 1, 10]),
    ("ifInUcastPkts", &[2, 2, 1, 11]),
    ("ifInNUcastPkts", &[2, 2, 1, 12]),
    ("ifInDiscards", &[2, 2, 1, 13]),
    ("ifInErrors", &[2, 2, 1, 14]),
    ("ifOutOctets", &[2, 2, 1, 16]),
    ("ifOutUcastPkts", &[2, 2, 1, 17]),
    ("ifOutNUcastPkts", &[2, 2, 1, 18]),
    ("ifOutDiscards", &[2, 2, 1, 19]),
    ("ifOutErrors", &[2, 2, 1, 20]),
    ("ipInHdrErrors", &[4, 4]),
    ("ipInAddrErrors", &[4, 5]),
    ("ipInDiscards", &[4, 8]),
    ("ipOutDiscards", &[4, 11]),
    ("ipReasmTimeout", &[4, 13]),
    ("ipReasmReqds", &[4, 14]),
    ("ipReasmOKs", &[4, 15]),
    ("ipReasmFails", &[4, 16]),
    ("ipFragOKs", &[4, 17]),
    ("ipFragFails", &[4, 18]),
    ("ipFragCreates", &[4, 19]),
    ("icmpInErrors", &[5, 2]),
    ("tcpInErrs", &[6, 14]),
    ("udpInErrors", &[7, 3]),
];

/// The LLC layer's MIB (tree 1): the counters it keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LlcMib {
    pub interface: Interface,
    pub ip: Ip,
}

impl LlcMib {
    /// The value of the variable `oid` names (sub-identifiers under mib-2, a table entry's
    /// instance after its column): `None` for a variable the port does not answer.
    pub fn value(&self, oid: &[u32]) -> Option<MibValue> {
        let i = &self.interface;
        let v = match LLC_MIB.iter().find(|(_, p)| oid.starts_with(p))?.0 {
            "ipReasmTimeout" => return Some((0, 2, MIB_REASM_TIMEOUT.value())),
            "ifInOctets" => i.in_octets,
            "ifInUcastPkts" => i.in_ucast,
            "ifInNUcastPkts" => i.in_nucast,
            "ifInDiscards" => i.in_discards,
            "ifInErrors" => i.in_errors,
            "ifOutOctets" => i.out_octets,
            "ifOutUcastPkts" => i.out_ucast,
            "ifOutNUcastPkts" => i.out_nucast,
            "ifOutDiscards" => i.out_discards,
            "ifOutErrors" => i.out_errors,
            "ipInHdrErrors" => self.ip.in_hdr_errors,
            // Nothing the port does counts the rest (see [`Ip`]).
            _ => 0,
        };
        Some((1, 1, v))
    }
}

/// A SAP's counters, as `0x0442` reports them (five u32s, in record order), and its wrap
/// count.
///
/// Frames and bytes received count what the SAP took, the bytes without the LLC header (from
/// the Ethernet-II type field on the type user's SAP): unit data (`0x4d11`), and on the IP
/// assist's SAP every IPv4 and ARP frame it looked at.  Sent: unit data (`0x0d11`), the bytes
/// less the LLC header; the IP assist's datagrams (`0x0720`) are not counted.  Discarded:
/// frames for the SAP it could not deliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SapStats {
    pub frames_received: u32,
    pub frames_sent: u32,
    pub bytes_received: u32,
    pub bytes_sent: u32,
    pub frames_discarded: u32,
    /// Times the counters reached the u32 threshold and started over since last reported.
    pub wraps: u16,
}

/// Which SAP counter to add to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SapCounter {
    FramesReceived,
    FramesSent,
    BytesReceived,
    BytesSent,
    FramesDiscarded,
}

impl SapStats {
    /// Add `v` to one counter (a halfword at a time); at the threshold every counter
    /// starts over and the wrap count goes up.  True when it did.
    pub fn add(&mut self, which: SapCounter, v: u32, th: &Thresholds) -> bool {
        let c = match which {
            SapCounter::FramesReceived => &mut self.frames_received,
            SapCounter::FramesSent => &mut self.frames_sent,
            SapCounter::BytesReceived => &mut self.bytes_received,
            SapCounter::BytesSent => &mut self.bytes_sent,
            SapCounter::FramesDiscarded => &mut self.frames_discarded,
        };
        *c = c.wrapping_add(v & 0xffff);
        if th.u32_reached(*c) {
            let wraps = self.wraps.wrapping_add(1);
            *self = SapStats { wraps, ..SapStats::default() };
            return true;
        }
        false
    }

    /// The five counters in record order (`+8` frames received, `+0x0c` frames sent,
    /// `+0x10` bytes received, `+0x14` bytes sent, `+0x18` frames discarded).
    pub fn record(&self) -> [u32; 5] {
        [self.frames_received, self.frames_sent, self.bytes_received, self.bytes_sent, self.frames_discarded]
    }

    /// Zero the counters (a read with the reset flag), keeping the wrap count.
    pub fn clear(&mut self) {
        *self = SapStats { wraps: self.wraps, ..SapStats::default() };
    }
}

/// The port's counters, as `0x0442` type 5 reports them (two u16s), and its wrap count.
///
/// `+0x0c` frames the LLC layer took from the adapter and could not deliver (no taker: an
/// Ethernet-II type no SAP takes, a group SAP nobody opened, a frame its SAP could not take);
/// `+0x0e` 802.2 frames for an individual SAP that is not open, counted there only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PortStats {
    pub discarded: u16,
    pub no_sap: u16,
    pub wraps: u16,
}

impl PortStats {
    pub fn discard(&mut self, th: &Thresholds) {
        self.discarded = self.discarded.wrapping_add(1);
        self.check(self.discarded, th);
    }

    pub fn sap_not_open(&mut self, th: &Thresholds) {
        self.no_sap = self.no_sap.wrapping_add(1);
        self.check(self.no_sap, th);
    }

    fn check(&mut self, v: u16, th: &Thresholds) {
        if th.u16_reached(v) {
            self.discarded = 0;
            self.no_sap = 0;
            self.wraps = self.wraps.wrapping_add(1);
        }
    }

    /// The record's counters (`+0x0c`, `+0x0e`).
    pub fn record(&self) -> [u16; 2] {
        [self.discarded, self.no_sap]
    }

    pub fn clear(&mut self) {
        self.discarded = 0;
        self.no_sap = 0;
    }
}

/// A link station's counters, the 0x40 bytes of its `0x0442` record, and its wrap count.
/// Offsets are into the 0x40 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StationStats {
    /// u32 at +0x00..+0x1c: frames sent (every LLC frame), frames received (every frame the
    /// station took), I-frames sent (retransmissions included), I-frames received (in
    /// sequence, taken), I-field bytes sent, I-field bytes received, I-frames retransmitted
    /// (each counted as it goes back on the queue), their I-field bytes.
    pub u32s: [u32; 8],
    /// u16 at +0x20..+0x3e: RNR sent, RNR received, FRMR sent, FRMR received, REJ received,
    /// REJ sent, SABME sent, SABME received, DISC sent, DISC received, DM sent, DM received,
    /// N2 retries run out, T1 expired, (+0x3c: never counted), local busy
    /// entered.
    pub u16s: [u16; 16],
    pub wraps: u16,
}

/// A station counter, by its offset in the 0x40 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StationCounter {
    FramesSent = 0x00,
    FramesReceived = 0x04,
    ISent = 0x08,
    IReceived = 0x0c,
    IBytesSent = 0x10,
    IBytesReceived = 0x14,
    IResent = 0x18,
    IBytesResent = 0x1c,
    RnrSent = 0x20,
    RnrReceived = 0x22,
    FrmrSent = 0x24,
    FrmrReceived = 0x26,
    RejReceived = 0x28,
    RejSent = 0x2a,
    SabmeSent = 0x2c,
    SabmeReceived = 0x2e,
    DiscSent = 0x30,
    DiscReceived = 0x32,
    DmSent = 0x34,
    DmReceived = 0x36,
    N2Expired = 0x38,
    T1Expired = 0x3a,
    LocalBusy = 0x3e,
}

impl StationStats {
    /// Add `n` (a halfword) to one counter; at its threshold every
    /// counter starts over and the wrap count goes up.  True when it did.
    pub fn add(&mut self, which: StationCounter, n: u32, th: &Thresholds) -> bool {
        let off = which as usize;
        let reached = if off < 0x20 {
            let c = &mut self.u32s[off / 4];
            *c = c.wrapping_add(n & 0xffff);
            th.u32_reached(*c)
        } else {
            let c = &mut self.u16s[(off - 0x20) / 2];
            *c = c.wrapping_add(n as u16);
            th.u16_reached(*c)
        };
        if reached {
            let wraps = self.wraps.wrapping_add(1);
            *self = StationStats { wraps, ..StationStats::default() };
        }
        reached
    }

    /// The 0x40 bytes of the record.
    pub fn bytes(&self) -> [u8; 0x40] {
        let mut b = [0u8; 0x40];
        for (i, v) in self.u32s.iter().enumerate() {
            b[4 * i..4 * i + 4].copy_from_slice(&v.to_be_bytes());
        }
        for (i, v) in self.u16s.iter().enumerate() {
            b[0x20 + 2 * i..0x22 + 2 * i].copy_from_slice(&v.to_be_bytes());
        }
        b
    }

    pub fn clear(&mut self) {
        *self = StationStats { wraps: self.wraps, ..StationStats::default() };
    }
}

/// The MAC layer's u16 counter threshold.
pub const MAC_THRESHOLD_U16: Declared<u16> = Declared::new(
    0xcff0,
    "declared — the MAC statistics (0x0442 on the MAC layer) start over when a u16 counter reaches 0xcff0; no counter reaches it in a run, so the area never starts over; no record is sent then",
);
/// The MAC layer's u32 counter threshold.
pub const MAC_THRESHOLD_U32: Declared<u32> = Declared::new(
    0xcfff_0000,
    "declared — the MAC statistics (0x0442 on the MAC layer) start over when a u32 counter reaches 0xcfff0000; no counter reaches it in a run, so the area never starts over",
);
/// The halfword at `+0x0a` of the MAC statistics area `0x0442` answers with: not a counter.
pub const MAC_AREA_MARK: Declared<u16> = Declared::new(
    1,
    "required — +0x0a of the MAC statistics area 0x0442 answers with is 1 in every answer, also after a reset and a threshold; it counts nothing",
);
/// The halfword at `+0x4c` of the MAC statistics area `0x0442` answers with.
pub const MAC_AREA_CONSTANT: Declared<u16> = Declared::new(
    6,
    "required — +0x4c of the MAC statistics area 0x0442 answers with is 6 in every answer; its meaning is not decoded",
);
/// The link speed the port reports (the MAC statistics area's `+0x4a`, in Mb/s) when the line names
/// none.
pub const MAC_SPEED: Declared<u16> = Declared::new(
    10,
    "declared — +0x4a of the MAC statistics area 0x0442 answers with is the link speed, 10 or 100; the port runs at 10 Mb/s (DSPLIND shows 10M)",
);

/// The MAC layer's adapter counters (the MAC statistics area: the 0x52 bytes after the
/// 8-byte header `0x0442` on the MAC layer answers with), and its wrap count (the area's `+0`, reported in every
/// `0x0442` answer, never reset by one).
///
/// Kept: frames and bytes transmitted without error (`+0x00`, `+0x40`: every frame the wire
/// took, the bytes the adapter was handed, header and data), frames and bytes received without
/// error (`+0x04`, `+0x3c`: every frame the adapter took and passed on -- and the copy of each
/// frame it sends to broadcast, which it also receives -- the bytes as the chip counts them,
/// the pad to 60 and the FCS in), inbound frames discarded (`+0x1c`: frames the adapter took
/// and threw away, here IPX frames with no IPX task), and carrier losses (`+0x14`: one each
/// time five transmits in a row lost carrier and failed the adapter).  At 0 because nothing on
/// a virtual wire causes them: missed frames, CRC and alignment errors, excessive and late
/// collisions, receive buffer errors, spurious interrupts, overruns, memory errors, underflows,
/// SQE errors and the collision and deferral counts.  Never counted at all:
/// `+0x16`, `+0x20`, `+0x24`, `+0x26`, `+0x2a`, `+0x2c`, `+0x30`, `+0x38..+0x3b`,
/// `+0x44..+0x49`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MacStats {
    pub tx_frames: u32,
    pub rx_frames: u32,
    pub rx_bytes: u32,
    pub tx_bytes: u32,
    pub carrier_losses: u16,
    pub rx_discarded: u16,
    pub wraps: u16,
    /// The dot3 MIB's own counters (`0x0730` tree 0x12): a separate set, never reset, no
    /// threshold.  Kept: CarrierSenseErrors, every transmit that lost carrier.
    pub dot3_carrier_sense_errors: u32,
}

/// Which MAC counter to add to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacCounter {
    TxFrames,
    RxFrames,
    RxBytes,
    TxBytes,
    CarrierLosses,
    RxDiscarded,
}

impl MacStats {
    /// Add `v` to one counter; at the MAC layer's threshold every counter starts over and
    /// the wrap count goes up.  True when it did.
    pub fn add(&mut self, which: MacCounter, v: u32) -> bool {
        let reached = match which {
            MacCounter::TxFrames | MacCounter::RxFrames | MacCounter::RxBytes | MacCounter::TxBytes => {
                let c = match which {
                    MacCounter::TxFrames => &mut self.tx_frames,
                    MacCounter::RxFrames => &mut self.rx_frames,
                    MacCounter::RxBytes => &mut self.rx_bytes,
                    _ => &mut self.tx_bytes,
                };
                *c = c.wrapping_add(v & 0xffff);
                *c >= MAC_THRESHOLD_U32.value()
            }
            MacCounter::CarrierLosses | MacCounter::RxDiscarded => {
                let c = if which == MacCounter::CarrierLosses { &mut self.carrier_losses } else { &mut self.rx_discarded };
                *c = c.wrapping_add(v as u16);
                *c >= MAC_THRESHOLD_U16.value()
            }
        };
        if reached {
            self.clear();
            self.wraps = self.wraps.wrapping_add(1);
        }
        reached
    }

    /// A frame the adapter took from the wire and passed on: `len` bytes, FCS off.
    pub fn received(&mut self, len: usize) {
        self.add(MacCounter::RxFrames, 1);
        self.add(MacCounter::RxBytes, (len.max(RX_MIN_OCTETS.value()) + 4) as u32);
    }

    /// Zero the counters (a read with the reset flag, a threshold): the 0x4a bytes of
    /// counters, not the wrap count, not the dot3 set.
    pub fn clear(&mut self) {
        *self = MacStats { wraps: self.wraps, dot3_carrier_sense_errors: self.dot3_carrier_sense_errors, ..MacStats::default() };
    }

    /// The 0x52 bytes of the counter area, for a link of `(full duplex, speed in Mbps)`
    /// (`+0x4a` the speed, `+0x4e` full duplex 1 or 0).
    pub fn area(&self, (full_duplex, speed): (bool, u16)) -> [u8; 0x52] {
        let mut a = [0u8; 0x52];
        let put32 = |a: &mut [u8; 0x52], o: usize, v: u32| a[o..o + 4].copy_from_slice(&v.to_be_bytes());
        let put16 = |a: &mut [u8; 0x52], o: usize, v: u16| a[o..o + 2].copy_from_slice(&v.to_be_bytes());
        put32(&mut a, 0x00, self.tx_frames);
        put32(&mut a, 0x04, self.rx_frames);
        put16(&mut a, 0x0a, MAC_AREA_MARK.value());
        put16(&mut a, 0x14, self.carrier_losses);
        put16(&mut a, 0x1c, self.rx_discarded);
        put32(&mut a, 0x3c, self.rx_bytes);
        put32(&mut a, 0x40, self.tx_bytes);
        put16(&mut a, 0x4a, speed);
        put16(&mut a, 0x4c, MAC_AREA_CONSTANT.value());
        put16(&mut a, 0x4e, full_duplex as u16);
        a
    }

    /// A dot3 MIB variable (`dot3StatsTable` column `col`), as a `0x0730` answer carries
    /// it: `None` for a column it does not have (it has 1-11, 13 and 16).  The index column
    /// is the instance asked (the value is written by a set, not decoded).
    pub fn dot3(&self, col: u32, instance: u32) -> Option<MibValue> {
        match col {
            1 => Some((0, 2, instance)),
            11 => Some((1, 1, self.dot3_carrier_sense_errors)),
            2..=10 | 13 | 16 => Some((1, 1, 0)),
            _ => None,
        }
    }
}

/// Every value this module asserts rather than derives, with its source.
pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("LAN_STATS_THRESHOLD_U32", format!("{:#010x}", THRESHOLD_U32.value()), THRESHOLD_U32.source),
        ("LAN_STATS_THRESHOLD_U16", format!("{:#06x}", THRESHOLD_U16.value()), THRESHOLD_U16.source),
        ("LAN_RX_MIN_OCTETS", format!("{}", RX_MIN_OCTETS.value()), RX_MIN_OCTETS.source),
        ("LAN_MIB_REASM_TIMEOUT", format!("{}", MIB_REASM_TIMEOUT.value()), MIB_REASM_TIMEOUT.source),
        ("LAN_MAC_THRESHOLD_U16", format!("{:#06x}", MAC_THRESHOLD_U16.value()), MAC_THRESHOLD_U16.source),
        ("LAN_MAC_THRESHOLD_U32", format!("{:#010x}", MAC_THRESHOLD_U32.value()), MAC_THRESHOLD_U32.source),
        ("LAN_MAC_AREA_MARK", format!("{}", MAC_AREA_MARK.value()), MAC_AREA_MARK.source),
        ("LAN_MAC_AREA_CONSTANT", format!("{}", MAC_AREA_CONSTANT.value()), MAC_AREA_CONSTANT.source),
        ("LAN_MAC_SPEED", format!("{}", MAC_SPEED.value()), MAC_SPEED.source),
    ]
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(Thresholds { u32, u16 });
solstice_formats::state_struct!(Interface {
    in_octets, in_ucast, in_nucast, in_discards, in_errors, out_octets, out_ucast, out_nucast, out_discards, out_errors
});
solstice_formats::state_struct!(Ip { in_hdr_errors });
solstice_formats::state_struct!(LlcMib { interface, ip });
solstice_formats::state_struct!(SapStats { frames_received, frames_sent, bytes_received, bytes_sent, frames_discarded, wraps });
solstice_formats::state_struct!(PortStats { discarded, no_sap, wraps });
solstice_formats::state_struct!(StationStats { u32s, u16s, wraps });
solstice_formats::state_struct!(MacStats { tx_frames, rx_frames, rx_bytes, tx_bytes, carrier_losses, rx_discarded, wraps, dot3_carrier_sense_errors });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_counters_count_octets_as_the_adapter_does_and_split_by_the_group_bit() {
        let mut i = Interface::default();
        i.sent(42, &[0x02, 0, 0, 0, 0, 1]);
        i.sent(60, &[0xff; 6]);
        i.received(42, &[0x02, 0, 0, 0, 0, 1]);
        i.received(1514, &[0x01, 0x00, 0x5e, 0, 0, 1]);
        assert_eq!((i.out_octets, i.out_ucast, i.out_nucast), (102, 1, 1), "sent: unpadded, FCS off");
        assert_eq!((i.in_octets, i.in_ucast, i.in_nucast), (60 + 1514, 1, 1), "received: at least 60");
        i.in_octets = u32::MAX;
        i.received(60, &[0xff; 6]);
        assert_eq!(i.in_octets, 59, "a MIB counter wraps at 2^32");
    }

    #[test]
    fn the_llc_mib_answers_its_counters_by_prefix_and_ip_reasm_timeout_as_an_integer() {
        let mut m = LlcMib::default();
        m.interface.in_octets = 1234;
        m.interface.out_nucast = 7;
        m.ip.in_hdr_errors = 2;
        assert_eq!(m.value(&[2, 2, 1, 10, 2]), Some((1, 1, 1234)));
        assert_eq!(m.value(&[2, 2, 1, 18, 2]), Some((1, 1, 7)));
        assert_eq!(m.value(&[4, 4, 0]), Some((1, 1, 2)));
        assert_eq!(m.value(&[4, 13, 0]), Some((0, 2, 60)));
        assert_eq!(m.value(&[7, 3, 0]), Some((1, 1, 0)));
        assert_eq!(m.value(&[2, 2, 1, 15, 2]), None, "ifOutQLen is not one the port answers");
        assert_eq!(m.value(&[4, 3, 0]), None);
    }

    #[test]
    fn a_sap_record_starts_over_at_the_u32_threshold_and_counts_the_wrap() {
        let th = Thresholds { u32: 100, u16: 0x7ff0 };
        let mut s = SapStats::default();
        assert!(!s.add(SapCounter::FramesReceived, 1, &th));
        assert!(!s.add(SapCounter::BytesReceived, 99, &th));
        assert_eq!(s.record(), [1, 0, 99, 0, 0]);
        assert!(s.add(SapCounter::BytesReceived, 1, &th), "reaching it trips");
        assert_eq!((s.record(), s.wraps), ([0; 5], 1), "every counter of the record starts over");
        s.add(SapCounter::FramesSent, 3, &th);
        s.clear();
        assert_eq!((s.record(), s.wraps), ([0; 5], 1), "a reset keeps the wrap count");
        // The default thresholds.
        let d = Thresholds::default();
        assert_eq!((d.u32, d.u16), (0x7fff_0000, 0x7ff0));
    }

    #[test]
    fn the_port_record_compares_its_u16_counters_with_a_signed_threshold() {
        let mut p = PortStats::default();
        let th = Thresholds { u32: 0x7fff_0000, u16: 3 };
        p.discard(&th);
        p.sap_not_open(&th);
        assert_eq!((p.record(), p.wraps), ([1, 1], 0));
        p.discard(&th);
        p.discard(&th);
        assert_eq!((p.record(), p.wraps), ([0, 0], 1), "both halves start over");
        // A threshold of 0xffff is -1 signed: every count reaches it.
        let th = Thresholds { u32: 0x7fff_0000, u16: 0xffff };
        p.sap_not_open(&th);
        assert_eq!((p.record(), p.wraps), ([0, 0], 2));
    }

    #[test]
    fn the_mac_area_puts_the_counters_at_their_reply_offsets_and_starts_over_at_its_threshold() {
        let mut m = MacStats::default();
        m.add(MacCounter::TxFrames, 1);
        m.add(MacCounter::TxBytes, 42);
        m.received(42);
        m.add(MacCounter::RxDiscarded, 1);
        let a = m.area((true, MAC_SPEED.value()));
        assert_eq!(&a[0..8], &[0, 0, 0, 1, 0, 0, 0, 1]);
        assert_eq!(&a[0x0a..0x0c], &[0, 1], "the mark, not a counter");
        assert_eq!(&a[0x1c..0x1e], &[0, 1]);
        assert_eq!(&a[0x3c..0x44], &[0, 0, 0, 64, 0, 0, 0, 42], "received: padded to 60 and the FCS; sent: as handed over");
        assert_eq!(&a[0x4a..0x50], &[0, 10, 0, 6, 0, 1]);
        assert_eq!(&m.area((false, 100))[0x4a..0x50], &[0, 100, 0, 6, 0, 0], "the speed and duplex given");
        m.dot3_carrier_sense_errors = 3;
        m.rx_discarded = 0xcfef;
        assert!(m.add(MacCounter::RxDiscarded, 1));
        assert_eq!((m.rx_frames, m.wraps, m.dot3_carrier_sense_errors), (0, 1, 3), "the area starts over, the dot3 set does not");
        m.clear();
        assert_eq!(m.wraps, 1, "a reset keeps the wrap count");
        assert_eq!(m.dot3(11, 2), Some((1, 1, 3)));
        assert_eq!(m.dot3(1, 2), Some((0, 2, 2)));
        assert_eq!((m.dot3(12, 2), m.dot3(16, 2)), (None, Some((1, 1, 0))));
    }

    #[test]
    fn station_counters_sit_at_their_reply_offsets() {
        let th = Thresholds::default();
        let mut s = StationStats::default();
        s.add(StationCounter::FramesSent, 1, &th);
        s.add(StationCounter::IBytesReceived, 0x1234, &th);
        s.add(StationCounter::RnrSent, 1, &th);
        s.add(StationCounter::LocalBusy, 2, &th);
        let b = s.bytes();
        assert_eq!(&b[0..4], &[0, 0, 0, 1]);
        assert_eq!(&b[0x14..0x18], &[0, 0, 0x12, 0x34]);
        assert_eq!(&b[0x20..0x22], &[0, 1]);
        assert_eq!(&b[0x3e..0x40], &[0, 2]);
        let th = Thresholds { u32: 0x7fff_0000, u16: 2 };
        assert!(s.add(StationCounter::T1Expired, 2, &th));
        assert_eq!((s.bytes(), s.wraps), ([0; 0x40], 1));
    }
}
