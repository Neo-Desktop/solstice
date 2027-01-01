//! The 2617's IP assist: what the CISC system's TCP/IP asks of the LAN IOP once STRTCP turns
//! it on -- its parameters (`0x0700`), its ARP cache (`0x0710`), datagrams out (`0x0720`) and
//! up (`0x4720`).
//!
//! The command blocks, their DATA-OUT and their reply blobs are the RISC LAN IOP's
//! (`crate::lan`'s IP assist documents each, and its framing [`IpFraming`] and record constants
//! are used here unchanged); only the transport envelope differs, which the port's caller
//! carries.  What the CISC system asks differently is a parameter's value: V3R2's STRTCP asks
//! the IOP to fill in the checksums of the datagrams it sends (`0x0302` the IPv4 header,
//! `0x0304` ICMP, `0x0501` TCP, `0x0601` UDP = 1), and a refusal of any of them fails the
//! start: the system does not retry the list without them.  So the 2617 fills them in
//! ([`fill_checksums`]).
//!
//! The ARP cache is the IOP's own: it asks for a next hop on the wire, answers ARP for the
//! system's addresses (`0x0309`) itself, and holds the datagrams for a next hop it does not
//! know until the answer comes ([`AcmeIp::send`], [`AcmeIp::arp_in`]); it holds at most the
//! RISC port's [`ARP_CACHE_MAX`] entries.  A `0x0710` that must wait on the wire's answer is
//! held, its op-end the port's to give when the answer comes or the last request goes
//! unanswered ([`AcmeIp::arp_cache`]).  ARP and IPv4 frames on
//! the IP SAPs (Ethernet II on SAP 00, SNAP on SAP AA) are the IP assist's while it runs; every
//! other frame -- and these too while it is off -- goes up as unit data (`0x4d11`).
//!
//! Reference: RFC 791 (the IPv4 header checksum), RFC 792 (ICMP), RFC 793 and RFC 768 (the TCP
//! and UDP pseudo-header checksums), RFC 826 (ARP), RFC 894 / RFC 1042 (the two framings).

use std::collections::BTreeMap;

use solstice_bus::declared::Declared;
use solstice_bus::ioa::{Completion, Outcome, Reply};

use crate::lan::{
    param_known, response_blob, ArpEntry, Interface, IpFraming, ARP_CACHE, ARP_CACHE_ASSIST_OFF, ARP_CACHE_MAX, ARP_CACHE_BLOCK_LEN, ARP_CACHE_NOT_OURS, ARP_CACHE_UNRESOLVED,
    ARP_DELETE_DEFAULT, ARP_IDLE_DEFAULT, ARP_IDLE_UNIT, IP_ASSIST_OFF, IP_RECEIVED, IP_RECEIVED_LEN, IP_SEND, IP_SEND_ENTRY_LEN, PARAM_ARP_DELETE, PARAM_ARP_IDLE, PARAM_ARP_INTERVAL, PARAM_ARP_RETRIES, PARAM_BAD_LENGTH, PARAM_GROUPS, PARAM_INTERFACE,
    PARAM_INTERFACE_OTHER, PARAM_IP_ASSIST, PARAM_LOCAL, PARAM_PROXY_ARP, PARAM_RESET, PARAM_UNKNOWN, SAP_SNAP, SET_PARAMETERS,
};

use super::port::{AcmeSap, SAP_TYPE_USER};

/// The checksum-fill parameters and what each fills in.
pub const FILL_IP_HEADER: u16 = 0x0302;
pub const FILL_ICMP: u16 = 0x0304;
pub const FILL_TCP: u16 = 0x0501;
pub const FILL_UDP: u16 = 0x0601;

/// The guest steps of one tick of the IP assist's ARP timer, whose count parameters `0x0102`
/// (an entry's idle timeout, in units of the RISC port's [`ARP_IDLE_UNIT`] ticks), `0x0104`
/// (ticks between requests) and `0x0105` (requests after the first) set; `0x0103` 1 deletes an
/// entry whose idle timer runs out, else it is asked for again (the RISC port's
/// [`PARAM_ARP_IDLE`] says how each works).
pub const ARP_TICK_STEPS: Declared<u64> = Declared::new(
    200_000,
    "declared — one 100 ms tick of the 2617's ARP timer in guest steps (the CISC port runs on the step count, not the time base); STRTCP's 0x0104 of 0x0a asks again every 2,000,000 steps",
);
/// The ARP timer's values until the system sets them.
pub const ARP_INTERVAL_DEFAULT: u16 = 10;
pub const ARP_RETRIES_DEFAULT: u16 = 6;
/// Datagrams held while their next hop is asked for, at most.
pub const ARP_HELD_MAX: usize = 32;

/// The `0x0710` ops (block `+7`).
pub const ARP_OP_RESOLVE: u8 = 0x00;
pub const ARP_OP_REVERIFY: u8 = 0x01;
pub const ARP_OP_DELETE: u8 = 0x02;
pub const ARP_OP_FLUSH_DYNAMIC: u8 = 0xfe;
pub const ARP_OP_FLUSH_ALL: u8 = 0xff;

/// The tickets a held `0x0710` goes under: this prefix and a count, apart from the link
/// stations' (the RISC port's own space).
pub const ARP_CACHE_TICKET: u64 = (ARP_CACHE as u64) << 48;

/// A next hop asked for and not answered, with the datagrams waiting on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArpWait {
    pub hop: [u8; 4],
    /// The system's address the requests go from.
    pub from: [u8; 4],
    pub tries: u32,
    /// The step the next request (or, after the last, the give-up) is due.
    pub next: u64,
    pub held: Vec<Vec<u8>>,
}

/// A `0x0710` op 0 or 1 held while its address is asked for (see [`AcmeIp::arp_cache`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArpAsked {
    /// The ticket its op-end goes under.
    pub ticket: u64,
    /// The connection it came on.
    pub conn: u32,
    /// Its op: 0 resolves, 1 re-verifies a held entry.
    pub op: u8,
    /// The entry's address, and the system's the requests go from.
    pub ip: [u8; 4],
    pub from: [u8; 4],
    pub tries: u32,
    /// The step the next request (or, after the last, the give-up) is due.
    pub next: u64,
}

/// A held `0x0710` the port has completed: its op-end is due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArpDone {
    pub ticket: u64,
    pub status: u32,
    /// The entry's address, which its blob names.
    pub ip: [u8; 4],
}

/// How a `0x0710` ends: now, with its status, or held under a ticket until its address answers
/// or is given up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArpCacheEnd {
    Now(u32),
    Held(u64),
}

/// The IP assist's state: the parameters the system set and the ARP cache.
#[derive(Clone, Debug, Default)]
pub struct AcmeIp {
    /// Parameter `0x0301`.
    pub assist: bool,
    /// Every other parameter's value as last set (the checksum fills among them).
    pub params: BTreeMap<u16, Vec<u8>>,
    /// The address lists: `0x0309` the interfaces, `0x030a`, `0x030b` the other local
    /// addresses, `0x030f`, `0x0310` the multicast groups.
    pub lists: BTreeMap<u16, Vec<Interface>>,
    /// The ARP cache: address -> the station's MAC, the framing its ARP came in, when its idle
    /// timer was last reloaded and whether it is being asked for again.
    pub arp: BTreeMap<[u8; 4], ArpEntry>,
    pub waiting: Vec<ArpWait>,
    /// The connection the `0x0700` came on (the IP SAPs' own, in the CISC run).
    pub conn: Option<u32>,
    /// Datagrams dropped because their next hop never answered ARP (the RISC port's
    /// `arp_unresolved`).
    pub unresolved: u64,
    /// The `0x0710` commands held on their address's answer.
    pub asked: Vec<ArpAsked>,
    /// Those completed, their op-ends due.
    pub done: Vec<ArpDone>,
    /// The held `0x0710` commands so far: the count their tickets carry.
    pub tickets: u64,
}

/// What the IP assist does with a frame from the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Not the IP assist's: the frame is any SAP's, unit data.
    NotAssisted,
    /// Consumed (an ARP answered or learned, a datagram for another host dropped), and why.
    Consumed(String),
    /// A datagram for the system: the `0x4720` block, the datagram and the SAP it came on.
    Up(Vec<u8>, Vec<u8>, u8),
}

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

fn ip4(b: &[u8], o: usize) -> [u8; 4] {
    [b[o], b[o + 1], b[o + 2], b[o + 3]]
}

pub fn fmt_ip(a: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3])
}

/// The one's-complement sum of `data` added to `sum`, folded and complemented (RFC 1071).
///
/// # Parameters
/// * `data`: the bytes to add.  An odd last byte is padded with a zero.
/// * `sum`: the sum to start from (a pseudo-header's, or 0).
pub fn checksum(data: &[u8], sum: u32) -> u16 {
    let mut sum = u64::from(sum) + solstice_host::simd::sum_be16(data);
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Fill in the checksums `fill` names (by parameter type) of datagram `d`: the IPv4 header's,
/// and the ICMP, TCP or UDP one of a datagram that is not a fragment (a fragment's transport
/// checksum covers bytes the IOP does not have).  Returns what it filled, for the trace.
pub fn fill_checksums(d: &mut [u8], fill: impl Fn(u16) -> bool) -> Vec<&'static str> {
    let mut done = Vec::new();
    if d.len() < 20 || d[0] >> 4 != 4 {
        return done;
    }
    let ihl = (d[0] & 0x0f) as usize * 4;
    let total = (be16(d, 2) as usize).min(d.len());
    if ihl < 20 || total < ihl {
        return done;
    }
    if fill(FILL_IP_HEADER) {
        d[10..12].fill(0);
        let c = checksum(&d[..ihl], 0);
        d[10..12].copy_from_slice(&c.to_be_bytes());
        done.push("IP header");
    }
    if be16(d, 6) & 0x3fff != 0 {
        return done;
    }
    let proto = d[9];
    let pseudo = |d: &[u8], len: usize| -> u32 {
        let mut s = 0u32;
        for o in [12, 14, 16, 18] {
            s += be16(d, o) as u32;
        }
        s + proto as u32 + len as u32
    };
    let len = total - ihl;
    let (at, what, with_pseudo) = match proto {
        1 if fill(FILL_ICMP) => (2, "ICMP", false),
        6 if fill(FILL_TCP) => (16, "TCP", true),
        17 if fill(FILL_UDP) => (6, "UDP", true),
        _ => return done,
    };
    if len < at + 2 {
        return done;
    }
    d[ihl + at..ihl + at + 2].fill(0);
    let init = if with_pseudo { pseudo(d, len) } else { 0 };
    let mut c = checksum(&d[ihl..total], init);
    if proto == 17 && c == 0 {
        c = 0xffff;
    }
    d[ihl + at..ihl + at + 2].copy_from_slice(&c.to_be_bytes());
    done.push(what);
    done
}

/// An ARP packet (request `op` 1, reply 2) from `mac`/`sip`, framed `framing`.
pub fn arp_frame(framing: IpFraming, op: u16, mac: [u8; 6], sip: [u8; 4], tmac: [u8; 6], tip: [u8; 4], dst: [u8; 6]) -> Vec<u8> {
    arp_frame_hw(framing, framing.arp_hardware(), op, mac, sip, tmac, tip, dst)
}

/// [`arp_frame`] with hardware type `hw`: an answer echoes its request's.
// One argument per ARP field, as `arp_frame`, and the hardware type.
#[allow(clippy::too_many_arguments)]
fn arp_frame_hw(framing: IpFraming, hw: u16, op: u16, mac: [u8; 6], sip: [u8; 4], tmac: [u8; 6], tip: [u8; 4], dst: [u8; 6]) -> Vec<u8> {
    let mut a = Vec::with_capacity(28);
    a.extend_from_slice(&hw.to_be_bytes());
    a.extend_from_slice(&[0x08, 0x00, 0x06, 0x04]);
    a.extend_from_slice(&op.to_be_bytes());
    a.extend_from_slice(&mac);
    a.extend_from_slice(&sip);
    a.extend_from_slice(&tmac);
    a.extend_from_slice(&tip);
    framing.frame(dst, mac, 0x0806, &a)
}

impl AcmeIp {
    /// The successor in the ARP cache's MIB-II tables of `oid` (under mib-2), for a get-next
    /// (`0x0731`): the address translation table `at` (3.1.1, columns 1-3, instance
    /// `ifIndex.1.a.b.c.d`) and `ipNetToMediaTable` (4.22.1, columns 1-4, instance
    /// `ifIndex.a.b.c.d`).  The system asks each column of its interface by itself, `oid`
    /// naming the column and the interface's index, then the entry it last had: the
    /// successor is the next entry in address order in that column of that interface, or
    /// none past the last.
    pub fn arp_mib_next(&self, oid: &[u32]) -> Option<crate::lan::MibNext> {
        let (table, columns, net) = match oid {
            [3, 1, 1, ..] => (&oid[..3], 3, true),
            [4, 22, 1, ..] => (&oid[..3], 4, false),
            _ => return None,
        };
        let (&column, &if_index, after) = match &oid[3..] {
            [c, i, rest @ ..] if (1..=columns).contains(c) => (c, i, rest),
            _ => return None,
        };
        let (ip, ArpEntry { mac, .. }) = self.arp.iter().find(|(ip, _)| key(net, **ip).as_slice() > after)?;
        let mut found = [table, &[column, if_index]].concat();
        found.extend(key(net, *ip));
        let value = match column {
            1 => (0, 2, if_index.to_be_bytes().to_vec()),
            2 => (0, 4, mac.to_vec()),
            3 => (1, 0, ip.to_vec()),
            // ipNetToMediaType: dynamic, learnt from the wire
            _ => (0, 2, 3u32.to_be_bytes().to_vec()),
        };
        return Some((found, value));

        /// The instance after the interface's index: `at` names its address's type first
        /// (1, IP).
        fn key(net: bool, ip: [u8; 4]) -> Vec<u32> {
            let a = ip.iter().map(|&b| b as u32);
            if net { std::iter::once(1).chain(a).collect() } else { a.collect() }
        }
    }

    fn list(&self, t: u16) -> &[Interface] {
        self.lists.get(&t).map_or(&[], |v| v.as_slice())
    }

    pub fn interfaces(&self) -> &[Interface] {
        self.list(PARAM_INTERFACE)
    }

    /// Whether the IP assist runs: on, with an interface.
    pub fn running(&self) -> bool {
        self.assist && !self.interfaces().is_empty()
    }

    pub fn is_ours(&self, a: [u8; 4]) -> bool {
        self.interfaces().iter().any(|i| i.addr == a)
    }

    /// The directed broadcast of an interface, if its mask leaves one.
    fn directed(i: &Interface) -> Option<[u8; 4]> {
        (u32::from_be_bytes(i.mask) < 0xffff_fffe).then(|| std::array::from_fn(|k| i.addr[k] | !i.mask[k]))
    }

    pub fn is_broadcast(&self, a: [u8; 4]) -> bool {
        a == [255; 4] || self.interfaces().iter().any(|i| Self::directed(i) == Some(a))
    }

    /// Whether the system asked for checksum `t` to be filled in.
    pub fn fills(&self, t: u16) -> bool {
        self.params.get(&t).is_some_and(|v| v.iter().any(|&b| b != 0))
    }

    fn param_u16(&self, t: u16, default: u16) -> u16 {
        self.params.get(&t).filter(|v| v.len() >= 2).map_or(default, |v| be16(v, v.len() - 2))
    }

    fn interval(&self) -> u64 {
        (self.param_u16(PARAM_ARP_INTERVAL, ARP_INTERVAL_DEFAULT) as u64).max(1) * ARP_TICK_STEPS.value()
    }

    fn tries(&self) -> u32 {
        self.param_u16(PARAM_ARP_RETRIES, ARP_RETRIES_DEFAULT) as u32 + 1
    }

    /// An entry's idle timeout in steps (parameter `0x0102`; never none, so a zero cannot age
    /// an entry in a loop).
    fn idle(&self) -> u64 {
        let ticks = self.params.get(&PARAM_ARP_IDLE).filter(|v| v.len() >= 2).map_or(ARP_IDLE_DEFAULT.value() as u64, |v| be16(v, v.len() - 2) as u64 * ARP_IDLE_UNIT.value() as u64);
        (ticks * ARP_TICK_STEPS.value()).max(1)
    }

    /// Whether an entry whose idle timer runs out is deleted (parameter `0x0103` 1) rather than
    /// asked for again.
    fn deletes(&self) -> bool {
        self.params.get(&PARAM_ARP_DELETE).filter(|v| v.len() >= 2).map_or(ARP_DELETE_DEFAULT.value(), |v| be16(v, v.len() - 2) == 1)
    }

    /// When `e`'s timer next runs out: its idle timeout, or -- while it is asked for again --
    /// its next request.
    pub fn expiry(&self, e: &ArpEntry) -> u64 {
        match e.refresh {
            Some((_, next)) => next,
            None => e.learned.saturating_add(self.idle()),
        }
    }

    /// The step the IP assist's ARP timer next has work: a request (or give-up) due for a next
    /// hop or a held `0x0710`, or an entry's timer.
    pub fn next_due(&self) -> Option<u64> {
        let waiting = self.waiting.iter().map(|w| w.next);
        let asked = self.asked.iter().map(|a| a.next);
        let aged = self.arp.values().map(|e| self.expiry(e));
        waiting.chain(asked).chain(aged).min()
    }

    /// The cache's entry for `hop` at `step` while it is good, its idle timer reloaded (every
    /// lookup reloads it): one whose timer ran out is gone when `0x0103` deletes it, and good
    /// while it is asked for again otherwise.
    fn lookup(&mut self, hop: [u8; 4], step: u64) -> Option<ArpEntry> {
        let deletes = self.deletes();
        let e = *self.arp.get(&hop)?;
        if deletes && e.refresh.is_none() && self.expiry(&e) <= step {
            return None;
        }
        if let Some(x) = self.arp.get_mut(&hop) {
            x.learned = x.learned.max(step);
        }
        Some(e)
    }

    /// `ip` learned at `mac`, framed `framing`, at `step`: its idle timer loaded.
    fn learn(&mut self, ip: [u8; 4], mac: [u8; 6], framing: IpFraming, step: u64) {
        self.arp.insert(ip, ArpEntry::new(mac, framing, step));
    }

    /// The entries whose timers have run out by `step`: deleted, or asked for again -- and, after
    /// the last request unanswered, deleted.
    fn age(&mut self, saps: &[AcmeSap], mac: [u8; 6], step: u64, frames: &mut Vec<Vec<u8>>, notes: &mut Vec<String>) {
        let due: Vec<[u8; 4]> = self.arp.iter().filter(|(_, e)| self.expiry(e) <= step).map(|(a, _)| *a).collect();
        let (tries, interval, deletes) = (self.tries(), self.interval(), self.deletes());
        for ip in due {
            let Some(e) = self.arp.get(&ip).copied() else { continue };
            match e.refresh {
                None if deletes => {
                    self.arp.remove(&ip);
                    notes.push(format!("ARP entry {}: idle past its timeout, deleted (parameter 0x0103)", fmt_ip(ip)));
                }
                Some((n, _)) if n >= tries => {
                    self.arp.remove(&ip);
                    notes.push(format!("! ARP entry {}: idle past its timeout and {n} requests unanswered, deleted", fmt_ip(ip)));
                }
                r => {
                    let n = r.map_or(1, |(n, _)| n + 1);
                    if let Some(x) = self.arp.get_mut(&ip) {
                        x.refresh = Some((n, step + interval));
                    }
                    let from = self.arp_source(ip, [0; 4]);
                    frames.extend(self.ask(ip, from, saps, mac));
                    notes.push(format!("ARP entry {}: idle past its timeout, who-has ({n} of {tries})", fmt_ip(ip)));
                }
            }
        }
    }

    /// Everything forgotten: the vary-off, ENDTCP's assist off, the parameter reset.  The held
    /// `0x0710` commands complete unresolved, their op-ends kept until the port gives them.
    pub fn reset(&mut self) {
        self.give_up_asked();
        *self = AcmeIp { conn: self.conn, done: std::mem::take(&mut self.done), tickets: self.tickets, ..AcmeIp::default() };
    }

    /// The IP assist ends (the last SAP closed): [`Self::reset`], its connection forgotten too.
    pub fn end(&mut self) {
        self.reset();
        self.conn = None;
    }

    /// Every held `0x0710` completed [`ARP_CACHE_UNRESOLVED`]; how many there were.
    pub fn give_up_asked(&mut self) -> usize {
        let asked = std::mem::take(&mut self.asked);
        let n = asked.len();
        self.done.extend(asked.into_iter().map(|a| ArpDone { ticket: a.ticket, status: ARP_CACHE_UNRESOLVED.value(), ip: a.ip }));
        n
    }

    /// The held `0x0710` commands' op-ends now due, as the bus takes them.
    pub fn completions(&mut self) -> Vec<Completion> {
        std::mem::take(&mut self.done)
            .into_iter()
            .map(|d| Completion { ticket: d.ticket, status: d.status, reply: Some(Reply::Blob(arp_cache_blob(d.ip))), data_in: Vec::new() })
            .collect()
    }

    /// The connection `conn` closed: the commands held on it are the bus's to drop.
    pub fn connection_closed(&mut self, conn: u32) {
        self.asked.retain(|a| a.conn != conn);
    }

    /// `0x0700` (see [`SET_PARAMETERS`]): the list taken in order; the first parameter refused
    /// ends it, those before it taken.  `Ok((status, offset of the refused one, notes))`;
    /// `Err` a list that does not hold together (the run halts with it).
    pub fn set_parameters(&mut self, block: &[u8], data_out: &[u8], conn: u32) -> Result<(u32, u16, Vec<String>), String> {
        if block.len() < 8 {
            return Err(format!("a {:#x}-byte block", block.len()));
        }
        let (len, count) = (be16(block, 4) as usize, be16(block, 6) as usize);
        if data_out.len() < len {
            return Err(format!("{len:#x} bytes named, DATA-OUT {:#x}", data_out.len()));
        }
        let d = &data_out[..len];
        let mut notes = Vec::new();
        let mut off = 0usize;
        for _ in 0..count {
            if off + 4 > d.len() || off + 4 + be16(d, off) as usize > d.len() {
                return Err(format!("parameter at {off:#x} runs past the {len:#x}-byte list"));
            }
            let (n, t) = (be16(d, off) as usize, be16(d, off + 2));
            let v = &d[off + 4..off + 4 + n];
            let refuse = |status: u32, why: String, notes: &mut Vec<String>| {
                notes.push(format!("parameter {t:#06x} at {off:#x} refused ({status:#010x}): {why}"));
                Ok((status, off as u16, std::mem::take(notes)))
            };
            if PARAM_RESET.contains(&t) {
                let held = self.asked.len();
                self.reset();
                if held > 0 {
                    notes.push(format!("parameter {t:#06x}: the reset gives up {held} held ARP cache command(s), completed {:#010x}", ARP_CACHE_UNRESOLVED.value()));
                }
            } else if matches!(t, PARAM_INTERFACE | PARAM_INTERFACE_OTHER | PARAM_LOCAL | PARAM_PROXY_ARP | PARAM_GROUPS) {
                if n != 8 && n != 12 {
                    return refuse(PARAM_BAD_LENGTH.value(), format!("a {n}-byte value"), &mut notes);
                }
                let e = Interface { addr: ip4(v, 0), mask: ip4(v, 4) };
                let l = self.lists.entry(t).or_default();
                l.retain(|x| x.addr != e.addr);
                if e.mask != [0; 4] {
                    l.push(e);
                    notes.push(format!("parameter {t:#06x}: {} mask {} added", fmt_ip(e.addr), fmt_ip(e.mask)));
                } else {
                    notes.push(format!("parameter {t:#06x}: {} deleted", fmt_ip(e.addr)));
                }
            } else if t == PARAM_IP_ASSIST {
                self.assist = v.iter().any(|&b| b != 0);
                self.params.insert(t, v.to_vec());
            } else if param_known(t) {
                self.params.insert(t, v.to_vec());
            } else {
                return refuse(PARAM_UNKNOWN.value(), "a type the IP assist does not know".into(), &mut notes);
            }
            off += 4 + n;
        }
        if self.running() {
            self.conn = Some(conn);
        } else {
            self.arp.clear();
            self.waiting.clear();
            let held = self.give_up_asked();
            if held > 0 {
                notes.push(format!("the IP assist stopped: {held} held ARP cache command(s) given up, completed {:#010x}", ARP_CACHE_UNRESOLVED.value()));
            }
        }
        let fills: Vec<String> = [FILL_IP_HEADER, FILL_ICMP, FILL_TCP, FILL_UDP].iter().filter(|&&t| self.fills(t)).map(|t| format!("{t:04x}")).collect();
        notes.push(format!(
            "IP assist {}: interfaces {}; checksums filled in: {}",
            if self.running() { "running" } else if self.assist { "on, no interface" } else { "off" },
            self.interfaces().iter().map(|i| format!("{}/{}", fmt_ip(i.addr), fmt_ip(i.mask))).collect::<Vec<_>>().join(", "),
            if fills.is_empty() { "none".into() } else { fills.join(" ") }
        ));
        Ok((0, 0, notes))
    }

    /// The ways ARP and a group datagram go: Ethernet II while SAP 00 is open, SNAP while AA is
    /// (SNAP alone with neither, as the RISC port frames it).
    pub fn framings(saps: &[AcmeSap]) -> Vec<IpFraming> {
        let open = |s: u8| saps.iter().any(|x| x.sap == s);
        let mut v = Vec::new();
        if open(SAP_TYPE_USER) {
            v.push(IpFraming::EthernetII);
        }
        if open(SAP_SNAP) || v.is_empty() {
            v.push(IpFraming::Snap);
        }
        v
    }

    /// The system's address an ARP request for `hop` goes from.
    fn arp_source(&self, hop: [u8; 4], src: [u8; 4]) -> [u8; 4] {
        if self.is_ours(src) {
            return src;
        }
        let reaches = |i: &&Interface| (0..4).all(|k| hop[k] & i.mask[k] == i.addr[k] & i.mask[k]);
        self.interfaces().iter().find(reaches).or(self.interfaces().first()).map_or([0; 4], |i| i.addr)
    }

    fn ask(&self, hop: [u8; 4], from: [u8; 4], saps: &[AcmeSap], mac: [u8; 6]) -> Vec<Vec<u8>> {
        Self::framings(saps).into_iter().map(|f| arp_frame(f, 1, mac, from, [0; 6], hop, [0xff; 6])).collect()
    }

    /// `0x0720` (see [`IP_SEND`]): each datagram framed for its next hop, its checksums filled
    /// in as the system asked; a next hop not known asked for, its datagrams held.  The frames
    /// to send, each with a line for the trace; `Err` a block that is not descriptors.
    pub fn send(&mut self, block: &[u8], data_out: &[u8], saps: &[AcmeSap], mac: [u8; 6], step: u64) -> Result<Vec<(Vec<u8>, String)>, String> {
        if block.is_empty() || block.len() % IP_SEND_ENTRY_LEN != 0 {
            return Err(format!("a {:#x}-byte block is not whole descriptors", block.len()));
        }
        let mut data = data_out;
        let mut out = Vec::new();
        for e in block.chunks(IP_SEND_ENTRY_LEN) {
            if be16(e, 0) as usize != IP_SEND_ENTRY_LEN || be16(e, 2) != IP_SEND {
                return Err(format!("a descriptor {} not as decoded", hex(e)));
            }
            let n = be16(e, 6) as usize + be16(e, 8) as usize;
            if data.len() < n || n < 20 {
                return Err(format!("a descriptor asks {n:#x} bytes of {:#x}", data.len()));
            }
            let (hop, src) = (ip4(e, 0x0c), ip4(e, 0x10));
            let mut dgram = data[..n].to_vec();
            data = &data[n..];
            let filled = fill_checksums(&mut dgram, |t| self.fills(t));
            let what = |via: &str| {
                format!(
                    "IPv4 {n} bytes proto {} {} -> {} via {} ({via}){}",
                    dgram[9],
                    fmt_ip(ip4(&dgram, 12)),
                    fmt_ip(ip4(&dgram, 16)),
                    fmt_ip(hop),
                    if filled.is_empty() { String::new() } else { format!(", filled: {}", filled.join(", ")) }
                )
            };
            let group = if e[0x0a] & 0x01 != 0 || self.is_broadcast(hop) {
                Some([0xff; 6])
            } else if hop[0] & 0xf0 == 0xe0 {
                Some([0x01, 0x00, 0x5e, hop[1] & 0x7f, hop[2], hop[3]])
            } else {
                None
            };
            if let Some(dst) = group {
                for f in Self::framings(saps) {
                    out.push((f.frame(dst, mac, 0x0800, &dgram), what(if f == IpFraming::Snap { "group, SNAP" } else { "group, Ethernet II" })));
                }
            } else if let Some(e) = self.lookup(hop, step) {
                out.push((e.framing.frame(e.mac, mac, 0x0800, &dgram), what("ARP cache")));
            } else if let Some(w) = self.waiting.iter_mut().find(|w| w.hop == hop) {
                if w.held.len() < ARP_HELD_MAX {
                    w.held.push(dgram);
                }
            } else {
                let from = self.arp_source(hop, src);
                for f in self.ask(hop, from, saps, mac) {
                    out.push((f, format!("ARP who-has {} from {} (1 of {}), a datagram held", fmt_ip(hop), fmt_ip(from), self.tries())));
                }
                self.waiting.push(ArpWait { hop, from, tries: 1, next: step + self.interval(), held: vec![dgram] });
            }
        }
        Ok(out)
    }

    /// The next hops whose interval ran out by `step`: asked again, or after the last request
    /// given up (their datagrams dropped); so too the addresses held `0x0710` commands wait on
    /// ([`Self::arp_cache`]); and the entries whose idle timer ran out, deleted or asked for
    /// again.  The frames, and the lines for the trace.
    pub fn tick(&mut self, saps: &[AcmeSap], mac: [u8; 6], step: u64) -> (Vec<Vec<u8>>, Vec<String>) {
        let (mut frames, mut notes) = (Vec::new(), Vec::new());
        let (tries, interval) = (self.tries(), self.interval());
        // one request for an address however many commands wait on it
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.asked).into_iter().partition(|a| a.next <= step);
        self.asked = later;
        let mut asked: Vec<[u8; 4]> = Vec::new();
        for mut a in due {
            if a.tries < tries {
                a.tries += 1;
                a.next = step + interval;
                if !asked.contains(&a.ip) {
                    asked.push(a.ip);
                    frames.extend(self.ask(a.ip, a.from, saps, mac));
                    notes.push(format!("ARP cache op {:#04x} for {}: who-has ({} of {tries})", a.op, fmt_ip(a.ip), a.tries));
                }
                self.asked.push(a);
            } else {
                let mut why = format!("no answer to {} requests", a.tries);
                if a.op == ARP_OP_REVERIFY && self.arp.remove(&a.ip).is_some() {
                    why += ", its entry deleted";
                }
                notes.push(format!(
                    "! ARP cache op {:#04x} for {}: {why}; completed {:#010x} (ticket {:#x})",
                    a.op,
                    fmt_ip(a.ip),
                    ARP_CACHE_UNRESOLVED.value(),
                    a.ticket
                ));
                self.done.push(ArpDone { ticket: a.ticket, status: ARP_CACHE_UNRESOLVED.value(), ip: a.ip });
            }
        }
        let due: Vec<ArpWait> = std::mem::take(&mut self.waiting);
        for mut w in due {
            if w.next > step {
                self.waiting.push(w);
            } else if w.tries < tries {
                w.tries += 1;
                w.next = step + interval;
                // one request for an address this tick, whether commands or datagrams wait on it
                if !asked.contains(&w.hop) {
                    asked.push(w.hop);
                    frames.extend(self.ask(w.hop, w.from, saps, mac));
                    notes.push(format!("ARP who-has {} ({} of {tries})", fmt_ip(w.hop), w.tries));
                }
                self.waiting.push(w);
            } else {
                self.unresolved += w.held.len() as u64;
                notes.push(format!("! {} did not answer {} ARP requests: {} datagrams dropped", fmt_ip(w.hop), w.tries, w.held.len()));
            }
        }
        self.age(saps, mac, step, &mut frames, &mut notes);
        (frames, notes)
    }

    /// `0x0710` (see [`ARP_CACHE`]) on connection `conn` at `step`: `Ok((end, frames, note))`,
    /// the blob being always `{0xc710, the entry's address}`; `Err` what the port does not carry
    /// out (the run halts).
    ///
    /// Op 0 resolves and op 1 re-verifies; both are refused while the IP assist is off
    /// ([`ARP_CACHE_ASSIST_OFF`]) or sent from an address that is not the system's
    /// ([`ARP_CACHE_NOT_OURS`]), nothing sent.  For the system's own address the request is a
    /// gratuitous ARP the IOP hears and answers itself, so either completes 0 at once.  Op 0 for
    /// an address the cache holds completes 0 at once; otherwise the address is asked for and
    /// the command held: any ARP packet whose sender is the address completes it 0, and after
    /// the last of its requests (parameters `0x0104`/`0x0105`) it completes
    /// [`ARP_CACHE_UNRESOLVED`].  Op 1 is asked so whether or not the address is held -- the
    /// system sends it for a next hop that has stopped answering, a gateway its connections
    /// hear nothing from -- and the held entry stays in use meanwhile.  Only a packet that
    /// reloads the entry completes an op 1, so one completed 0 has a fresh entry behind it; no
    /// answer deletes the entry.  A command for an address another held command asks for joins
    /// its question rather than sending its own.  A delete or a flush neither ends a held
    /// command nor stops its requests; each completes 0 at once.  Op 0 or 1 for another of the
    /// system's addresses halts, as does any other op.
    pub fn arp_cache(&mut self, block: &[u8], saps: &[AcmeSap], mac: [u8; 6], conn: u32, step: u64) -> Result<(ArpCacheEnd, Vec<Vec<u8>>, String), String> {
        if block.len() < ARP_CACHE_BLOCK_LEN {
            return Err(format!("a {:#x}-byte block", block.len()));
        }
        let (op, ip, own) = (block[7], ip4(block, 8), ip4(block, 12));
        let what = format!("ARP cache op {op:#04x} for {} from {}", fmt_ip(ip), fmt_ip(own));
        let now = |status: u32, frames: Vec<Vec<u8>>, note: String| Ok((ArpCacheEnd::Now(status), frames, note));
        match op {
            ARP_OP_RESOLVE | ARP_OP_REVERIFY => {
                if !self.assist {
                    return now(ARP_CACHE_ASSIST_OFF.value(), Vec::new(), format!("{what}: refused, the IP assist is off"));
                }
                if !self.is_ours(own) {
                    return now(ARP_CACHE_NOT_OURS.value(), Vec::new(), format!("{what}: refused, not sent from one of the system's addresses"));
                }
                if ip == own {
                    // the system's own address: a gratuitous ARP, which the IOP hears and
                    // answers itself, so the entry resolves at once
                    let frames = self.ask(ip, own, saps, mac);
                    return now(0, frames, format!("{what}: the system's own address, a gratuitous ARP"));
                }
                if self.is_ours(ip) {
                    return Err(format!("{what}: another of the system's addresses"));
                }
                if op == ARP_OP_RESOLVE && self.lookup(ip, step).is_some() {
                    return now(0, Vec::new(), format!("{what}: held already"));
                }
                self.tickets += 1;
                let ticket = ARP_CACHE_TICKET | self.tickets;
                // a request already out for the address -- another held command's, or the one a
                // datagram for that next hop waits on -- is joined, not sent again
                let joined = self.asked.iter().find(|a| a.ip == ip).map(|a| (a.tries, a.next)).or_else(|| self.waiting.iter().find(|w| w.hop == ip).map(|w| (w.tries, w.next)));
                let (tries, next) = joined.unwrap_or((1, step + self.interval()));
                self.asked.push(ArpAsked { ticket, conn, op, ip, from: own, tries, next });
                let (frames, how) = match joined {
                    Some(_) => (Vec::new(), "joins the request already out".to_string()),
                    None => (self.ask(ip, own, saps, mac), format!("who-has (1 of {})", self.tries())),
                };
                let kept = if op == ARP_OP_REVERIFY && self.arp.contains_key(&ip) { ", its entry kept in use meanwhile" } else { "" };
                Ok((ArpCacheEnd::Held(ticket), frames, format!("{what}: {how}{kept}; the command waits on the answer (ticket {ticket:#x})")))
            }
            ARP_OP_DELETE => {
                self.arp.remove(&ip);
                now(0, Vec::new(), what)
            }
            ARP_OP_FLUSH_DYNAMIC | ARP_OP_FLUSH_ALL => {
                self.arp.clear();
                now(0, Vec::new(), what)
            }
            _ => Err(format!("{what}: op not carried out (0 resolve, 1 re-verify, 2 delete, fe/ff flush are)")),
        }
    }

    /// An ARP packet from `sip` came: every op 0 held on that address completes 0 (any opcode,
    /// whatever it names as target); an op 1 only when the packet `reloaded` its entry.  What
    /// completed, for the trace.
    fn arp_cache_answered(&mut self, sip: [u8; 4], reloaded: bool) -> String {
        if self.asked.is_empty() {
            return String::new();
        }
        let (done, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.asked).into_iter().partition(|a| a.ip == sip && (a.op == ARP_OP_RESOLVE || reloaded));
        self.asked = rest;
        let tickets: Vec<String> = done.iter().map(|a| format!("{:#x}", a.ticket)).collect();
        self.done.extend(done.into_iter().map(|a| ArpDone { ticket: a.ticket, status: 0, ip: a.ip }));
        if tickets.is_empty() {
            String::new()
        } else {
            format!("; the ARP cache command(s) waiting on it answered (ticket {})", tickets.join(", "))
        }
    }

    /// An ARP packet `a` that came `framing` from the wire: a request for one of the system's
    /// addresses answered; the sender learned when it asks or answers one of them; the
    /// datagrams held for it sent, the `0x0710` commands waiting on it completed.  The frames
    /// to send, and a line for the trace.
    /// An entry learned or updated so has its idle timer loaded at `step`.
    pub fn arp_in(&mut self, framing: IpFraming, a: &[u8], mac: [u8; 6], step: u64) -> (Vec<Vec<u8>>, String) {
        if a.len() < 28 || !matches!(be16(a, 0), 1 | 6) || a[2..6] != [0x08, 0x00, 0x06, 0x04] {
            return (Vec::new(), "an ARP packet that is not Ethernet/IPv4: ignored".into());
        }
        let op = be16(a, 6);
        let smac: [u8; 6] = a[8..14].try_into().unwrap();
        let (sip, tip) = (ip4(a, 14), ip4(a, 24));
        let heard = self.arp_cache_answered(sip, false);
        if sip == tip && matches!(op, 1 | 2) && smac != mac && smac[0] & 1 == 0 && self.arp.contains_key(&sip) {
            // a station the cache holds announcing itself (a new adapter): its entry follows
            // it, in the framing it came (RFC 826's merge); one the cache does not hold is
            // not learned so
            self.learn(sip, smac, framing, step);
            let reloaded = self.arp_cache_answered(sip, true);
            return (Vec::new(), format!("ARP entry {} updated by its gratuitous ARP: {}{heard}{reloaded}", fmt_ip(sip), mac_text(&smac)));
        }
        if !self.is_ours(tip) || !matches!(op, 1 | 2) {
            return (Vec::new(), format!("ARP op {op} from {} for {}: not the system's{heard}", fmt_ip(sip), fmt_ip(tip)));
        }
        let mut frames = Vec::new();
        let mut what = format!("ARP op {op} from {} ({}) for {}{heard}", fmt_ip(sip), mac_text(&smac), fmt_ip(tip));
        if op == 1 {
            // the request's hardware type echoed (1 or 6, either framing)
            frames.push(arp_frame_hw(framing, be16(a, 0), 2, mac, tip, smac, sip, smac));
            what += &format!(": answered, {} is-at {}", fmt_ip(tip), mac_text(&mac));
        }
        let learnable = sip != [0; 4] && !self.is_ours(sip) && smac[0] & 1 == 0 && !self.is_broadcast(sip) && sip[0] & 0xf0 != 0xe0;
        if smac != mac && learnable {
            // a full cache learns no new station (a wire of ever new senders would grow it
            // without bound); what waited on the answer goes all the same
            if self.arp.contains_key(&sip) || self.arp.len() < ARP_CACHE_MAX.value() {
                self.learn(sip, smac, framing, step);
                what += "; learned";
                what += &self.arp_cache_answered(sip, true);
            } else {
                what += &format!("; not learned, the cache holds its {} entries", self.arp.len());
            }
            if let Some(k) = self.waiting.iter().position(|w| w.hop == sip) {
                let w = self.waiting.remove(k);
                what += &format!("; {} held datagram(s) sent", w.held.len());
                frames.extend(w.held.iter().map(|d| framing.frame(smac, mac, 0x0800, d)));
            }
        }
        (frames, what)
    }

    /// An IPv4 datagram `d` that came `framing` in a frame to a group address (`group`) or to
    /// the adapter: for the system (one of its addresses, a broadcast, a multicast group) the
    /// `0x4720` block and the datagram trimmed to its length; anything else consumed.
    pub fn ip_in(&self, framing: IpFraming, group: bool, d: &[u8]) -> Taken {
        let Some(first) = self.interfaces().first().map(|i| i.addr) else { return Taken::NotAssisted };
        if d.len() < 20 || d[0] >> 4 != 4 || d[0] & 0x0f < 5 {
            return Taken::Consumed(format!("an IPv4 frame with {} bytes of datagram that is no IPv4 header: dropped", d.len()));
        }
        let ihl = (d[0] & 0x0f) as usize * 4;
        let total = be16(d, 2) as usize;
        if total < ihl || total > d.len() {
            return Taken::Consumed(format!("an IPv4 datagram of total length {total} in {} bytes: dropped", d.len()));
        }
        let d = &d[..total];
        let dst = ip4(d, 16);
        let multicast = dst[0] & 0xf0 == 0xe0;
        let bcast = self.is_broadcast(dst) || multicast;
        let local = if self.is_ours(dst) {
            dst
        } else if bcast {
            self.interfaces().iter().find(|i| Self::directed(i) == Some(dst)).map_or(first, |i| i.addr)
        } else {
            return Taken::Consumed(format!("IPv4 for {}, not the system's: dropped (no forwarding)", fmt_ip(dst)));
        };
        let proto = d[9];
        let fragment = be16(d, 6) & 0x3fff != 0;
        let headers = if fragment {
            ihl
        } else {
            match proto {
                17 => ihl + 8,
                6 if d.len() >= ihl + 13 => ihl + (d[ihl + 12] >> 4) as usize * 4,
                _ => ihl,
            }
        };
        let mut b = vec![0u8; IP_RECEIVED_LEN.value()];
        b[0..2].copy_from_slice(&(IP_RECEIVED_LEN.value() as u16).to_be_bytes());
        b[2..4].copy_from_slice(&IP_RECEIVED.value().to_be_bytes());
        b[4..6].copy_from_slice(&(total as u16).to_be_bytes());
        b[6..8].copy_from_slice(&(headers.min(total) as u16).to_be_bytes());
        b[8..12].copy_from_slice(&local);
        b[0x0c] = proto;
        b[0x0d] = 1;
        b[0x0e] = if fragment { 3 } else { 0 };
        b[0x0f] = match (bcast, multicast, group) {
            (false, _, _) => 0,
            (true, false, true) => 3,
            _ => 2,
        };
        Taken::Up(b, d.to_vec(), framing.sap())
    }
}

/// `0x0700`'s reply blob: `{+6 0xc700, +8 the offset of the first parameter not taken}`.
pub fn set_parameters_blob(offset: u16) -> [u8; 16] {
    response_blob(SET_PARAMETERS, [offset, 0, 0])
}

/// `0x0710`'s reply blob: `{+6 0xc710, +8 the entry's address}`.
pub fn arp_cache_blob(ip: [u8; 4]) -> [u8; 16] {
    response_blob(ARP_CACHE, [be16(&ip, 0), be16(&ip, 2), 0])
}

/// A `0x0720` refused while the IP assist is not running.
pub fn send_refused() -> Outcome {
    Outcome::CompleteWith { status: IP_ASSIST_OFF.value(), reply: Reply::Blob(response_blob(IP_SEND, [0, 0, 0])) }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn mac_text(m: &[u8; 6]) -> String {
    m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

solstice_formats::state_struct!(ArpWait { hop, from, tries, next, held });
solstice_formats::state_struct!(ArpAsked { ticket, conn, op, ip, from, tries, next });
solstice_formats::state_struct!(ArpDone { ticket, status, ip });
solstice_formats::state_struct!(AcmeIp { assist, params, lists, arp, waiting, conn, unresolved, asked, done, tickets });

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [0x02, 0x04, 0xac, 0x03, 0x32, 0x32];
    const HOST: [u8; 6] = [0x76, 0x1f, 0xce, 0x13, 0x35, 0x89];
    const US: [u8; 4] = [10, 99, 3, 2];
    const GW: [u8; 4] = [10, 99, 3, 1];

    fn saps() -> Vec<AcmeSap> {
        [(0xaa, 3), (0x00, 5)].iter().map(|&(sap, c)| AcmeSap { sap, kind: 1, flags: 0, correlator: c, conn: 5, registered: 0x20, reg_conn: 5 }).collect()
    }

    fn tlv(t: u16, v: &[u8]) -> Vec<u8> {
        [&(v.len() as u16).to_be_bytes()[..], &t.to_be_bytes()[..], v].concat()
    }

    /// V3R2 STRTCP's 0x0700, as a live STRTCP sends it: 23 parameters in 0x96 bytes.
    fn strtcp() -> (Vec<u8>, Vec<u8>) {
        let h = |x: u16| x.to_be_bytes().to_vec();
        let list: Vec<Vec<u8>> = vec![
            tlv(0x00ff, &h(0)),
            tlv(0x0102, &h(0x14)),
            tlv(0x0103, &h(1)),
            tlv(0x0104, &h(0x0a)),
            tlv(0x0105, &h(0x0a)),
            tlv(0x0201, &h(0)),
            tlv(0x0301, &h(1)),
            tlv(0x0302, &h(1)),
            tlv(0x0303, &h(1)),
            tlv(0x0304, &h(1)),
            tlv(0x0305, &h(1)),
            tlv(0x0306, &h(0x78)),
            tlv(0x0307, &h(5)),
            tlv(0x0308, &h(0)),
            tlv(0x030d, &h(0)),
            tlv(0x030e, &h(0)),
            tlv(0x0501, &h(1)),
            tlv(0x0502, &h(1)),
            tlv(0x0601, &h(1)),
            tlv(0x0602, &h(1)),
            tlv(0x0106, &h(0)),
            tlv(0x0309, &[10, 99, 3, 2, 255, 255, 255, 0]),
            tlv(0x030b, &[127, 0, 0, 1, 255, 0, 0, 0]),
        ];
        let d = list.concat();
        let mut b = vec![0u8; 8];
        b[0..4].copy_from_slice(&[0x00, 0x08, 0x07, 0x00]);
        b[4..6].copy_from_slice(&(d.len() as u16).to_be_bytes());
        b[6..8].copy_from_slice(&(list.len() as u16).to_be_bytes());
        (b, d)
    }

    fn running() -> AcmeIp {
        let mut ip = AcmeIp::default();
        let (b, d) = strtcp();
        ip.set_parameters(&b, &d, 5).unwrap();
        ip
    }

    #[test]
    fn strtcps_parameters_are_all_taken_checksum_filling_with_them() {
        let (b, d) = strtcp();
        assert_eq!((&b[..], d.len()), (&[0x00, 0x08, 0x07, 0x00, 0x00, 0x96, 0x00, 0x17][..], 0x96));
        let mut ip = AcmeIp::default();
        let (status, off, notes) = ip.set_parameters(&b, &d, 5).unwrap();
        assert_eq!((status, off), (0, 0));
        assert!(ip.running() && ip.conn == Some(5));
        assert_eq!(ip.interfaces(), &[Interface { addr: US, mask: [255, 255, 255, 0] }]);
        assert_eq!(ip.list(PARAM_LOCAL), &[Interface { addr: [127, 0, 0, 1], mask: [255, 0, 0, 0] }]);
        for t in [FILL_IP_HEADER, FILL_ICMP, FILL_TCP, FILL_UDP] {
            assert!(ip.fills(t), "{t:04x}");
        }
        assert!(notes.last().unwrap().contains("checksums filled in: 0302 0304 0501 0601"), "{notes:?}");
        assert_eq!(ip.interval(), 10 * ARP_TICK_STEPS.value());
        assert_eq!(ip.tries(), 11);
        // the clean reply blob: 00000000 0000 c700 0000 0000 0000 0000
        assert_eq!(set_parameters_blob(0), [0, 0, 0, 0, 0, 0, 0xc7, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn an_unknown_parameter_is_refused_with_its_offset_and_those_before_it_stay() {
        let mut ip = AcmeIp::default();
        let d = [tlv(0x0301, &[0, 1]), tlv(0x0309, &[10, 99, 3, 2, 255, 255, 255, 0]), tlv(0x0777, &[0, 0]), tlv(0x0310, &[224, 0, 0, 1, 255, 255, 255, 0])].concat();
        let b = [0x00, 0x08, 0x07, 0x00, 0x00, d.len() as u8, 0x00, 0x04];
        let (status, off, _) = ip.set_parameters(&b, &d, 5).unwrap();
        assert_eq!((status, off), (PARAM_UNKNOWN.value(), 18));
        assert!(ip.running());
        assert!(ip.list(PARAM_GROUPS).is_empty(), "the list ends at the refusal");
        // a 4-byte interface is refused for its length
        let d = tlv(0x0309, &[10, 0, 0, 1]);
        let (status, off, _) = ip.set_parameters(&[0, 8, 7, 0, 0, 8, 0, 1], &d, 5).unwrap();
        assert_eq!((status, off), (PARAM_BAD_LENGTH.value(), 0));
        // a value running past the list does not hold together
        assert!(ip.set_parameters(&[0, 8, 7, 0, 0, 6, 0, 1], &[0, 9, 3, 1, 0, 0], 5).is_err());
    }

    #[test]
    fn endtcps_zero_masks_delete_and_the_assist_off_stops_it() {
        let mut ip = running();
        ip.arp.insert(GW, ArpEntry::new(HOST, IpFraming::EthernetII, 0));
        let d = [tlv(0x030b, &[127, 0, 0, 1, 0, 0, 0, 0]), tlv(0x0309, &[10, 99, 3, 2, 0, 0, 0, 0]), tlv(0x0301, &[0, 0])].concat();
        let (status, _, _) = ip.set_parameters(&[0, 8, 7, 0, 0, d.len() as u8, 0, 3], &d, 5).unwrap();
        assert_eq!(status, 0);
        assert!(!ip.running() && ip.interfaces().is_empty() && ip.list(PARAM_LOCAL).is_empty());
        assert!(ip.arp.is_empty(), "nothing answers for the system any more");
        // STRTCP again: its 00ff resets, the same interface is no duplicate
        let (b, d) = strtcp();
        assert_eq!(ip.set_parameters(&b, &d, 5).unwrap().0, 0);
        assert_eq!(ip.interfaces().len(), 1);
    }

    /// A datagram: IPv4 from `src` to `dst`, protocol `proto`, `payload` after a 20-byte header,
    /// every checksum zero.
    fn dgram(src: [u8; 4], dst: [u8; 4], proto: u8, payload: &[u8]) -> Vec<u8> {
        let mut d = vec![0x45, 0, 0, 0, 0x12, 0x34, 0x40, 0, 64, proto, 0, 0];
        d[2..4].copy_from_slice(&((20 + payload.len()) as u16).to_be_bytes());
        d.extend_from_slice(&src);
        d.extend_from_slice(&dst);
        d.extend_from_slice(payload);
        d
    }

    #[test]
    fn checksums_are_filled_in_as_asked() {
        // an ICMP echo request: header and ICMP sums verify to zero once filled
        let mut d = dgram(US, GW, 1, &[8, 0, 0, 0, 0, 1, 0, 1, b'a', b'b', b'c']);
        let filled = fill_checksums(&mut d, |_| true);
        assert_eq!(filled, vec!["IP header", "ICMP"]);
        assert_eq!(checksum(&d[..20], 0), 0);
        assert_eq!(checksum(&d[20..], 0), 0);
        // UDP and TCP over the pseudo-header
        for (proto, at, len) in [(17u8, 6, 12), (6, 16, 24)] {
            let mut p = vec![0u8; len];
            p[0] = 0x04;
            if proto == 6 {
                p[12] = 0x50;
            }
            let mut d = dgram(US, GW, proto, &p);
            fill_checksums(&mut d, |_| true);
            let pseudo = [&US[..], &GW[..], &[0, proto][..], &(len as u16).to_be_bytes()[..]].concat();
            let s: u32 = pseudo.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]]) as u32).sum();
            assert_eq!(checksum(&d[20..], s), 0, "proto {proto}");
            assert_ne!(&d[20 + at..22 + at], &[0, 0]);
        }
        // not asked: nothing touched; a fragment: its header alone
        let mut d = dgram(US, GW, 1, &[8, 0, 0, 0]);
        assert!(fill_checksums(&mut d, |_| false).is_empty());
        assert_eq!(&d[10..12], &[0, 0]);
        let mut d = dgram(US, GW, 1, &[8, 0, 0, 0]);
        d[6] = 0x20;
        assert_eq!(fill_checksums(&mut d, |_| true), vec!["IP header"]);
        assert_eq!(&d[22..24], &[0, 0]);
    }

    fn send_block(hop: [u8; 4], d: &[u8], flags: u8) -> Vec<u8> {
        let mut e = vec![0u8; IP_SEND_ENTRY_LEN];
        e[0..4].copy_from_slice(&[0x00, 0x14, 0x07, 0x20]);
        e[6..8].copy_from_slice(&20u16.to_be_bytes());
        e[8..10].copy_from_slice(&((d.len() - 20) as u16).to_be_bytes());
        e[0x0a] = flags;
        e[0x0c..0x10].copy_from_slice(&hop);
        e[0x10..0x14].copy_from_slice(&US);
        e
    }

    #[test]
    fn a_datagram_for_an_unknown_next_hop_asks_arp_waits_and_goes_when_answered() {
        let mut ip = running();
        let d = dgram(US, GW, 1, &[8, 0, 0, 0, 0, 1, 0, 1]);
        let out = ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, 1000).unwrap();
        // ARP asked both ways (SAP 00 and AA open), nothing sent yet
        assert_eq!(out.len(), 2);
        let (f, _) = &out[0];
        assert_eq!(&f[..14], &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02, 0x04, 0xac, 0x03, 0x32, 0x32, 0x08, 0x06]);
        assert_eq!(&f[14..22], &[0, 1, 8, 0, 6, 4, 0, 1]);
        assert_eq!((&f[28..32], &f[38..42]), (&US[..], &GW[..]));
        assert_eq!(ip.waiting.len(), 1);
        // a second datagram waits on the same question
        assert!(ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, 1001).unwrap().is_empty());
        // the interval runs: asked again
        let (frames, _) = ip.tick(&saps(), MAC, 1000 + ip.interval());
        assert_eq!((frames.len(), ip.waiting[0].tries), (2, 2));
        // the gateway answers: learned, both held datagrams go to its MAC, checksums filled
        let reply = arp_frame(IpFraming::EthernetII, 2, HOST, GW, MAC, US, MAC);
        let (frames, what) = ip.arp_in(IpFraming::EthernetII, &reply[14..], MAC, 0);
        assert!(what.contains("learned") && what.contains("2 held"), "{what}");
        assert_eq!(frames.len(), 2);
        assert_eq!(&frames[0][..14], &[&HOST[..], &MAC[..], &[0x08, 0x00][..]].concat()[..]);
        assert_eq!(checksum(&frames[0][14..34], 0), 0);
        assert!(ip.waiting.is_empty());
        // now known: straight out
        let out = ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, 2000).unwrap();
        assert_eq!((out.len(), &out[0].0[..6]), (1, &HOST[..]));
    }

    #[test]
    fn an_unanswered_next_hop_is_given_up_after_its_requests() {
        let mut ip = running();
        let d = dgram(US, GW, 1, &[8, 0, 0, 0]);
        ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, 0).unwrap();
        let mut step = 0;
        for _ in 0..ip.tries() {
            step += ip.interval();
            ip.tick(&saps(), MAC, step);
        }
        assert!(ip.waiting.is_empty());
    }

    #[test]
    fn a_broadcast_goes_to_ff_both_ways_without_arp() {
        let mut ip = running();
        let d = dgram(US, [10, 99, 3, 255], 17, &[0; 8]);
        let out = ip.send(&send_block([10, 99, 3, 255], &d, 1), &d, &saps(), MAC, 0).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(&out[0].0[..6], &[0xff; 6]);
        assert_eq!(&out[1].0[12..22], &[0x00, (8 + 28) as u8, 0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x00]);
        assert!(ip.waiting.is_empty());
        // a block that is not descriptors is not taken
        assert!(ip.send(&[0; 8], &d, &saps(), MAC, 0).is_err());
    }

    #[test]
    fn an_arp_request_for_the_systems_address_is_answered_and_its_sender_learned() {
        let mut ip = running();
        let req = arp_frame(IpFraming::EthernetII, 1, HOST, GW, [0; 6], US, [0xff; 6]);
        let (frames, _) = ip.arp_in(IpFraming::EthernetII, &req[14..], MAC, 0);
        assert_eq!(frames.len(), 1);
        let r = &frames[0];
        assert_eq!(&r[..12], &[&HOST[..], &MAC[..]].concat()[..]);
        assert_eq!(&r[20..22], &[0, 2]);
        assert_eq!((&r[22..28], &r[28..32], &r[32..38], &r[38..42]), (&MAC[..], &US[..], &HOST[..], &GW[..]));
        assert_eq!(ip.arp.get(&GW).map(|e| (e.mac, e.framing)), Some((HOST, IpFraming::EthernetII)));
        // a question for another host: not answered, not learned
        let mut ip = running();
        let req = arp_frame(IpFraming::EthernetII, 1, HOST, GW, [0; 6], [10, 99, 3, 9], [0xff; 6]);
        assert!(ip.arp_in(IpFraming::EthernetII, &req[14..], MAC, 0).0.is_empty());
        assert!(ip.arp.is_empty());
    }

    fn blk(op: u8, t: [u8; 4], own: [u8; 4]) -> Vec<u8> {
        [&[0x00, 0x10, 0x07, 0x10, 0x01, 0x00, 0x00, op][..], &t[..], &own[..]].concat()
    }

    /// `0x0710` op `op` for `t` from the system's address, on connection 5 at `step`.
    fn arp_cache(ip: &mut AcmeIp, op: u8, t: [u8; 4], step: u64) -> (ArpCacheEnd, Vec<Vec<u8>>) {
        let (end, frames, _) = ip.arp_cache(&blk(op, t, US), &saps(), MAC, 5, step).unwrap();
        (end, frames)
    }

    /// An ARP packet in from the wire, Ethernet II.
    fn hear(ip: &mut AcmeIp, op: u16, smac: [u8; 6], sip: [u8; 4], tip: [u8; 4]) -> String {
        let f = arp_frame(IpFraming::EthernetII, op, smac, sip, if op == 2 { MAC } else { [0; 6] }, tip, if op == 2 { MAC } else { [0xff; 6] });
        ip.arp_in(IpFraming::EthernetII, &f[14..], MAC, 0).1
    }

    /// The ticks of the ARP timer from `start` past the last request's interval.
    fn give_up_steps(ip: &AcmeIp, start: u64) -> Vec<u64> {
        (1..=ip.tries() as u64).map(|k| start + k * ip.interval()).collect()
    }

    #[test]
    fn arp_cache_ops_as_strtcp_and_endtcp_send_them() {
        let mut ip = running();
        let ac = |ip: &mut AcmeIp, op: u8, t: [u8; 4], own: [u8; 4]| ip.arp_cache(&blk(op, t, own), &saps(), MAC, 5, 0);
        // op 2 then op 0 for the interface's own address: a gratuitous ARP, completed 0
        assert_eq!(ac(&mut ip, 2, US, US).unwrap().0, ArpCacheEnd::Now(0));
        let (end, frames, _) = ac(&mut ip, 0, US, US).unwrap();
        assert_eq!((end, frames.len()), (ArpCacheEnd::Now(0), 2));
        assert_eq!((&frames[0][28..32], &frames[0][38..42]), (&US[..], &US[..]));
        assert_eq!(arp_cache_blob(US), [0, 0, 0, 0, 0, 0, 0xc7, 0x10, 10, 99, 3, 2, 0, 0, 0, 0]);
        // so is op 1 for it
        assert_eq!(ac(&mut ip, 1, US, US).unwrap().0, ArpCacheEnd::Now(0));
        // a held entry resolves at once
        ip.arp.insert(GW, ArpEntry::new(HOST, IpFraming::EthernetII, 0));
        assert_eq!(ac(&mut ip, 0, GW, US).unwrap().0, ArpCacheEnd::Now(0));
        // ENDTCP's op 0 from an address no longer the system's: refused, nothing sent
        let (end, frames, _) = ac(&mut ip, 0, [10, 1, 1, 1], [10, 1, 1, 1]).unwrap();
        assert_eq!((end, frames.len()), (ArpCacheEnd::Now(ARP_CACHE_NOT_OURS.value()), 0));
        assert_eq!(ac(&mut ip, 0xff, [0; 4], US).unwrap().0, ArpCacheEnd::Now(0));
        assert!(ip.arp.is_empty());
        // another of the system's addresses, and an op it does not know, halt
        let mut two = running();
        let d = tlv(0x0309, &[10, 99, 3, 9, 255, 255, 255, 0]);
        two.set_parameters(&[0, 8, 7, 0, 0, d.len() as u8, 0, 1], &d, 5).unwrap();
        for op in [0, 1] {
            assert!(two.arp_cache(&blk(op, [10, 99, 3, 9], US), &saps(), MAC, 5, 0).is_err());
        }
        assert!(ac(&mut ip, 3, GW, US).is_err());
        assert!(ip.asked.is_empty() && ip.done.is_empty());
    }

    #[test]
    fn an_arp_cache_resolve_of_an_address_not_held_asks_and_waits_on_its_answer() {
        let mut ip = running();
        let (end, frames) = arp_cache(&mut ip, 0, GW, 100);
        let ArpCacheEnd::Held(ticket) = end else { panic!("{end:?}") };
        assert_eq!(ticket >> 48, ARP_CACHE as u64);
        assert_eq!(frames.len(), 2, "who-has, Ethernet II and SNAP");
        assert_eq!((&frames[0][28..32], &frames[0][38..42]), (&US[..], &GW[..]));
        assert!(ip.completions().is_empty(), "no op-end yet");
        // an ARP packet from another station completes nothing
        hear(&mut ip, 1, [2, 0, 0, 0, 0, 7], [10, 99, 3, 7], US);
        assert!(ip.done.is_empty());
        // its answer: learned, the command completes 0 with its blob
        let what = hear(&mut ip, 2, HOST, GW, US);
        assert!(what.contains("answered"), "{what}");
        assert_eq!(ip.arp.get(&GW).map(|e| (e.mac, e.framing)), Some((HOST, IpFraming::EthernetII)));
        let c = ip.completions();
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].ticket, c[0].status), (ticket, 0));
        assert_eq!(c[0].reply, Some(Reply::Blob(arp_cache_blob(GW))));
        assert!(ip.asked.is_empty() && ip.completions().is_empty());
        // any ARP packet from the address answers an op 0, whatever it names as its target
        let (end, _) = arp_cache(&mut ip, 0, [10, 99, 3, 5], 200);
        assert!(matches!(end, ArpCacheEnd::Held(_)));
        hear(&mut ip, 1, [2, 0, 0, 0, 0, 5], [10, 99, 3, 5], [10, 99, 3, 6]);
        assert_eq!(ip.completions().iter().map(|c| c.status).collect::<Vec<_>>(), vec![0]);
        assert!(!ip.arp.contains_key(&[10, 99, 3, 5]), "heard, not learned");
    }

    #[test]
    fn an_arp_cache_resolve_nobody_answers_completes_unresolved_after_the_last_request() {
        let mut ip = running();
        let (end, _) = arp_cache(&mut ip, 0, GW, 0);
        let ArpCacheEnd::Held(ticket) = end else { panic!() };
        let steps = give_up_steps(&ip, 0);
        let (last, asks) = steps.split_last().unwrap();
        let mut sent = 2;
        for &at in asks {
            let (frames, _) = ip.tick(&saps(), MAC, at);
            sent += frames.len();
            assert!(ip.done.is_empty(), "asked again at {at}");
        }
        assert_eq!(sent, 2 * ip.tries() as usize, "{} requests, each way", ip.tries());
        let (frames, notes) = ip.tick(&saps(), MAC, *last);
        assert!(frames.is_empty());
        assert!(notes.iter().any(|n| n.starts_with("! ") && n.contains("no answer")), "{notes:?}");
        let c = ip.completions();
        assert_eq!((c.len(), c[0].ticket, c[0].status), (1, ticket, ARP_CACHE_UNRESOLVED.value()));
        assert!(ip.asked.is_empty() && ip.arp.is_empty());
    }

    #[test]
    fn an_arp_cache_re_verify_asks_a_held_address_again_and_keeps_it_in_use_while_it_answers() {
        // the system sends op 1 for its gateway when the gateway's traffic stops coming back
        let mut ip = running();
        ip.arp.insert(GW, ArpEntry::new(HOST, IpFraming::EthernetII, 0));
        let (end, frames) = arp_cache(&mut ip, 1, GW, 0);
        assert!(matches!(end, ArpCacheEnd::Held(_)), "held, but asked again");
        assert_eq!(frames.len(), 2);
        assert!(ip.arp.contains_key(&GW), "the entry stays in use meanwhile");
        // a datagram for the gateway goes to the held entry, not held for ARP
        let mut d = vec![0x45, 0, 0, 28, 0, 1, 0, 0, 64, 1, 0, 0, 10, 99, 3, 2, 10, 99, 3, 1];
        d.extend_from_slice(&[8, 0, 0, 0, 0, 1, 0, 1]);
        let mut e = vec![0u8; IP_SEND_ENTRY_LEN];
        e[0..4].copy_from_slice(&[0x00, 0x14, 0x07, 0x20]);
        e[6..10].copy_from_slice(&[0, 20, 0, 8]);
        e[0x0c..0x10].copy_from_slice(&GW);
        e[0x10..0x14].copy_from_slice(&US);
        let out = ip.send(&e, &d, &saps(), MAC, 10).unwrap();
        assert_eq!((out.len(), &out[0].0[..6]), (1, &HOST[..]));
        assert!(ip.waiting.is_empty());
        // the gateway asks for another station: heard, not learned, so the command still waits
        hear(&mut ip, 1, HOST, GW, [10, 99, 3, 50]);
        assert!(ip.done.is_empty(), "an op 1 waits for a packet that reloads its entry");
        // its answer to the system, from a new adapter, reloads the entry and completes it
        let new = [2, 0, 0, 0, 0, 0x42];
        hear(&mut ip, 2, new, GW, US);
        assert_eq!(ip.completions().iter().map(|c| c.status).collect::<Vec<_>>(), vec![0]);
        assert_eq!(ip.arp.get(&GW).map(|e| (e.mac, e.framing)), Some((new, IpFraming::EthernetII)), "reloaded");
        // a held entry's gratuitous ARP reloads it too
        arp_cache(&mut ip, 1, GW, 20);
        hear(&mut ip, 1, HOST, GW, GW);
        assert_eq!(ip.completions().len(), 1);
        assert_eq!(ip.arp.get(&GW).map(|e| (e.mac, e.framing)), Some((HOST, IpFraming::EthernetII)));
    }

    #[test]
    fn an_arp_cache_re_verify_nobody_answers_completes_unresolved_and_deletes_the_entry() {
        let mut ip = running();
        ip.arp.insert(GW, ArpEntry::new(HOST, IpFraming::EthernetII, 0));
        let (end, _) = arp_cache(&mut ip, 1, GW, 0);
        let ArpCacheEnd::Held(ticket) = end else { panic!() };
        let mut notes = Vec::new();
        for at in give_up_steps(&ip, 0) {
            assert!(ip.arp.contains_key(&GW), "kept until it is given up");
            notes.extend(ip.tick(&saps(), MAC, at).1);
        }
        let c = ip.completions();
        assert_eq!((c.len(), c[0].ticket, c[0].status), (1, ticket, ARP_CACHE_UNRESOLVED.value()));
        assert!(ip.arp.is_empty(), "the unanswered entry is gone");
        assert!(notes.last().unwrap().contains("its entry deleted"), "{notes:?}");
        // refused as op 0 is: the IP assist off, or sent from an address not the system's
        let mut off = AcmeIp::default();
        assert_eq!(arp_cache(&mut off, 1, GW, 0).0, ArpCacheEnd::Now(ARP_CACHE_ASSIST_OFF.value()));
        let (end, frames, _) = ip.arp_cache(&blk(1, GW, [10, 1, 1, 1]), &saps(), MAC, 5, 0).unwrap();
        assert_eq!((end, frames.len()), (ArpCacheEnd::Now(ARP_CACHE_NOT_OURS.value()), 0));
        assert!(off.asked.is_empty() && ip.asked.is_empty(), "nothing asked");
    }

    /// A resolve for a next hop a datagram already waits on joins that datagram's request: no
    /// second who-has at the command, and one each interval after, not one for each.
    #[test]
    fn an_arp_cache_command_for_a_hop_a_datagram_waits_on_shares_its_request() {
        let mut ip = running();
        let hop = [10, 99, 3, 7];
        ip.waiting.push(ArpWait { hop, from: US, tries: 1, next: ip.interval(), held: vec![vec![0x45; 20]] });
        let (end, frames) = arp_cache(&mut ip, 0, hop, 0);
        assert!(matches!(end, ArpCacheEnd::Held(_)), "{end:?}");
        assert!(frames.is_empty(), "joined, nothing sent");
        for at in give_up_steps(&ip, 0).into_iter().take(ip.tries() as usize - 1) {
            let sent = ip.tick(&saps(), MAC, at).0.iter().filter(|f| f[12..14] == [0x08, 0x06] && f[38..42] == hop).count();
            assert_eq!(sent, 1, "one Ethernet II who-has at {at}, for the datagram and the command");
        }
    }

    #[test]
    fn arp_cache_commands_for_one_address_share_its_requests() {
        // the system sends one for each connection that stalls on the gateway
        let mut ip = running();
        ip.arp.insert(GW, ArpEntry::new(HOST, IpFraming::EthernetII, 0));
        let (_, first) = arp_cache(&mut ip, 1, GW, 0);
        let (_, second) = arp_cache(&mut ip, 1, GW, 5);
        let (_, third) = arp_cache(&mut ip, 0, [10, 99, 3, 7], 5);
        assert_eq!((first.len(), second.len(), third.len()), (2, 0, 2), "the second joins the first's request");
        let mut sent = 0;
        for at in give_up_steps(&ip, 5) {
            sent += ip.tick(&saps(), MAC, at).0.iter().filter(|f| f[12..14] == [0x08, 0x06] && f[38..42] == GW).count();
        }
        assert_eq!(sent, ip.tries() as usize - 1, "one Ethernet II request each interval for both");
        assert_eq!(ip.completions().len(), 3, "all given up");
        assert!(ip.arp.is_empty());
        // answered, both complete with the one answer; a delete or a flush meanwhile ends neither
        let mut ip = running();
        arp_cache(&mut ip, 0, GW, 0);
        arp_cache(&mut ip, 0, GW, 0);
        assert_eq!(arp_cache(&mut ip, 2, GW, 0).0, ArpCacheEnd::Now(0));
        assert_eq!(arp_cache(&mut ip, 0xff, [0; 4], 0).0, ArpCacheEnd::Now(0));
        assert_eq!(ip.asked.len(), 2);
        hear(&mut ip, 2, HOST, GW, US);
        assert_eq!(ip.completions().iter().map(|c| c.status).collect::<Vec<_>>(), vec![0, 0]);
    }

    #[test]
    fn the_ip_assist_stopped_gives_up_its_held_arp_cache_commands() {
        for stop in [tlv(0x0301, &[0, 0]), tlv(0x00ff, &[0, 0])] {
            let mut ip = running();
            arp_cache(&mut ip, 0, GW, 0);
            let (status, _, notes) = ip.set_parameters(&[0, 8, 7, 0, 0, stop.len() as u8, 0, 1], &stop, 5).unwrap();
            assert_eq!(status, 0);
            assert!(notes.iter().any(|n| n.contains("held ARP cache command")), "{notes:?}");
            assert!(ip.asked.is_empty());
            assert_eq!(ip.completions().iter().map(|c| c.status).collect::<Vec<_>>(), vec![ARP_CACHE_UNRESOLVED.value()]);
        }
        // the last SAP's close ends the assist so; the tickets run on
        let mut ip = running();
        arp_cache(&mut ip, 0, GW, 0);
        ip.end();
        assert!(!ip.running() && ip.conn.is_none());
        assert_eq!(ip.completions().len(), 1);
        assert_eq!(ip.tickets, 1);
        // a connection closed: the commands on it are the bus's to drop
        let mut ip = running();
        arp_cache(&mut ip, 0, GW, 0);
        ip.connection_closed(4);
        assert_eq!(ip.asked.len(), 1);
        ip.connection_closed(5);
        assert!(ip.asked.is_empty() && ip.done.is_empty());
    }

    #[test]
    fn held_arp_cache_commands_round_trip_through_the_state() {
        use solstice_formats::state::{Reader, Writer};
        let mut ip = running();
        ip.arp.insert(GW, ArpEntry::new(HOST, IpFraming::EthernetII, 0));
        arp_cache(&mut ip, 1, GW, 0);
        arp_cache(&mut ip, 0, [10, 99, 3, 7], 0);
        ip.done.push(ArpDone { ticket: ARP_CACHE_TICKET | 9, status: ARP_CACHE_UNRESOLVED.value(), ip: [10, 99, 3, 8] });
        let mut w = Writer::new();
        w.put(&ip);
        let bytes = w.into_bytes();
        let mut r = Reader::new(&bytes, "the IP assist");
        let mut back: AcmeIp = r.get().unwrap();
        r.finish().unwrap();
        assert_eq!((&back.asked, &back.done, back.tickets), (&ip.asked, &ip.done, ip.tickets));
        // and goes on as the saved one would: the gateway's answer completes its re-verify
        hear(&mut back, 2, HOST, GW, US);
        let c = back.completions();
        assert_eq!(c.iter().map(|c| (c.ticket, c.status)).collect::<Vec<_>>(), vec![(ARP_CACHE_TICKET | 9, ARP_CACHE_UNRESOLVED.value()), (ip.asked[0].ticket, 0)]);
    }

    /// The frames among `frames` that are ARP requests for `ip`.
    fn who_has(frames: &[Vec<u8>], ip: [u8; 4]) -> usize {
        frames.iter().filter(|f| IpFraming::parse(f).is_some_and(|(_, kind, a)| kind == 0x0806 && a[6..8] == [0, 1] && a[24..28] == ip)).count()
    }

    /// V3R2's STRTCP sets the ARP timers it takes from its ARP cache timeout (CHGTCPA ARPTIMO,
    /// 5 minutes as shipped): `0x0102` 0x14 -- 20 units of 150 ticks, 15 s each -- and `0x0103`
    /// 1, deleted then (seen on the wire of a live STRTCP; ARPTIMO(7) sends 0x1c).
    #[test]
    fn strtcps_arp_timers_age_an_entry_for_five_minutes_and_delete_it() {
        let mut ip = AcmeIp::default();
        assert_eq!((ip.idle(), ip.deletes()), (ARP_IDLE_DEFAULT.value() as u64 * ARP_TICK_STEPS.value(), false), "the defaults");
        let (b, d) = strtcp();
        ip.set_parameters(&b, &d, 5).unwrap();
        assert_eq!(ip.params.get(&PARAM_ARP_IDLE).map(Vec::as_slice), Some(&[0x00, 0x14][..]));
        assert_eq!(ip.idle(), 20 * 150 * ARP_TICK_STEPS.value());
        assert_eq!(ip.idle(), 5 * 60 * 10 * ARP_TICK_STEPS.value(), "5 minutes of 100 ms ticks");
        assert!(ip.deletes());
        let seven = [tlv(PARAM_ARP_IDLE, &[0, 0x1c])].concat();
        ip.set_parameters(&[0, 8, 7, 0, 0, seven.len() as u8, 0, 1], &seven, 5).unwrap();
        assert_eq!(ip.idle(), 7 * 60 * 10 * ARP_TICK_STEPS.value());
    }

    #[test]
    fn an_arp_entry_idle_past_its_timeout_is_deleted_when_0103_says_so_and_a_lookup_reloads_it() {
        let mut ip = running();
        let idle = ip.idle();
        let d = dgram(US, GW, 1, &[8, 0, 0, 0]);
        let t0 = 1000;
        hear_at(&mut ip, GW, t0);
        assert_eq!(ip.arp.get(&GW).map(|e| (e.learned, e.refresh)), Some((t0, None)));
        assert_eq!(ip.next_due(), Some(t0 + idle), "the entry's timer is the IP assist's next");
        // used just before it runs out: the lookup reloads its idle timer
        let t1 = t0 + idle - 1;
        assert_eq!(ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, t1).unwrap().len(), 1);
        let (frames, notes) = ip.tick(&saps(), MAC, t0 + idle);
        assert!(frames.is_empty() && notes.is_empty() && ip.arp.contains_key(&GW), "reloaded by the lookup");
        // idle a whole timeout after that: deleted, nothing asked, and the next datagram asks
        assert_eq!(ip.next_due(), Some(t1 + idle));
        let (frames, notes) = ip.tick(&saps(), MAC, t1 + idle);
        assert!(frames.is_empty() && ip.arp.is_empty(), "deleted, not asked for");
        assert!(notes.iter().any(|n| n.contains("idle past its timeout, deleted")), "{notes:?}");
        let out = ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, t1 + idle + 1).unwrap();
        assert_eq!(out.len(), 2, "asked for again: Ethernet II and SNAP, both SAPs open");
        assert_eq!(ip.waiting.len(), 1);
        // an entry past its timeout is not used even before the timer has come round to it: the
        // datagram asks, and a resolve waits on the answer
        hear_at(&mut ip, GW, t1 + idle + 2);
        let late = t1 + 2 * idle + 2;
        let out = ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, late).unwrap();
        assert_eq!(who_has(&out.into_iter().map(|(f, _)| f).collect::<Vec<_>>(), GW), 2);
        assert!(matches!(arp_cache(&mut ip, ARP_OP_RESOLVE, GW, late).0, ArpCacheEnd::Held(_)));
    }

    #[test]
    fn an_arp_entry_idle_past_its_timeout_is_asked_for_again_by_default_and_kept_while_it_answers() {
        let mut ip = running();
        // without 0x0103: asked for again, 0x0104 apart, 0x0105 more times
        let off = tlv(PARAM_ARP_DELETE, &[0, 0]);
        ip.set_parameters(&[0, 8, 7, 0, 0, off.len() as u8, 0, 1], &off, 5).unwrap();
        let (idle, interval, tries) = (ip.idle(), ip.interval(), ip.tries());
        assert!(!ip.deletes());
        hear_at(&mut ip, GW, 0);
        assert!(ip.tick(&saps(), MAC, idle - 1).0.is_empty());
        let (frames, _) = ip.tick(&saps(), MAC, idle);
        assert_eq!(who_has(&frames, GW), 2, "asked for again, each way");
        // still good meanwhile: a datagram goes straight to it
        let d = dgram(US, GW, 1, &[8, 0, 0, 0]);
        let out = ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, idle + 1).unwrap();
        assert_eq!((out.len(), &out[0].0[..6]), (1, &HOST[..]));
        assert!(ip.waiting.is_empty());
        // it answers: the entry is reloaded, nothing more is asked
        let answered = idle + 2;
        hear_at(&mut ip, GW, answered);
        assert_eq!(ip.arp.get(&GW).map(|e| (e.learned, e.refresh)), Some((answered, None)));
        assert!(ip.tick(&saps(), MAC, answered + 20 * interval).0.is_empty());
        // idle again, and nobody answers: 0x0105 + 1 requests, then deleted
        let t = answered + idle;
        let (mut sent, mut notes) = (0, Vec::new());
        for k in 0..=tries as u64 {
            let (f, n) = ip.tick(&saps(), MAC, t + k * interval);
            sent += who_has(&f, GW);
            notes.extend(n);
        }
        assert_eq!(sent, 2 * tries as usize);
        assert!(ip.arp.is_empty(), "given up: deleted");
        assert!(notes.iter().any(|n| n.starts_with("! ") && n.contains(&format!("{tries} requests unanswered, deleted"))), "{notes:?}");
    }

    /// GW's answer to the system's request, heard at `step`.
    fn hear_at(ip: &mut AcmeIp, from: [u8; 4], step: u64) {
        let f = arp_frame(IpFraming::EthernetII, 2, HOST, from, MAC, US, MAC);
        ip.arp_in(IpFraming::EthernetII, &f[14..], MAC, step);
    }

    #[test]
    fn an_aging_arp_cache_round_trips_through_the_state() {
        use solstice_formats::state::{Reader, Writer};
        let mut ip = running();
        let off = tlv(PARAM_ARP_DELETE, &[0, 0]);
        ip.set_parameters(&[0, 8, 7, 0, 0, off.len() as u8, 0, 1], &off, 5).unwrap();
        let (idle, interval) = (ip.idle(), ip.interval());
        hear_at(&mut ip, GW, 0);
        hear_at(&mut ip, [10, 99, 3, 7], 50);
        ip.tick(&saps(), MAC, idle);
        assert_eq!(ip.arp.get(&GW).and_then(|e| e.refresh), Some((1, idle + interval)), "GW asked for again");
        let mut w = Writer::new();
        w.put(&ip);
        let bytes = w.into_bytes();
        let mut r = Reader::new(&bytes, "the IP assist");
        let mut back: AcmeIp = r.get().unwrap();
        r.finish().unwrap();
        assert_eq!((&back.arp, &back.params), (&ip.arp, &ip.params));
        // and ages on as the saved one would: the other's idle timer runs out, GW is asked a
        // second time
        assert_eq!(back.next_due(), Some(50 + idle));
        let (frames, _) = back.tick(&saps(), MAC, 50 + idle);
        assert_eq!((who_has(&frames, [10, 99, 3, 7]), who_has(&frames, GW)), (2, 0));
        let (frames, _) = back.tick(&saps(), MAC, idle + interval);
        assert_eq!(who_has(&frames, GW), 2);
        assert_eq!(back.arp.get(&GW).and_then(|e| e.refresh), Some((2, idle + 2 * interval)));
    }

    #[test]
    fn a_datagram_for_the_system_goes_up_as_4720_and_another_hosts_does_not() {
        let ip = running();
        let echo = dgram(GW, US, 1, &[0, 0, 0, 0, 0, 1, 0, 1]);
        let mut padded = echo.clone();
        padded.extend_from_slice(&[0; 10]);
        let Taken::Up(b, d, sap) = ip.ip_in(IpFraming::EthernetII, false, &padded) else { panic!() };
        assert_eq!(sap, 0x00);
        assert_eq!(d, echo, "trimmed to its total length");
        assert_eq!(&b[..], &[0x00, 0x12, 0x47, 0x20, 0x00, 28, 0x00, 20, 10, 99, 3, 2, 1, 1, 0, 0, 0, 0][..]);
        // a directed broadcast in a broadcast frame: class 3, matched to its interface
        let Taken::Up(b, ..) = ip.ip_in(IpFraming::EthernetII, true, &dgram(GW, [10, 99, 3, 255], 17, &[0; 8])) else { panic!() };
        assert_eq!((&b[8..12], b[0x0f], &b[6..8]), (&US[..], 3, &[0u8, 28][..]));
        // multicast: class 2
        let Taken::Up(b, ..) = ip.ip_in(IpFraming::EthernetII, true, &dgram(GW, [224, 0, 0, 1], 2, &[0; 8])) else { panic!() };
        assert_eq!(b[0x0f], 2);
        // another host's: consumed, not up
        assert!(matches!(ip.ip_in(IpFraming::EthernetII, false, &dgram(GW, [10, 99, 3, 9], 1, &[0; 8])), Taken::Consumed(_)));
        // no interface: not the assist's
        assert_eq!(AcmeIp::default().ip_in(IpFraming::EthernetII, false, &echo), Taken::NotAssisted);
    }
    #[test]
    fn an_unanswered_next_hops_datagrams_are_dropped_and_counted() {
        let mut ip = running();
        let d = dgram(US, GW, 1, &[8, 0, 0, 0]);
        for k in 0..3 {
            ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, k).unwrap();
        }
        assert_eq!((ip.waiting.len(), ip.waiting[0].held.len()), (1, 3), "one question for the hop, every datagram held");
        let mut step = 0;
        let mut asked = 1;
        for _ in 0..ip.tries() {
            step += ip.interval();
            let (frames, notes) = ip.tick(&saps(), MAC, step);
            asked += usize::from(!frames.is_empty());
            if ip.waiting.is_empty() {
                assert!(notes.iter().any(|n| n.starts_with("! ") && n.contains("3 datagrams dropped")), "{notes:?}");
            }
        }
        assert_eq!((asked as u32, ip.unresolved), (ip.tries(), 3));
    }

    #[test]
    fn a_duplicate_answering_for_the_systems_address_changes_nothing() {
        let mut ip = running();
        ip.arp.insert(GW, ArpEntry::new(HOST, IpFraming::EthernetII, 0));
        let before = ip.arp.clone();
        // another station answering for the system's address: not answered, not learned
        let a = arp_frame(IpFraming::EthernetII, 2, [2, 0, 0, 0, 0, 0x99], US, MAC, US, MAC);
        let (frames, _) = ip.arp_in(IpFraming::EthernetII, &a[14..], MAC, 0);
        assert!(frames.is_empty());
        assert_eq!(ip.arp, before);
    }

    #[test]
    fn an_answer_to_nobody_or_a_gratuitous_arp_is_not_learned() {
        let mut ip = running();
        // an answer to another host, and a station announcing itself
        let to_other = arp_frame(IpFraming::EthernetII, 2, HOST, GW, [2, 0, 0, 0, 0, 7], [10, 99, 3, 9], [2, 0, 0, 0, 0, 7]);
        let garp = arp_frame(IpFraming::EthernetII, 1, HOST, GW, [0; 6], GW, [0xff; 6]);
        for a in [to_other, garp] {
            assert!(ip.arp_in(IpFraming::EthernetII, &a[14..], MAC, 0).0.is_empty());
        }
        assert!(ip.arp.is_empty());
    }

    /// A station the cache holds announces a new adapter (its gratuitous ARP, here in SNAP): the
    /// entry follows it, in its framing, and its datagrams go there.  A station the cache does
    /// not hold is not learned so, nor does an answer to someone else move an entry.
    #[test]
    fn a_gratuitous_arp_from_a_station_the_cache_holds_updates_its_entry() {
        let mut ip = running();
        let new = [2, 0, 0, 0, 0, 0x11];
        ip.arp.insert(GW, ArpEntry::new(HOST, IpFraming::EthernetII, 0));
        let garp = arp_frame(IpFraming::Snap, 1, new, GW, [0; 6], GW, [0xff; 6]);
        let (framing, _, a) = IpFraming::parse(&garp).unwrap();
        let (frames, what) = ip.arp_in(framing, a, MAC, 0);
        assert!(frames.is_empty(), "nothing answered");
        assert_eq!(ip.arp.get(&GW).map(|e| (e.mac, e.framing)), Some((new, IpFraming::Snap)), "{what}");
        let other = arp_frame(IpFraming::EthernetII, 1, [2, 0, 0, 0, 0, 5], [10, 99, 3, 5], [0; 6], [10, 99, 3, 5], [0xff; 6]);
        ip.arp_in(IpFraming::EthernetII, &other[14..], MAC, 0);
        let elsewhere = arp_frame(IpFraming::EthernetII, 2, [2, 0, 0, 0, 0, 0x66], GW, [2, 0, 0, 0, 0, 9], [10, 99, 3, 9], [2, 0, 0, 0, 0, 9]);
        ip.arp_in(IpFraming::EthernetII, &elsewhere[14..], MAC, 0);
        assert!(!ip.arp.contains_key(&[10, 99, 3, 5]));
        assert_eq!(ip.arp.get(&GW).map(|e| (e.mac, e.framing)), Some((new, IpFraming::Snap)));
        let d = dgram(US, GW, 1, &[8, 0, 0, 0]);
        let out = ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, 0).unwrap();
        assert_eq!((&out[0].0[..6], &out[0].0[14..17]), (&new[..], &[0xaa, 0xaa, 0x03][..]));
    }

    #[test]
    fn a_snap_arp_request_is_answered_in_snap_with_its_hardware_type() {
        for hw in [6u16, 1] {
            let mut ip = running();
            let mut req = arp_frame(IpFraming::Snap, 1, HOST, GW, [0; 6], US, [0xff; 6]);
            let at = 14 + 8;
            req[at..at + 2].copy_from_slice(&hw.to_be_bytes());
            let (framing, _, a) = IpFraming::parse(&req).unwrap();
            let (frames, _) = ip.arp_in(framing, a, MAC, 0);
            assert_eq!(frames.len(), 1);
            let (f, kind, r) = IpFraming::parse(&frames[0]).unwrap();
            assert_eq!((f, kind, &frames[0][..6]), (IpFraming::Snap, 0x0806, &HOST[..]));
            assert_eq!(u16::from_be_bytes([r[0], r[1]]), hw, "the request's hardware type echoed");
            assert_eq!(ip.arp.get(&GW).map(|e| (e.mac, e.framing)), Some((HOST, IpFraming::Snap)));
        }
    }

    #[test]
    fn with_sap_aa_alone_the_ip_assist_asks_and_sends_in_snap() {
        let mut ip = running();
        let aa: Vec<AcmeSap> = saps().into_iter().filter(|s| s.sap == SAP_SNAP).collect();
        assert_eq!(AcmeIp::framings(&aa), [IpFraming::Snap]);
        assert_eq!(AcmeIp::framings(&[]), [IpFraming::Snap], "SNAP with neither, as the RISC port frames it");
        let d = dgram(US, GW, 1, &[8, 0, 0, 0]);
        let out = ip.send(&send_block(GW, &d, 0), &d, &aa, MAC, 0).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0].0[14..22], &[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x06]);
    }

    #[test]
    fn a_second_0309_adds_an_interface_and_the_ip_assist_answers_for_both() {
        let mut ip = running();
        let other = [10, 99, 4, 2];
        let d = tlv(0x0309, &[10, 99, 4, 2, 255, 255, 255, 0]);
        let b = [0x00, 0x08, 0x07, 0x00, 0x00, d.len() as u8, 0x00, 0x01];
        assert_eq!(ip.set_parameters(&b, &d, 5).unwrap().0, 0);
        assert_eq!(ip.interfaces().len(), 2);
        for (addr, from) in [(US, GW), (other, [10, 99, 4, 1])] {
            let req = arp_frame(IpFraming::EthernetII, 1, HOST, from, [0; 6], addr, [0xff; 6]);
            let (frames, _) = ip.arp_in(IpFraming::EthernetII, &req[14..], MAC, 0);
            assert_eq!((frames.len(), &frames[0][28..32]), (1, &addr[..]), "answered for {addr:?}");
        }
        // a zero mask deletes the one it names; the other stays
        let d = tlv(0x0309, &[10, 99, 4, 2, 0, 0, 0, 0]);
        let b = [0x00, 0x08, 0x07, 0x00, 0x00, d.len() as u8, 0x00, 0x01];
        ip.set_parameters(&b, &d, 5).unwrap();
        assert_eq!(ip.interfaces(), &[Interface { addr: US, mask: [255, 255, 255, 0] }]);
        assert!(ip.running());
    }

    #[test]
    fn a_parameter_list_that_does_not_hold_together_is_not_taken_and_a_bad_length_is_refused() {
        let mut ip = AcmeIp::default();
        // a value running past the list, a count past it, a block too short, a DATA-OUT too short
        let d = [&tlv(0x0301, &[0, 1])[..], &[0x00, 0x08, 0x03, 0x09, 10, 99]].concat();
        assert!(ip.set_parameters(&[0x00, 0x08, 0x07, 0x00, 0x00, d.len() as u8, 0x00, 0x02], &d, 5).is_err());
        let d = tlv(0x0301, &[0, 1]);
        assert!(ip.set_parameters(&[0x00, 0x08, 0x07, 0x00, 0x00, d.len() as u8, 0x00, 0x02], &d, 5).is_err());
        assert!(ip.set_parameters(&[0x00, 0x08, 0x07, 0x00], &d, 5).is_err());
        assert!(ip.set_parameters(&[0x00, 0x08, 0x07, 0x00, 0x00, 0x40, 0x00, 0x01], &d, 5).is_err());
        // an interface of 12 bytes is taken; one of 6 is refused at its offset
        let d = [tlv(0x0309, &[10, 99, 3, 2, 255, 255, 255, 0, 0, 0, 0, 0]), tlv(0x0309, &[10, 99, 5, 2, 255, 255])].concat();
        let (status, off, _) = ip.set_parameters(&[0x00, 0x08, 0x07, 0x00, 0x00, d.len() as u8, 0x00, 0x02], &d, 5).unwrap();
        assert_eq!((status, off), (PARAM_BAD_LENGTH.value(), 16));
        assert_eq!(ip.interfaces().len(), 1);
    }

    #[test]
    fn the_ip_assist_turned_on_with_no_interface_does_not_run() {
        let mut ip = AcmeIp::default();
        let d = tlv(0x0301, &[0, 1]);
        assert_eq!(ip.set_parameters(&[0x00, 0x08, 0x07, 0x00, 0x00, d.len() as u8, 0x00, 0x01], &d, 5).unwrap().0, 0);
        assert!(ip.assist && !ip.running());
        assert_eq!(ip.conn, None);
        let echo = dgram(GW, US, 1, &[0; 8]);
        assert_eq!(ip.ip_in(IpFraming::EthernetII, false, &echo), Taken::NotAssisted);
    }

    #[test]
    fn an_ip_send_that_is_not_as_decoded_is_not_taken_and_sends_nothing() {
        let mut ip = running();
        let d = dgram(US, GW, 1, &[8, 0, 0, 0]);
        let mut wrong = send_block(GW, &d, 0);
        wrong[2..4].copy_from_slice(&[0x07, 0x21]);
        assert!(ip.send(&wrong, &d, &saps(), MAC, 0).is_err(), "not a 0x0720 descriptor");
        assert!(ip.send(&send_block(GW, &d, 0), &d[..10], &saps(), MAC, 0).is_err(), "less DATA-OUT than it names");
        let mut tiny = send_block(GW, &d, 0);
        tiny[6..10].copy_from_slice(&[0, 4, 0, 4]);
        assert!(ip.send(&tiny, &d, &saps(), MAC, 0).is_err(), "shorter than an IPv4 header");
        assert!(ip.waiting.is_empty() && ip.arp.is_empty());
    }

    #[test]
    fn an_ipv4_header_that_does_not_hold_together_is_dropped_not_read_past() {
        let ip = running();
        let good = dgram(GW, US, 1, &[0; 8]);
        let mut cases = vec![good[..19].to_vec()];
        for (at, v) in [(0usize, 0x44u8), (0, 0x65), (0, 0x4f), (3, 0), (3, 19)] {
            let mut d = good.clone();
            d[at] = v;
            cases.push(d);
        }
        let mut long = good.clone();
        long[2..4].copy_from_slice(&200u16.to_be_bytes());
        cases.push(long);
        for d in cases {
            assert!(matches!(ip.ip_in(IpFraming::EthernetII, false, &d), Taken::Consumed(_)), "{d:02x?}");
        }
    }

    /// A full cache learns no new station, but the datagrams that waited on its answer go.
    #[test]
    fn a_full_cache_still_sends_what_waited_on_an_answer() {
        let mut ip = running();
        for i in 0..ARP_CACHE_MAX.value() as u32 {
            ip.arp.insert([10, 98, (i >> 8) as u8, i as u8], ArpEntry::new([2, 0, 0, 0, (i >> 8) as u8, i as u8], IpFraming::EthernetII, 0));
        }
        let d = dgram(US, GW, 1, &[8, 0, 0, 0]);
        ip.send(&send_block(GW, &d, 0), &d, &saps(), MAC, 0).unwrap();
        let reply = arp_frame(IpFraming::EthernetII, 2, HOST, GW, MAC, US, MAC);
        let (frames, what) = ip.arp_in(IpFraming::EthernetII, &reply[14..], MAC, 0);
        assert!(what.contains("not learned"), "{what}");
        assert_eq!((frames.len(), &frames[0][..6]), (1, &HOST[..]));
        assert_eq!(ip.arp.len(), ARP_CACHE_MAX.value());
        assert!(ip.waiting.is_empty());
    }
}
