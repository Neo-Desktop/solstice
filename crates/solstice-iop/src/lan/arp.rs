//! The IP assist's ARP cache (`0x0710`, and its dump `0x0712`): the entries learned from the
//! wire, the ARP timers that age and re-ask them (parameters `0x0102`-`0x0105`), the next hops
//! asked for with the datagrams waiting on them, and the `0x0710` commands parked on an answer.
//!
//! Reference: RFC 826, the ARP packet and the cache (docs/references.md).

use super::*;

/// A `0x0710`'s reply: the blob naming the entry's address `ip` (see [`ARP_CACHE`]).
fn arp_cache_blob(ip: [u8; 4]) -> Reply {
    let addr = u32::from_be_bytes(ip);
    Reply::Blob(response_blob(ARP_CACHE, [(addr >> 16) as u16, addr as u16, 0]))
}

/// `0x0710`: manage the IP assist's ARP cache.  Block (16 bytes): `+4 u16` 0 = dynamic
/// else static, `+6` priority, `+7` op (0 resolve, 1 re-verify, 2 delete, 0xfe flush the
/// dynamic entries, 0xff flush all), `+8` the entry's IPv4 address, `+0x0c` the system's
/// address the request goes out from.  Every answer carries the blob `{0xc710, the entry's
/// IPv4 address (block +8) as two halfwords}` and no DATA-IN, parked or not.
///
/// The system sends, right after every `0x0309` (an interface added or deleted), op 2 then
/// op 0 for that interface's address (`+4` 0x0100, `+8` = `+0x0c`); after a delete, the op 0
/// is sent from an address that is no longer the system's.  The system does not act on the
/// answer or wait for it.
///
/// The port refuses op 0/1 when `+0x0c` is not one of the system's addresses
/// ([`ARP_CACHE_NOT_OURS`]) or the IP assist is off ([`ARP_CACHE_ASSIST_OFF`]), sending
/// nothing.  Op 0 for an address it holds resolved completes 0 at once; otherwise it makes
/// the entry, broadcasts an ARP request from `+0x0c` for `+8` (Ethernet II, then SNAP) and
/// PARKS the command: any ARP packet whose sender is the entry's address completes it 0; after
/// the last of its requests (parameters `0x0104`/`0x0105`, see [`PARAM_ARP_IDLE`]) it completes
/// [`ARP_CACHE_UNRESOLVED`], and the entry is gone.  Op 1 asks so whether or not the address
/// is held: the OS sends it for a next hop that has stopped answering (a gateway its TCP
/// connections hear nothing from); a held entry stays in use while it is asked, and no answer
/// deletes it.  Only a packet that reloads the entry -- one the port learns from -- completes
/// an op 1, so one that completes 0 has its entry fresh.  An entry idle past its timeout is not
/// held for either op.  A command for an address already asked for -- by another parked
/// command, or by its entry's refresh -- joins that question rather than sending its own.  For the system's own address the request is a gratuitous ARP
/// the port hears and answers itself, to its own MAC, in each framing, and the command
/// completes at once.  A delete or a flush neither removes a pending entry nor ends its
/// command; each completes 0 at once.  Any other op halts, as does op 0 or 1 for another of
/// the system's addresses.  `0x0712`, a sibling command, dumps the cache
/// ([`ARP_CACHE_DUMP`]).
pub const ARP_CACHE: u16 = 0x0710;
pub const ARP_CACHE_BLOCK_LEN: usize = 0x10;
/// The IP assist's ARP timers.  The ARP timer ticks every [`ARP_TIMER_TICK`] (100 ms), and
/// four parameters set what it does:
///
/// * `0x0102`: an entry's idle timeout, the value times [`ARP_IDLE_UNIT`] ticks (STRTCP's
///   0x3c: 15 minutes).  Every lookup of the entry reloads it.
/// * `0x0103`: 1 = an entry whose idle timer runs out is deleted; else it is asked for again
///   (and kept while it is: an answer reloads it, no answer deletes it).
/// * `0x0104`: ticks between requests for an address (STRTCP's 2: 0.2 s).
/// * `0x0105`: requests after the first before the address is given up (STRTCP's 6: 7
///   requests); a `0x0710` waiting on it then completes [`ARP_CACHE_UNRESOLVED`].
///
/// Until the system sets them, the defaults: [`ARP_IDLE_DEFAULT`],
/// [`ARP_DELETE_DEFAULT`], [`ARP_INTERVAL_DEFAULT`], [`ARP_RETRIES_DEFAULT`].  The parameter
/// reset (`0x00fe`/`0x00ff`) is not read to touch them; STRTCP sets all four after it.
pub const PARAM_ARP_IDLE: u16 = 0x0102;
pub const PARAM_ARP_DELETE: u16 = 0x0103;
pub const PARAM_ARP_INTERVAL: u16 = 0x0104;
pub const PARAM_ARP_RETRIES: u16 = 0x0105;
pub const ARP_TIMER_TICK: Declared<u64> = Declared::new(
    5_120_000,
    "declared — the ARP timer ticks every 100 ms (the parameters 0x0102-0x0105 the system sets count in it: STRTCP's 0x0104 of 2 is 0.2 s); 5,120,000 time-base ticks at the reference rate 51.2 MHz, scaled to the declared clock.rate",
);
pub const ARP_IDLE_UNIT: Declared<u32> = Declared::new(
    150,
    "declared — parameter 0x0102's value counts in units of 150 ARP-timer ticks (15 s): STRTCP's 0x3c is 15 minutes, its ARP cache timeout",
);
pub const ARP_IDLE_DEFAULT: Declared<u32> = Declared::new(
    6000,
    "declared — the idle timeout for an entry before parameter 0x0102 sets one, 6000 ARP-timer ticks (10 minutes); STRTCP sets it before any entry exists",
);
pub const ARP_DELETE_DEFAULT: Declared<bool> = Declared::new(
    false,
    "declared — before parameter 0x0103 says otherwise, an entry whose idle timer runs out is asked for again, not deleted; STRTCP sets it before any entry exists",
);
pub const ARP_INTERVAL_DEFAULT: Declared<u32> = Declared::new(
    10,
    "declared — the ARP-timer ticks between requests before parameter 0x0104 sets them (1 s); STRTCP sets it before any entry exists",
);
pub const ARP_RETRIES_DEFAULT: Declared<u32> = Declared::new(
    10,
    "declared — the requests after the first before an address is given up, before parameter 0x0105 sets them (11 requests); STRTCP sets it before any entry exists",
);

/// The ARP timers in effect (see [`PARAM_ARP_IDLE`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArpTimers {
    /// An entry's idle timeout, in ARP-timer ticks.
    pub idle: u32,
    /// An entry whose idle timer runs out is deleted (else asked for again).
    pub delete: bool,
    /// ARP-timer ticks between requests.
    pub interval: u32,
    /// Requests after the first before an address is given up.
    pub retries: u32,
}

impl Default for ArpTimers {
    fn default() -> ArpTimers {
        ArpTimers {
            idle: ARP_IDLE_DEFAULT.value(),
            delete: ARP_DELETE_DEFAULT.value(),
            interval: ARP_INTERVAL_DEFAULT.value(),
            retries: ARP_RETRIES_DEFAULT.value(),
        }
    }
}

impl ArpTimers {
    /// Requests sent for an address before it is given up.
    pub fn tries(&self) -> u32 {
        self.retries.saturating_add(1)
    }
}

/// The status a parked `0x0710` completes with when its address never answered.
pub const ARP_CACHE_UNRESOLVED: Declared<u32> = Declared::new(
    0x3300_7003,
    "declared — the port completes a pending entry's 0x0710 commands with 0x33007003 when it gives the entry up; the system does not wait for the answer or act on its status",
);
/// The status of a `0x0710` op 0 sent from an address that is not one of the system's.
pub const ARP_CACHE_NOT_OURS: Declared<u32> = Declared::new(
    0x3300_7010,
    "declared — the port refuses a 0x0710 op 0/1 whose +0x0c is not in the 0x0309 list with 0x33007010; the system sends one at every ENDTCPIFC and does not act on the status",
);
/// The status of a `0x0710` op 0 while the IP assist is off.
pub const ARP_CACHE_ASSIST_OFF: Declared<u32> = Declared::new(
    0x3300_7006,
    "declared — the port refuses 0x0710 with 0x33007006 while the IP assist is off; the system does not wait for the answer or act on its status",
);
/// The tickets the port parks `0x0710` commands under: this prefix and a count, apart from any
/// other ticket the port hands the bus.
const ARP_CACHE_TICKET: u64 = (ARP_CACHE as u64) << 48;

/// `0x0712`: dump the IP assist's ARP cache (the system does not send it).  Block 4 or 8
/// bytes.  DATA-IN is one
/// [`ARP_DUMP_ENTRY_LEN`]-byte entry per resolved entry, in address order: `{u8 6, u8 0
/// dynamic or 1 static, u16 the ARP hardware type (1 Ethernet II, 6 SNAP), IPv4 address,
/// MAC, u16 0}`; the blob `{0xc712, 0, 0, u16 the entries}`.  Refused while the IP assist is
/// off ([`IP_ASSIST_OFF`]).  The port's cache holds only what it learned from the wire:
/// every entry is dynamic.
pub const ARP_CACHE_DUMP: u16 = 0x0712;
pub const ARP_DUMP_ENTRY_LEN: usize = 0x10;

/// Datagrams held while their next hop's address is asked for, at most.
pub const ARP_QUEUE_MAX: Declared<usize> = Declared::new(
    32,
    "declared — the most datagrams the IP assist holds while their next hop's address is asked for; more are dropped",
);

/// The port's ARP cache and its requests.  Its limits are the port's own, chosen so a segment
/// cannot fill the cache or rewrite it.
///
/// * The cache learns a station only from an ARP packet that asks for or answers one of the
///   system's addresses (its target address is one of them): another station's gratuitous ARP,
///   or a question for someone else, never adds an entry.  A gratuitous ARP (sender and target
///   address the same) from a station the cache already holds updates its entry -- its MAC and
///   the framing it came in: a station that changed its adapter announces the new one so.  A
///   sender naming the system's own address, 0.0.0.0, or a group MAC is not learned.
/// * It holds at most [`ARP_CACHE_MAX`] entries; learning one more forgets the one learned
///   longest ago.
/// * An entry's idle timer is reloaded when it is learned and at every lookup; when it runs
///   out the entry is deleted or asked for again, as parameters `0x0102`/`0x0103` say (see
///   [`PARAM_ARP_IDLE`]).
/// * A next hop not in the cache is asked for ONCE, and every datagram for it waits on that
///   question (at most [`ARP_QUEUE_MAX`] in all); unanswered, it is asked again as parameters
///   `0x0104`/`0x0105` say, and when the last request has had its interval the datagrams are
///   dropped and counted (`arp_unresolved`).
///
/// The times are the bus's clock -- the time base -- in ticks, written at the reference rate
/// ([`REFERENCE_RATE`], 51,200,000 a second); the port scales them to the machine's declared
/// `clock.rate`, which it is given at attach ([`LanIoa::with_clock_rate`]).
pub const ARP_CACHE_MAX: Declared<usize> = Declared::new(
    256,
    "declared — the most entries the IP assist's ARP cache holds; one more forgets the one learned longest ago",
);
/// An entry of the ARP cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArpEntry {
    pub mac: [u8; 6],
    /// How the station's ARP came: its datagrams go the same way.
    pub framing: IpFraming,
    /// When its idle timer was last reloaded (the bus's clock): learned, or looked up.
    pub learned: u64,
    /// Being asked for again after its idle timer ran out: requests sent so far, and when the
    /// next is due -- or, after the last, when it is deleted.
    pub refresh: Option<(u32, u64)>,
}

impl ArpEntry {
    /// `mac`, its ARP come `framing`, learned at `at`: its idle timer loaded.
    pub fn new(mac: [u8; 6], framing: IpFraming, at: u64) -> ArpEntry {
        ArpEntry { mac, framing, learned: at, refresh: None }
    }
}

/// A next hop the IP assist has asked for and not heard from: the datagrams waiting on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArpPending {
    pub hop: [u8; 4],
    /// The system's address the requests go out from.
    pub from: [u8; 4],
    /// Requests sent so far.
    pub tries: u32,
    /// When the next is due -- or, after the last, when the datagrams are dropped.
    pub next_try: u64,
    /// The datagrams, from their IP headers; framed as the answer comes.
    pub held: Vec<Vec<u8>>,
}

/// A `0x0710` op 0 or 1 parked while its address is asked for (see [`ARP_CACHE`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArpAsked {
    /// The bus's name for the command.
    pub ticket: u64,
    /// The connection it came on.
    pub conn: u32,
    /// Its op: 0 resolves, 1 re-verifies a held entry (see [`ARP_CACHE`]).
    pub op: u8,
    /// The entry's address, and the system's the requests go out from.
    pub ip: [u8; 4],
    pub from: [u8; 4],
    /// Requests sent so far, and when the next is due -- or, after the last, when it gives up.
    pub tries: u32,
    pub next_try: u64,
}

impl LanIoa {
    /// An ARP packet (request `op` 1 / reply 2, hardware type `hw`) from the adapter, for the
    /// system's address `sender_ip`, framed `framing` (see [`IpFraming`]).
    // One argument per ARP field the callers vary; a struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    fn arp_packet(
        &self,
        framing: IpFraming,
        hw: u16,
        op: u16,
        sender_ip: [u8; 4],
        target_mac: [u8; 6],
        target_ip: [u8; 4],
        dst: [u8; 6],
    ) -> Vec<u8> {
        let mut a = Vec::with_capacity(28);
        a.extend_from_slice(&hw.to_be_bytes());
        a.extend_from_slice(&[0x08, 0x00, 0x06, 0x04]);
        a.extend_from_slice(&op.to_be_bytes());
        a.extend_from_slice(&self.address());
        a.extend_from_slice(&sender_ip);
        a.extend_from_slice(&target_mac);
        a.extend_from_slice(&target_ip);
        framing.frame(dst, self.address(), 0x0806, &a)
    }

    /// Ask who has `hop`, from the system's `from`, each way [`Self::ip_framings`] names.
    fn arp_ask(&mut self, hop: [u8; 4], from: [u8; 4], tries: u32, step: u64) {
        for f in self.ip_framings() {
            let req = self.arp_packet(f, f.arp_hardware(), 1, from, [0; 6], hop, [0xff; 6]);
            let what = format!("ARP who-has {} ({tries} of {}, {})", fmt_ip(hop), self.ip.arp_timers.tries(), f.describe());
            self.transmit(&req, step, &what);
        }
    }

    /// `n` ticks of the LLC layer's ARP timer, in ticks of the bus's clock.
    fn arp_ticks(&self, n: u32) -> u64 {
        self.ticks(n as u64 * ARP_TIMER_TICK.value())
    }

    /// The time between ARP requests for an address (parameter 0x0104): never none, so a
    /// zero cannot make the port ask in a loop.
    fn arp_interval(&self) -> u64 {
        self.arp_ticks(self.ip.arp_timers.interval).max(1)
    }

    /// When `e`'s timer next runs out: its idle timeout, or -- while it is asked for again --
    /// its next request.
    pub(super) fn arp_expiry(&self, e: &ArpEntry) -> u64 {
        match e.refresh {
            Some((_, next)) => next,
            None => e.learned.saturating_add(self.arp_ticks(self.ip.arp_timers.idle)),
        }
    }

    /// The ARP cache's entry for `hop` at `step`, while it is good: an entry whose idle timer
    /// ran out is gone when parameter 0x0103 deletes it, and good while it is asked for again
    /// otherwise.  `None` = unknown yet.
    pub(super) fn arp_entry(&self, hop: [u8; 4], step: u64) -> Option<ArpEntry> {
        self.ip.arp
            .get(&hop)
            .filter(|e| !(self.ip.arp_timers.delete && e.refresh.is_none() && self.arp_expiry(e) <= step))
            .copied()
    }

    /// Look `hop` up at `step`: its entry while it is good, its idle timer reloaded (every
    /// lookup reloads it).
    pub(super) fn arp_lookup(&mut self, hop: [u8; 4], step: u64) -> Option<ArpEntry> {
        let e = self.arp_entry(hop, step)?;
        if let Some(x) = self.ip.arp.get_mut(&hop) {
            x.learned = x.learned.max(step);
        }
        Some(e)
    }

    /// The entries whose timers have run out by `step`: deleted, or asked for again -- and,
    /// after the last request unanswered, deleted (see [`PARAM_ARP_IDLE`]).
    pub(super) fn arp_age(&mut self, step: u64) {
        let mut due: Vec<[u8; 4]> = self.ip.arp.iter().filter(|(_, e)| self.arp_expiry(e) <= step).map(|(a, _)| *a).collect();
        due.sort();
        let tries = self.ip.arp_timers.tries();
        for ip in due {
            let Some(e) = self.ip.arp.get(&ip).copied() else { continue };
            match e.refresh {
                None if self.ip.arp_timers.delete => self.arp_delete_idle(ip, step),
                Some((n, _)) if n >= tries => {
                    self.ip.arp.remove(&ip);
                    self.notes.push(format!(
                        "{FAILED}step {step} ARP entry {}: idle past its timeout and {n} requests unanswered, deleted",
                        fmt_ip(ip)
                    ));
                }
                r => {
                    let n = r.map_or(1, |(n, _)| n + 1);
                    let next = step + self.arp_interval();
                    if let Some(x) = self.ip.arp.get_mut(&ip) {
                        x.refresh = Some((n, next));
                    }
                    let from = self.ip.arp_source(ip, [0; 4]);
                    self.arp_ask(ip, from, n, step);
                }
            }
        }
    }

    /// Delete `ip`'s entry, idle past its timeout (parameter 0x0103 says to).
    fn arp_delete_idle(&mut self, ip: [u8; 4], step: u64) {
        self.ip.arp.remove(&ip);
        self.notes.push(format!("LAN| step {step} ARP entry {}: idle past its timeout, deleted (parameter 0x0103)", fmt_ip(ip)));
    }

    /// Learn `ip` is at `mac` at `step`: the cache never holds more than [`ARP_CACHE_MAX`], so
    /// a new entry in a full cache forgets the one learned longest ago.
    pub(super) fn arp_learn(&mut self, ip: [u8; 4], mac: [u8; 6], framing: IpFraming, step: u64) {
        if !self.ip.arp.contains_key(&ip) && self.ip.arp.len() >= ARP_CACHE_MAX.value() {
            if let Some(old) = self.ip.arp.iter().min_by_key(|(a, e)| (e.learned, **a)).map(|(a, _)| *a) {
                self.ip.arp.remove(&old);
                self.notes.push(format!("{FAILED}step {step} ARP cache full: {} forgotten for {}", fmt_ip(old), fmt_ip(ip)));
            }
        }
        self.ip.arp.insert(ip, ArpEntry { mac, framing, learned: step, refresh: None });
    }

    /// Hold `body` (a datagram) for next hop `hop`: the first datagram for a hop asks for it,
    /// the rest wait on that question.
    pub(super) fn arp_hold(&mut self, hop: [u8; 4], from: [u8; 4], body: Vec<u8>, step: u64) {
        let held: usize = self.ip.arp_pending.iter().map(|p| p.held.len()).sum();
        if held >= ARP_QUEUE_MAX.value() {
            self.frames_dropped += 1;
            self.notes.push(format!("{FAILED}step {step} datagram for {} dropped: {held} already wait for ARP", fmt_ip(hop)));
            return;
        }
        if let Some(p) = self.ip.arp_pending.iter_mut().find(|p| p.hop == hop) {
            p.held.push(body);
            return;
        }
        self.ip.arp_pending.push(ArpPending {
            hop,
            from,
            tries: 1,
            next_try: step + self.arp_interval(),
            held: vec![body],
        });
        self.arp_ask(hop, from, 1, step);
    }

    /// The questions that have had their interval by `step`: asked again, or -- after the last
    /// -- given up, their datagrams dropped and counted.
    pub(super) fn arp_retry(&mut self, step: u64) {
        let (due, later): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.ip.arp_pending).into_iter().partition(|p| p.next_try <= step);
        self.ip.arp_pending = later;
        for mut p in due {
            if p.tries < self.ip.arp_timers.tries() {
                p.tries += 1;
                p.next_try = step + self.arp_interval();
                self.arp_ask(p.hop, p.from, p.tries, step);
                self.ip.arp_pending.push(p);
            } else {
                let n = p.held.len() as u64;
                self.arp_unresolved += n;
                self.frames_dropped += n;
                self.notes.push(format!(
                    "{FAILED}step {step} {} did not answer {} ARP requests: {n} datagrams dropped",
                    fmt_ip(p.hop),
                    p.tries
                ));
            }
        }
    }

    /// `0x0710` (see [`ARP_CACHE`]).
    pub(super) fn arp_cache(&mut self, cmd: &Command<'_>) -> Outcome {
        if cmd.block.len() < ARP_CACHE_BLOCK_LEN {
            return Outcome::Halt(format!("LAN| ARP-cache block not as decoded: {}", cmd.dump()));
        }
        let op = cmd.block[7];
        let ip: [u8; 4] = [cmd.block[8], cmd.block[9], cmd.block[10], cmd.block[11]];
        let own: [u8; 4] = [cmd.block[12], cmd.block[13], cmd.block[14], cmd.block[15]];
        let step = cmd.step;
        match op {
            0 | 1 => {
                // Refused: its status, the blob, nothing sent.  ENDTCPIFC and ENDTCP delete
                // the interface (0x0309, mask 0) and then send op 2 and op 0 for its address;
                // no ARP goes out then.
                let refused = if !self.ip.assist {
                    Some(("the IP assist is off", ARP_CACHE_ASSIST_OFF.value()))
                } else if !self.ip.is_ours(own) {
                    Some(("the address it is sent from is not one of the system's", ARP_CACHE_NOT_OURS.value()))
                } else {
                    None
                };
                if let Some((why, status)) = refused {
                    self.notes.push(format!(
                        "LAN| step {step} ARP cache op {op:#04x} for {} from {}: refused, {why} ({status:#010x})",
                        fmt_ip(ip),
                        fmt_ip(own)
                    ));
                    return self.arp_cache_done(ip, status);
                }
                if self.ip.is_ours(ip) && ip != own {
                    return Outcome::Halt(format!(
                        "LAN| ARP-cache op {op:#04x} for {}, another of the system's addresses, from {} is not supported: {}",
                        fmt_ip(ip),
                        fmt_ip(own),
                        cmd.dump()
                    ));
                }
                // An entry idle past its timeout is gone, though the port has not polled it yet:
                // not held for either op.
                if self.ip.arp.contains_key(&ip) && self.arp_entry(ip, step).is_none() {
                    self.arp_delete_idle(ip, step);
                }
                // Op 1 re-verifies: asked even when held, the entry kept meanwhile.
                if op == 0 && self.arp_lookup(ip, step).is_some() {
                    self.notes.push(format!("LAN| step {step} ARP cache op 0x00 for {}: held already", fmt_ip(ip)));
                    return self.arp_cache_done(ip, STATUS_PORT_CLEAN.value());
                }
                return self.arp_cache_ask(cmd.conn, op, ip, own, step);
            }
            2 => {
                self.ip.arp.remove(&ip);
            }
            // The cache holds only what the port learned from the wire: dynamic entries.  A
            // command parked on its address's answer stays parked.
            0xfe | 0xff => self.ip.arp.clear(),
            _ => {
                return Outcome::Halt(format!(
                    "LAN| ARP-cache op {op:#04x} for {} is not supported (0 resolve, 1 re-verify, 2 delete, 0xfe/0xff flush are): {}",
                    fmt_ip(ip),
                    cmd.dump()
                ))
            }
        }
        self.notes.push(format!("LAN| step {step} ARP cache op {op:#04x} for {}", fmt_ip(ip)));
        self.arp_cache_done(ip, STATUS_PORT_CLEAN.value())
    }

    /// A `0x0710` answered `status` now, its blob naming `ip`.
    fn arp_cache_done(&self, ip: [u8; 4], status: u32) -> Outcome {
        Outcome::CompleteWith { status, reply: arp_cache_blob(ip) }
    }

    /// `0x0710` op `op` for `ip` (op 0: not held): ask for it from `from`, and park the
    /// command on the answer.  For the system's own address the request is a gratuitous ARP, which the port
    /// hears itself (see [`ARP_CACHE`]): it answers it, to its own MAC, and its own
    /// request -- its sender the entry's address -- resolves the entry, so the command
    /// completes at once.  (The IOP hears its other broadcasts too; they answer nothing and
    /// resolve nothing, so the port does not feed them back.)
    ///
    /// A question already out for the address -- another parked `0x0710`'s, or the held
    /// entry's own refresh ([`Self::arp_age`]) -- is joined: the command sends nothing of its
    /// own, and shares that question's requests, and its count of them.
    fn arp_cache_ask(&mut self, conn: u32, op: u8, ip: [u8; 4], from: [u8; 4], step: u64) -> Outcome {
        self.ip.arp_tickets += 1;
        let ticket = ARP_CACHE_TICKET | self.ip.arp_tickets;
        let joined = if ip == from {
            None
        } else {
            self.ip.arp_asked
                .iter()
                .find(|a| a.ip == ip)
                .map(|a| (a.tries, a.next_try))
                .or_else(|| self.ip.arp.get(&ip).and_then(|e| e.refresh))
        };
        let (tries, next_try) = joined.unwrap_or((1, step + self.arp_interval()));
        self.ip.arp_asked.push(ArpAsked { ticket, conn, op, ip, from, tries, next_try });
        if joined.is_none() {
            let sent = self.arp_cache_request(ip, from, 1, step);
            if ip == from {
                for (framing, arp) in sent {
                    self.ip_assist_arp(framing, &arp, step);
                }
            }
        }
        if let Some(k) = self.ip.arp_done.iter().position(|c| c.ticket == ticket) {
            let c = self.ip.arp_done.remove(k);
            return Outcome::CompleteWith { status: c.status, reply: c.reply.unwrap_or_else(|| arp_cache_blob(ip)) };
        }
        let how = if joined.is_some() { "joins the request already out" } else { "asked" };
        self.notes.push(format!(
            "LAN| step {step} ARP cache op {op:#04x} for {}: {how}; the command waits on the answer (ticket {ticket:#x})",
            fmt_ip(ip)
        ));
        Outcome::Pending { ticket }
    }

    /// The broadcast request a `0x0710` sends for `ip` from `from`, each way
    /// [`Self::ip_framings`] names; returns the ARP packets sent, with their framing.
    fn arp_cache_request(&mut self, ip: [u8; 4], from: [u8; 4], tries: u32, step: u64) -> Vec<(IpFraming, Vec<u8>)> {
        let mut sent = Vec::new();
        for f in self.ip_framings() {
            let req = self.arp_packet(f, f.arp_hardware(), 1, from, [0; 6], ip, [0xff; 6]);
            let what = if ip == from {
                format!("gratuitous ARP for {} (0x0710, {})", fmt_ip(ip), f.describe())
            } else {
                format!("ARP who-has {} (0x0710, {tries} of {}, {})", fmt_ip(ip), self.ip.arp_timers.tries(), f.describe())
            };
            self.transmit(&req, step, &what);
            let at = match f {
                IpFraming::EthernetII => 14,
                IpFraming::Snap => 22,
            };
            sent.push((f, req[at..at + 28].to_vec()));
        }
        sent
    }

    /// An ARP packet from `sip` came: every op 0 parked on that address completes 0 (any
    /// opcode, whatever it names as target).  An op 1 completes only when the packet
    /// `reloaded` its entry -- learned from, or the system's own -- so a re-verify answered 0
    /// has a fresh entry behind it.
    fn arp_cache_answered(&mut self, sip: [u8; 4], reloaded: bool, step: u64) {
        let (done, rest): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.ip.arp_asked).into_iter().partition(|a| a.ip == sip && (a.op == 0 || reloaded));
        self.ip.arp_asked = rest;
        for a in done {
            self.notes.push(format!("LAN| step {step} ARP cache request for {}: answered (ticket {:#x})", fmt_ip(a.ip), a.ticket));
            self.ip.arp_done.push(Completion {
                ticket: a.ticket,
                status: STATUS_PORT_CLEAN.value(),
                reply: Some(arp_cache_blob(a.ip)),
                data_in: Vec::new(),
            });
        }
    }

    /// The parked `0x0710` commands whose interval has run by `step`: asked again, or -- after
    /// the last request -- completed [`ARP_CACHE_UNRESOLVED`], the entry (an op 1's held one)
    /// deleted.  One request goes out for an address however many commands wait on it, and
    /// none while its entry's refresh asks for it.
    pub(super) fn arp_cache_retry(&mut self, step: u64) {
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.ip.arp_asked).into_iter().partition(|a| a.next_try <= step);
        self.ip.arp_asked = later;
        let mut asked: Vec<[u8; 4]> = Vec::new();
        for mut a in due {
            if a.tries < self.ip.arp_timers.tries() {
                a.tries += 1;
                a.next_try = step + self.arp_interval();
                let refreshing = self.ip.arp.get(&a.ip).is_some_and(|e| e.refresh.is_some());
                if !refreshing && !asked.contains(&a.ip) {
                    asked.push(a.ip);
                    self.arp_cache_request(a.ip, a.from, a.tries, step);
                }
                self.ip.arp_asked.push(a);
            } else {
                let why = format!("no answer to {} requests", a.tries);
                if a.op == 1 && self.ip.arp.remove(&a.ip).is_some() {
                    self.notes.push(format!("{FAILED}step {step} ARP entry {}: re-verified unanswered, deleted", fmt_ip(a.ip)));
                }
                self.arp_cache_give_up(a, &format!("step {step}"), &why);
            }
        }
    }

    /// Complete the parked `a` [`ARP_CACHE_UNRESOLVED`], because `why`; `at` heads the note.
    pub(super) fn arp_cache_give_up(&mut self, a: ArpAsked, at: &str, why: &str) {
        self.notes.push(format!(
            "LAN| {at} ARP cache request for {}: {why}; completed {:#010x} (ticket {:#x})",
            fmt_ip(a.ip),
            ARP_CACHE_UNRESOLVED.value(),
            a.ticket
        ));
        self.ip.arp_done.push(Completion {
            ticket: a.ticket,
            status: ARP_CACHE_UNRESOLVED.value(),
            reply: Some(arp_cache_blob(a.ip)),
            data_in: Vec::new(),
        });
    }

    /// An ARP packet from the wire, in the IP assist: answer a question for one of the system's
    /// addresses, and -- only from a packet that asks for or answers one of them -- learn the
    /// sender and send what waited for it (see [`ARP_CACHE_MAX`]).
    ///
    /// `a` is the ARP packet, come `framing`: hardware type 1 or 6 either way; the reply goes the way the request came, its hardware type echoed, and the
    /// sender is learned with that framing (see [`IpFraming`]).
    pub(super) fn ip_assist_arp(&mut self, framing: IpFraming, a: &[u8], step: u64) {
        if a.len() < 28 || !matches!(a[0..2], [0, 1] | [0, 6]) || a[2..6] != [0x08, 0x00, 0x06, 0x04] {
            // Cut short, or not Ethernet/IPv4 ARP: nothing to answer or learn, but counted.
            self.arp_not_learned += 1;
            return;
        }
        let hw = u16::from_be_bytes([a[0], a[1]]);
        let op = u16::from_be_bytes([a[6], a[7]]);
        let smac: [u8; 6] = a[8..14].try_into().unwrap();
        let sip: [u8; 4] = a[14..18].try_into().unwrap();
        let tip: [u8; 4] = a[24..28].try_into().unwrap();
        if !self.ip.arp_asked.is_empty() {
            self.arp_cache_answered(sip, false, step);
        }
        if !self.ip.is_ours(tip) || !matches!(op, 1 | 2) {
            // A station the cache holds announcing itself (a gratuitous ARP): its entry follows.
            let known = self.ip.arp.get(&sip).copied();
            if let Some(old) = known.filter(|_| matches!(op, 1 | 2) && sip == tip && self.ip.learnable(sip, smac)) {
                self.arp_learn(sip, smac, framing, step);
                self.arp_cache_answered(sip, true, step);
                if (old.mac, old.framing) != (smac, framing) {
                    self.notes.push(format!(
                        "LAN| step {step} ARP entry {} updated by its gratuitous ARP: {} ({}) -> {} ({})",
                        fmt_ip(sip),
                        fmt_mac(&old.mac),
                        old.framing.describe(),
                        fmt_mac(&smac),
                        framing.describe()
                    ));
                }
                return;
            }
            // Another station's question or answer, or a gratuitous ARP of a station the cache
            // does not hold: not the system's.
            self.arp_not_learned += 1;
            return;
        }
        if op == 1 {
            let reply = self.arp_packet(framing, hw, 2, tip, smac, sip, smac);
            self.transmit(&reply, step, &format!("ARP {} is-at {} ({})", fmt_ip(tip), fmt_mac(&self.address()), framing.describe()));
        }
        if smac == self.address() && self.ip.is_ours(sip) {
            // The adapter's own gratuitous ARP (a 0x0710 for the system's address), heard
            // back: answered, as the IOP does, and nothing to learn.
            self.arp_cache_answered(sip, true, step);
            return;
        }
        if !self.ip.learnable(sip, smac) {
            // A probe, a station claiming the system's address, or a sender no datagram can go to.
            self.arp_not_learned += 1;
            self.notes.push(format!(
                "{FAILED}step {step} ARP from {} at {} for {}: not learned",
                fmt_ip(sip),
                fmt_mac(&smac),
                fmt_ip(tip)
            ));
            return;
        }
        self.arp_learn(sip, smac, framing, step);
        self.arp_cache_answered(sip, true, step);
        if let Some(k) = self.ip.arp_pending.iter().position(|p| p.hop == sip) {
            let p = self.ip.arp_pending.remove(k);
            for dgram in p.held {
                let f = framing.frame(smac, self.address(), 0x0800, &dgram);
                self.transmit(&f, step, &format!("IPv4 held for {} ({})", fmt_ip(sip), framing.describe()));
            }
        }
    }

    /// `0x0712` (see [`ARP_CACHE_DUMP`]).
    pub(super) fn arp_cache_dump(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        if !self.ip.assist {
            let blob = Reply::Blob(response_blob(ARP_CACHE_DUMP, [0, 0, 0]));
            return self.refuse(cmd, IP_ASSIST_OFF.value(), blob, "ARP-cache dump: the IP assist is off");
        }
        if !matches!(cmd.block.len(), 4 | 8) {
            return Outcome::Halt(format!("LAN| ARP-cache dump block not as decoded: {}", cmd.dump()));
        }
        let mut held: Vec<([u8; 4], ArpEntry)> =
            self.ip.arp.keys().filter_map(|ip| self.arp_entry(*ip, cmd.step).map(|e| (*ip, e))).collect();
        held.sort_by_key(|(ip, _)| *ip);
        let need = held.len() * ARP_DUMP_ENTRY_LEN;
        if data_in.capacity() < need {
            return short_data_in("ARP-cache dump", data_in.capacity(), need, cmd);
        }
        let mut out = Vec::with_capacity(need);
        for (ip, e) in &held {
            out.extend_from_slice(&[6, 0]);
            out.extend_from_slice(&e.framing.arp_hardware().to_be_bytes());
            out.extend_from_slice(ip);
            out.extend_from_slice(&e.mac);
            out.extend_from_slice(&[0, 0]);
        }
        data_in.put(&out);
        self.notes.push(format!("LAN| step {} ARP cache dumped: {} entries", cmd.step, held.len()));
        Outcome::CompleteWith {
            status: STATUS_PORT_CLEAN.value(),
            reply: Reply::Blob(response_blob(ARP_CACHE_DUMP, [0, 0, held.len() as u16])),
        }
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(ArpTimers { idle, delete, interval, retries });
solstice_formats::state_struct!(ArpEntry { mac, framing, learned, refresh });
solstice_formats::state_struct!(ArpPending { hop, from, tries, next_try, held });
solstice_formats::state_struct!(ArpAsked { ticket, conn, op, ip, from, tries, next_try });

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::tests::*;

    #[test]
    fn the_ip_assist_answers_arp_for_the_systems_address_and_sends_what_waited() {
        let (mut lan, wire) = port_with_wire();
        // SAP 00 alone: Ethernet II only (with SAP AA open too the request also goes in SNAP).
        lan.saps.retain(|s| s.sap == SAP_TYPE_USER);
        assist_on(&mut lan, [10, 99, 0, 2]);
        // An IPv4 datagram for 10.99.0.1, whose MAC is not known yet: an ARP request goes out.
        let mut block = vec![0u8; IP_SEND_ENTRY_LEN];
        block[0..2].copy_from_slice(&0x14u16.to_be_bytes());
        block[2..4].copy_from_slice(&IP_SEND.to_be_bytes());
        block[6..8].copy_from_slice(&20u16.to_be_bytes());
        block[8..10].copy_from_slice(&8u16.to_be_bytes());
        block[0x0c..0x10].copy_from_slice(&[10, 99, 0, 1]);
        block[0x10..0x14].copy_from_slice(&[10, 99, 0, 2]);
        let dgram = [0x45u8; 28];
        let cmd = crate::testing::fake_command(IP_SEND, &block, &dgram, ServiceSelector::new(0x20, 0x20));
        assert_eq!(lan.send_ip(&cmd), Outcome::Complete { status: STATUS_PORT_CLEAN.value() });
        assert_eq!(wire.sent.borrow().len(), 1);
        assert_eq!(&wire.sent.borrow()[0][12..14], &[0x08, 0x06], "an ARP request");
        // The host asks for 10.99.0.2: the port answers, learns the host, and sends the datagram.
        let host = [2, 0, 0x0a, 0x63, 0, 1];
        let mut arp = vec![0xff; 6];
        arp.extend_from_slice(&host);
        arp.extend_from_slice(&[0x08, 0x06, 0, 1, 8, 0, 6, 4, 0, 1]);
        arp.extend_from_slice(&host);
        arp.extend_from_slice(&[10, 99, 0, 1]);
        arp.extend_from_slice(&[0; 6]);
        arp.extend_from_slice(&[10, 99, 0, 2]);
        wire.deliver(arp);
        assert!(lan.tick(1_000 + WIRE_POLL_ACTIVE.value()).is_empty(), "ARP stays on the IOP");
        let sent = wire.sent.borrow();
        assert_eq!(sent.len(), 3);
        assert_eq!(&sent[1][0..6], &host);
        assert_eq!(&sent[1][20..22], &[0, 2], "an ARP reply");
        assert_eq!(&sent[1][28..32], &[10, 99, 0, 2]);
        assert_eq!(&sent[2][0..6], &host, "the datagram that waited");
        assert_eq!(&sent[2][12..14], &[0x08, 0x00]);
        assert_eq!(sent[2].len(), 60, "the 28-byte datagram, padded");
    }

    #[test]
    fn the_arp_cache_deletes_one_entry_and_flushes_all() {
        let (mut b, port, llc, _) = line_up();
        port.borrow_mut().ip.arp.insert([10, 99, 0, 1], ArpEntry { mac: [2, 0, 0, 0, 0, 1], framing: IpFraming::EthernetII, learned: 0, refresh: None });
        port.borrow_mut().ip.arp.insert([10, 99, 0, 3], ArpEntry { mac: [2, 0, 0, 0, 0, 3], framing: IpFraming::EthernetII, learned: 0, refresh: None });
        let arp = |op: u8, ip: [u8; 4]| {
            let mut blk = vec![0u8; 0x10];
            blk[0..2].copy_from_slice(&0x10u16.to_be_bytes());
            blk[2..4].copy_from_slice(&ARP_CACHE.to_be_bytes());
            blk[7] = op;
            blk[8..12].copy_from_slice(&ip);
            blk
        };
        assert_eq!(b.ring(llc, &arp(2, [10, 99, 0, 1]), &[], &[]).completed(), STATUS_PORT_CLEAN.value());
        assert_eq!(port.borrow().ip.arp.keys().copied().collect::<Vec<_>>(), [[10, 99, 0, 3]], "only the one deleted");
        assert_eq!(b.ring(llc, &arp(0xff, [0; 4]), &[], &[]).completed(), STATUS_PORT_CLEAN.value());
        assert!(port.borrow().ip.arp.is_empty(), "flushed");
    }

    /// A `0x0710` block: `op` for `ip`.
    fn arp_block(code: u16, op: u8, ip: [u8; 4]) -> Vec<u8> {
        let mut blk = vec![0u8; ARP_CACHE_BLOCK_LEN];
        blk[0..2].copy_from_slice(&(ARP_CACHE_BLOCK_LEN as u16).to_be_bytes());
        blk[2..4].copy_from_slice(&code.to_be_bytes());
        blk[7] = op;
        blk[8..12].copy_from_slice(&ip);
        blk
    }

    /// The line up with SAPs 00 and AA open, the IP assist on for 10.99.0.2/24, and a wire.
    fn ip_line_up() -> (Bench, std::rc::Rc<std::cell::RefCell<LanIoa>>, u32, solstice_devices::FakePort) {
        let (mut b, port, llc, _) = line_up();
        let wire = solstice_devices::FakePort::new();
        port.borrow_mut().wire = Some(Box::new(wire.clone()));
        open_type_user(&mut b, llc);
        start_ip_assist(&mut b, llc);
        (b, port, llc, wire)
    }

    /// The ARP packet in a frame the port sent, and whether it was SNAP-framed.
    fn sent_arp(frame: &[u8]) -> (&[u8], bool) {
        if frame[12..14] == [0x08, 0x06] {
            (&frame[14..42], false)
        } else {
            assert_eq!(&frame[14..22], &[0xaa, 0xaa, 0x03, 0, 0, 0, 0x08, 0x06], "SNAP ARP");
            (&frame[22..50], true)
        }
    }

    #[test]
    fn strtcps_arp_cache_add_announces_the_address_answers_itself_and_completes_at_once() {
        let (mut b, port, llc, wire) = ip_line_up();
        // STRTCP's op 0: 00100710 01000000 0a630002 0a630002 (after its delete).
        let blk = [0x00, 0x10, 0x07, 0x10, 0x01, 0, 0, 0, 10, 99, 0, 2, 10, 99, 0, 2];
        let a = b.ring(llc, &blk, &[], &[]);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), response_blob(ARP_CACHE, [0x0a63, 0x0002, 0]));
        assert_eq!(b.bus.units[0].parked(), 0, "nothing parked");
        // The gratuitous request broadcast, Ethernet II then SNAP, then the answer to each, in
        // its framing, to the adapter's own MAC.
        let me = DEFAULT_MAC.value();
        let ours = [10, 99, 0, 2];
        {
            let sent = wire.sent.borrow();
            assert_eq!(sent.len(), 4, "{sent:02x?}");
            for (k, (dst, op, snap)) in [([0xff; 6], 1u16, false), ([0xff; 6], 1, true), (me, 2, false), (me, 2, true)].into_iter().enumerate() {
                assert_eq!(&sent[k][0..6], &dst, "frame {k}'s destination");
                assert_eq!(&sent[k][6..12], &me);
                let (arp, is_snap) = sent_arp(&sent[k]);
                assert_eq!(is_snap, snap, "frame {k}'s framing");
                assert_eq!(arp[0..2], if snap { [0, 6] } else { [0, 1] }, "hardware type");
                assert_eq!(u16::from_be_bytes([arp[6], arp[7]]), op);
                assert_eq!((&arp[8..14], &arp[14..18]), (&me[..], &ours[..]), "sender");
                let tha = if op == 1 { [0; 6] } else { me };
                assert_eq!((&arp[18..24], &arp[24..28]), (&tha[..], &ours[..]), "target");
            }
        }
        // It was answered: no second request, however long the clock runs; nothing learned.
        let later = b.step + 10 * REFERENCE_RATE.value();
        b.settle(later);
        assert_eq!(wire.sent.borrow().len(), 4);
        let p = port.borrow();
        assert!(p.ip.arp.is_empty() && p.ip.arp_asked.is_empty());
        assert_eq!(p.arp_not_learned, 0);
    }

    #[test]
    fn a_duplicate_answering_for_the_systems_address_changes_nothing() {
        // A host answering for the new address: the same four frames, the interface started,
        // no message.  The system does not act on the 0x0710's status.
        let (mut b, port, llc, wire) = ip_line_up();
        let blk = [0x00, 0x10, 0x07, 0x10, 0x01, 0, 0, 0, 10, 99, 0, 2, 10, 99, 0, 2];
        assert_eq!(b.ring(llc, &blk, &[], &[]).completed(), STATUS_PORT_CLEAN.value());
        let dup = [2, 0, 0, 0, 0, 0x99];
        wire.deliver(arp_frame(2, dup, [10, 99, 0, 2], [10, 99, 0, 2], DEFAULT_MAC.value()));
        let later = b.step + REFERENCE_RATE.value();
        b.settle(later);
        assert_eq!(wire.sent.borrow().len(), 4);
        assert!(port.borrow().ip.arp.is_empty(), "a station claiming the system's address is not learned");
    }

    #[test]
    fn an_arp_cache_add_for_another_address_waits_on_its_answer() {
        let (mut b, port, llc, wire) = ip_line_up();
        let mut blk = arp_block(ARP_CACHE, 0, [10, 99, 0, 1]);
        blk[12..16].copy_from_slice(&[10, 99, 0, 2]);
        let a = b.ring(llc, &blk, &[], &[]);
        assert_eq!(a.status, None, "no op-end yet");
        assert_eq!(b.bus.units[0].parked(), 1);
        {
            let sent = wire.sent.borrow();
            assert_eq!(sent.len(), 2, "who-has 10.99.0.1, Ethernet II and SNAP");
            let (arp, _) = sent_arp(&sent[0]);
            assert_eq!((&arp[14..18], &arp[24..28]), (&[10, 99, 0, 2][..], &[10, 99, 0, 1][..]));
        }
        // 10.99.0.1 answers: the command completes 0 with its blob, and the entry is learned.
        let host = [2, 0, 0x0a, 0x63, 0, 1];
        wire.deliver(arp_frame(2, host, [10, 99, 0, 1], [10, 99, 0, 2], DEFAULT_MAC.value()));
        let at = b.step + STRTCP_ARP_INTERVAL / 2;
        let a = b.settle(at);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), response_blob(ARP_CACHE, [0x0a63, 0x0001, 0]));
        assert_eq!(b.bus.units[0].parked(), 0);
        assert_eq!(port.borrow().ip.arp.get(&[10, 99, 0, 1]).map(|e| e.mac), Some(host));
        // Now held: another op 0 for it completes at once, and asks nothing.
        let n = wire.sent.borrow().len();
        assert_eq!(b.ring(llc, &blk, &[], &[]).completed(), STATUS_PORT_CLEAN.value());
        assert_eq!(wire.sent.borrow().len(), n);
    }

    #[test]
    fn an_arp_cache_add_nobody_answers_is_asked_seven_times_and_completes_unresolved() {
        let (mut b, port, llc, wire) = ip_line_up();
        let mut blk = arp_block(ARP_CACHE, 0, [10, 99, 0, 7]);
        blk[12..16].copy_from_slice(&[10, 99, 0, 2]);
        assert_eq!(b.ring(llc, &blk, &[], &[]).status, None);
        // A delete of the address meanwhile completes at once and leaves the question.
        let mut delete = blk.clone();
        delete[7] = 2;
        assert_eq!(b.ring(llc, &delete, &[], &[]).completed(), STATUS_PORT_CLEAN.value());
        assert_eq!(b.bus.units[0].parked(), 1);
        let start = b.step;
        let mut last = None;
        // STRTCP's timers: 6 retries, 0.2 s apart.
        let tries = port.borrow().ip.arp_timers.tries() as u64;
        assert_eq!(tries, 7);
        for k in 1..=tries {
            let a = b.settle(start + k * STRTCP_ARP_INTERVAL + 1);
            last = a.status;
            if k < tries {
                assert_eq!(last, Some(0), "only the delete's op-end so far");
            }
        }
        assert_eq!(wire.sent.borrow().len(), 2 * tries as usize, "7 requests, each way");
        assert_eq!(last, Some(ARP_CACHE_UNRESOLVED.value()));
        assert_eq!(b.bus.units[0].parked(), 0);
        assert!(port.borrow().ip.arp_asked.is_empty());
    }

    #[test]
    fn an_arp_cache_re_verify_asks_a_held_address_again_and_keeps_it_while_it_answers() {
        // The OS sends op 1 for its gateway when the gateway's traffic stops coming back.
        let (mut b, port, llc, wire) = ip_line_up();
        let host = [2, 0, 0x0a, 0x63, 0, 1];
        {
            let step = b.step;
            port.borrow_mut().arp_learn([10, 99, 0, 1], host, IpFraming::EthernetII, step);
        }
        let blk = block_of_arp(1, [10, 99, 0, 1], [10, 99, 0, 2]);
        let a = b.ring(llc, &blk, &[], &[]);
        assert_eq!(a.status, None, "held, but asked again: no op-end yet");
        assert_eq!(b.bus.units[0].parked(), 1);
        assert_eq!(wire.sent.borrow().len(), 2, "who-has 10.99.0.1, Ethernet II and SNAP");
        assert!(port.borrow().ip.arp.contains_key(&[10, 99, 0, 1]), "the entry stays in use meanwhile");
        // It answers: the command completes 0 with its blob, the entry kept.
        wire.deliver(arp_frame(2, host, [10, 99, 0, 1], [10, 99, 0, 2], DEFAULT_MAC.value()));
        let at = b.step + STRTCP_ARP_INTERVAL / 2;
        let a = b.settle(at);
        assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
        assert_blob(a.record.as_ref().unwrap(), response_blob(ARP_CACHE, [0x0a63, 0x0001, 0]));
        assert_eq!(port.borrow().ip.arp.get(&[10, 99, 0, 1]).map(|e| e.mac), Some(host));
    }

    #[test]
    fn an_arp_cache_re_verify_nobody_answers_completes_unresolved_and_deletes_the_entry() {
        let (mut b, port, llc, wire) = ip_line_up();
        {
            let step = b.step;
            port.borrow_mut().arp_learn([10, 99, 0, 1], [2, 0, 0x0a, 0x63, 0, 1], IpFraming::EthernetII, step);
        }
        assert_eq!(b.ring(llc, &block_of_arp(1, [10, 99, 0, 1], [10, 99, 0, 2]), &[], &[]).status, None);
        let start = b.step;
        let tries = port.borrow().ip.arp_timers.tries() as u64;
        let mut last = None;
        for k in 1..=tries {
            last = b.settle(start + k * STRTCP_ARP_INTERVAL + 1).status;
        }
        assert_eq!(wire.sent.borrow().len(), 2 * tries as usize, "{tries} requests, each way");
        assert_eq!(last, Some(ARP_CACHE_UNRESOLVED.value()));
        assert_eq!(b.bus.units[0].parked(), 0);
        assert!(port.borrow().ip.arp.is_empty(), "the unanswered entry is gone");
        // Refused as op 0 is: the IP assist off.
        let (mut b, port, llc, _) = line_up();
        let a = b.ring(llc, &block_of_arp(1, [10, 99, 0, 1], [10, 99, 0, 2]), &[], &[]);
        assert_eq!(a.completed(), ARP_CACHE_ASSIST_OFF.value());
        assert!(port.borrow().ip.arp_asked.is_empty(), "nothing asked");
    }

    #[test]
    fn an_arp_cache_re_verify_waits_for_a_packet_that_reloads_its_entry() {
        let (mut b, port, llc, wire) = ip_line_up();
        let host = [2, 0, 0x0a, 0x63, 0, 1];
        let t0 = b.step;
        port.borrow_mut().arp_learn([10, 99, 0, 1], host, IpFraming::EthernetII, t0);
        assert_eq!(b.ring(llc, &block_of_arp(1, [10, 99, 0, 1], [10, 99, 0, 2]), &[], &[]).status, None);
        // The gateway asks for another station: heard, not learned, so the command still waits.
        let start = b.step;
        wire.deliver(arp_frame(1, host, [10, 99, 0, 1], [10, 99, 0, 50], [0xff; 6]));
        assert_eq!(b.settle(start + STRTCP_ARP_INTERVAL / 4).status, None);
        assert_eq!(b.bus.units[0].parked(), 1);
        assert_eq!(port.borrow().ip.arp[&[10, 99, 0, 1]].learned, t0, "not reloaded");
        // Its answer to the system reloads the entry and completes the command.
        wire.deliver(arp_frame(2, host, [10, 99, 0, 1], [10, 99, 0, 2], DEFAULT_MAC.value()));
        assert_eq!(b.settle(start + STRTCP_ARP_INTERVAL / 2).completed(), STATUS_PORT_CLEAN.value());
        assert!(port.borrow().ip.arp[&[10, 99, 0, 1]].learned > t0, "reloaded");
    }

    #[test]
    fn arp_cache_re_verifies_of_one_address_share_its_requests() {
        // The OS sends one for each connection that stalls on the gateway.
        let (mut b, port, llc, wire) = ip_line_up();
        {
            let step = b.step;
            port.borrow_mut().arp_learn([10, 99, 0, 1], [2, 0, 0x0a, 0x63, 0, 1], IpFraming::EthernetII, step);
        }
        let blk = block_of_arp(1, [10, 99, 0, 1], [10, 99, 0, 2]);
        assert_eq!(b.ring(llc, &blk, &[], &[]).status, None);
        assert_eq!(b.ring(llc, &blk, &[], &[]).status, None);
        assert_eq!(b.bus.units[0].parked(), 2);
        assert_eq!(wire.sent.borrow().len(), 2, "the second joins the first's request");
        let start = b.step;
        let tries = port.borrow().ip.arp_timers.tries() as u64;
        for k in 1..=tries {
            b.settle(start + k * STRTCP_ARP_INTERVAL + 1);
        }
        assert_eq!(wire.sent.borrow().len(), 2 * tries as usize, "{tries} requests, each way, for both");
        assert_eq!(b.bus.units[0].parked(), 0, "both given up");
        assert!(port.borrow().ip.arp.is_empty());
    }

    #[test]
    fn an_arp_cache_re_verify_joins_its_entrys_refresh() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let idle = ARP_IDLE_DEFAULT.value() as u64 * ARP_TIMER_TICK.value();
        lan.arp_learn([10, 99, 0, 1], [2, 0, 0, 0, 0, 1], IpFraming::EthernetII, 0);
        lan.tick(idle);
        assert_eq!(arp_requests(&wire), 2, "the entry's refresh asks");
        let refresh = lan.ip.arp[&[10, 99, 0, 1]].refresh;
        assert!(matches!(lan.arp_cache_ask(0, 1, [10, 99, 0, 1], [10, 99, 0, 2], idle + 1), Outcome::Pending { .. }));
        assert_eq!(arp_requests(&wire), 2, "joined, nothing sent");
        assert_eq!(Some((lan.ip.arp_asked[0].tries, lan.ip.arp_asked[0].next_try)), refresh);
        let tries = lan.ip.arp_timers.tries() as u64;
        let interval = lan.arp_interval();
        for k in 1..=tries {
            lan.tick(idle + k * interval);
        }
        assert_eq!(arp_requests(&wire), 2 * tries as usize, "the refresh's requests only");
        assert!(lan.ip.arp.is_empty() && lan.ip.arp_asked.is_empty());
        assert_eq!(lan.ip.arp_done.len(), 1);
        assert_eq!(lan.ip.arp_done[0].status, ARP_CACHE_UNRESOLVED.value());
    }

    #[test]
    fn an_arp_cache_re_verify_of_an_entry_idle_past_its_timeout_deletes_it_first() {
        // Parameter 0x0103 deletes an idle entry; the port has not polled it yet.
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        lan.ip.arp_timers.delete = true;
        let idle = ARP_IDLE_DEFAULT.value() as u64 * ARP_TIMER_TICK.value();
        lan.arp_learn([10, 99, 0, 1], [2, 0, 0, 0, 0, 1], IpFraming::EthernetII, 0);
        let block = block_of_arp(1, [10, 99, 0, 1], [10, 99, 0, 2]);
        let cmd = Command {
            code: ARP_CACHE,
            block: &block,
            data_out: &[],
            conn: 0,
            selector: solstice_bus::ipcf::ServiceSelector::IOP_CONTROL,
            activation: 0,
            request_id: 0,
            step: idle,
        };
        assert!(matches!(lan.arp_cache(&cmd), Outcome::Pending { .. }));
        assert!(lan.ip.arp.is_empty(), "deleted, not held while it is asked");
        assert!(lan.notes.lines().any(|l| l.contains("idle past its timeout, deleted")));
        assert_eq!(arp_requests(&wire), 2, "asked for, as an address not held");
    }

    #[test]
    fn an_arp_cache_add_given_up_leaves_an_entry_alone() {
        // Only an op 1 deletes the entry it asked about; an op 0 that runs out does not.
        let (mut lan, _) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        lan.arp_learn([10, 99, 0, 1], [2, 0, 0, 0, 0, 1], IpFraming::EthernetII, 0);
        let tries = lan.ip.arp_timers.tries();
        for (ticket, op) in [(1, 0u8), (2, 1)] {
            lan.ip.arp_asked.push(ArpAsked { ticket, conn: 0, op, ip: [10, 99, 0, 1], from: [10, 99, 0, 2], tries, next_try: 1 });
            lan.arp_cache_retry(1);
            assert_eq!(lan.ip.arp.contains_key(&[10, 99, 0, 1]), op == 0, "op {op}");
        }
        assert_eq!(lan.ip.arp_done.len(), 2);
        assert!(lan.ip.arp_done.iter().all(|c| c.status == ARP_CACHE_UNRESOLVED.value()));
    }

    #[test]
    fn an_arp_cache_add_parked_when_the_ip_assist_ends_completes_unresolved() {
        let (mut b, port, llc, _) = ip_line_up();
        let mut blk = arp_block(ARP_CACHE, 0, [10, 99, 0, 7]);
        blk[12..16].copy_from_slice(&[10, 99, 0, 2]);
        assert_eq!(b.ring(llc, &blk, &[], &[]).status, None);
        port.borrow_mut().end_ip_assist("test:", "the test ended it");
        let at = b.step + 1;
        assert_eq!(b.settle(at).completed(), ARP_CACHE_UNRESOLVED.value());
        assert_eq!(b.bus.units[0].parked(), 0);
    }

    #[test]
    fn an_arp_cache_add_the_llc_layer_refuses_completes_with_its_status_and_sends_nothing() {
        let (mut b, _, llc, _) = line_up();
        // The IP assist off (0x33007006).
        let a = b.ring(llc, &arp_block(ARP_CACHE, 0, [10, 99, 0, 1]), &[], &[]);
        assert_eq!(a.completed(), ARP_CACHE_ASSIST_OFF.value());
        assert_blob(a.record.as_ref().unwrap(), response_blob(ARP_CACHE, [0x0a63, 0x0001, 0]));
        // Power-down: the interface deleted, then op 2 and op 0 for its address, from that
        // address -- no longer the system's (0x33007010).
        let (mut b, port, llc, wire) = ip_line_up();
        assert_eq!(set(&mut b, llc, &[ifc([10, 98, 0, 2], [255, 255, 0, 0])]).completed(), 0);
        assert_eq!(set(&mut b, llc, &[ifc([10, 99, 0, 2], [0; 4])]).completed(), 0);
        let blk = block_of_arp(0, [10, 99, 0, 2], [10, 99, 0, 2]);
        let mut delete = blk.clone();
        delete[7] = 2;
        assert_eq!(b.ring(llc, &delete, &[], &[]).completed(), STATUS_PORT_CLEAN.value());
        let a = b.ring(llc, &blk, &[], &[]);
        assert_eq!(a.completed(), ARP_CACHE_NOT_OURS.value());
        assert_blob(a.record.as_ref().unwrap(), response_blob(ARP_CACHE, [0x0a63, 0x0002, 0]));
        assert!(wire.sent.borrow().is_empty(), "nothing asked");
        assert!(port.borrow().ip.arp_asked.is_empty());
    }

    /// A `0x0710` block as the system builds it: `+4` 0x0100, `op` for `ip` from `from`.
    fn block_of_arp(op: u8, ip: [u8; 4], from: [u8; 4]) -> Vec<u8> {
        let mut blk = arp_block(ARP_CACHE, op, ip);
        blk[4] = 1;
        blk[12..16].copy_from_slice(&from);
        blk
    }

    #[test]
    fn an_arp_cache_op_that_is_not_supported_halts() {
        let (mut b, _, llc, _) = line_up();
        // Ops the IOP does not take.
        for op in [3u8, 0x80] {
            let why = b.ring(llc, &arp_block(ARP_CACHE, op, [10, 99, 0, 1]), &[], &[]).halted().to_string();
            assert!(why.contains("is not supported"), "{why}");
        }
        let why = b.ring(llc, &block12(ARP_CACHE, 0, 0)[..8], &[], &[]).halted().to_string();
        assert!(why.contains("ARP-cache block not as decoded"), "{why}");
    }

    /// A `0x0712` block of `len` bytes (4 or 8).
    fn dump_block(len: usize) -> Vec<u8> {
        let mut blk = vec![0u8; len];
        blk[0..2].copy_from_slice(&(len as u16).to_be_bytes());
        blk[2..4].copy_from_slice(&ARP_CACHE_DUMP.to_be_bytes());
        blk
    }

    #[test]
    fn the_arp_cache_dump_lists_the_resolved_entries_in_address_order() {
        // The IP assist off: refused 0x33007006, the blob {0xc712, 0, 0, 0}, no DATA-IN.
        let (mut b, _, llc, _) = line_up();
        let a = b.ring(llc, &dump_block(8), &[], &[(crate::testing::IN[0].0, 0x100)]);
        assert_eq!(refused_with(a), (IP_ASSIST_OFF.value(), response_blob(ARP_CACHE_DUMP, [0, 0, 0])));
        let (mut b, port, llc, _) = ip_line_up();
        {
            let mut p = port.borrow_mut();
            let step = b.step;
            p.arp_learn([10, 99, 0, 9], [2, 0, 0, 0, 0, 9], IpFraming::Snap, step);
            p.arp_learn([10, 99, 0, 1], [2, 0, 0, 0, 0, 1], IpFraming::EthernetII, step);
        }
        for len in [4, 8] {
            let a = b.ring(llc, &dump_block(len), &[], &[(crate::testing::IN[0].0, 0x100)]);
            assert_eq!(a.completed(), STATUS_PORT_CLEAN.value());
            assert_blob(a.record.as_ref().unwrap(), response_blob(ARP_CACHE_DUMP, [0, 0, 2]));
            let got = filled(&b, ARP_CACHE_DUMP);
            assert_eq!(
                &got[..2 * ARP_DUMP_ENTRY_LEN],
                &[
                    6, 0, 0, 1, 10, 99, 0, 1, 2, 0, 0, 0, 0, 1, 0, 0, //
                    6, 0, 0, 6, 10, 99, 0, 9, 2, 0, 0, 0, 0, 9, 0, 0,
                ]
            );
        }
        // A block of another length is not decoded.
        assert!(b.ring(llc, &dump_block(12), &[], &[(crate::testing::IN[0].0, 0x100)]).halted().contains("ARP-cache dump block"));
    }

    /// Time-base ticks (at the reference rate) between ARP requests at STRTCP's timers, and by
    /// default.
    const STRTCP_ARP_INTERVAL: u64 = 2 * ARP_TIMER_TICK.value();

    /// ARP requests sent, in either framing.
    fn arp_requests(wire: &solstice_devices::FakePort) -> usize {
        wire.sent
            .borrow()
            .iter()
            .filter(|f| matches!(IpFraming::parse(f), Some((_, 0x0806, a)) if a[6..8] == [0, 1]))
            .count()
    }

    #[test]
    fn one_arp_request_per_unresolved_hop_not_per_datagram() {
        let (mut lan, wire) = port_with_wire();
        lan.saps.retain(|s| s.sap == SAP_TYPE_USER);
        assist_on(&mut lan, [10, 99, 0, 2]);
        for _ in 0..5 {
            ip_send(&mut lan, [10, 99, 0, 1], 10);
        }
        ip_send(&mut lan, [10, 99, 0, 7], 10);
        assert_eq!(arp_requests(&wire), 2, "one question per hop");
        assert_eq!(lan.ip.arp_pending.iter().map(|p| p.held.len()).collect::<Vec<_>>(), [5, 1]);
        // The answer sends all five.
        wire.deliver(arp_frame(2, [2, 0, 0, 0, 0, 1], [10, 99, 0, 1], [10, 99, 0, 2], DEFAULT_MAC.value()));
        lan.tick(10 + WIRE_POLL_ACTIVE.value());
        let to_host = wire.sent.borrow().iter().filter(|f| f[0..6] == [2, 0, 0, 0, 0, 1] && f[12..14] == [8, 0]).count();
        assert_eq!(to_host, 5);
        assert_eq!(lan.ip.arp_pending.len(), 1, "the other hop still waits");
    }

    #[test]
    fn an_unanswered_hop_is_asked_again_then_its_datagrams_are_dropped_and_counted() {
        let (mut lan, wire) = port_with_wire();
        lan.saps.retain(|s| s.sap == SAP_TYPE_USER);
        assist_on(&mut lan, [10, 99, 0, 2]);
        let t0 = 1_000;
        ip_send(&mut lan, [10, 99, 0, 1], t0);
        ip_send(&mut lan, [10, 99, 0, 1], t0 + 5);
        // The LLC layer's defaults: 1 s apart, 10 retries.
        let i = DEFAULT_ARP_INTERVAL;
        assert_eq!(lan.ip.arp_pending[0].next_try, t0 + i);
        // The retry is a poll of the port's own (not work the bus owes), with or without a line
        // to look at.
        lan.saps.clear();
        assert_eq!((lan.next_poll(), lan.next_deadline()), (Some(t0 + i), None));
        lan.tick(t0 + 10);
        lan.tick(t0 + i - 1);
        assert_eq!(arp_requests(&wire), 1, "not before its interval");
        lan.tick(t0 + i);
        assert_eq!(arp_requests(&wire), 2);
        for k in 2..DEFAULT_ARP_TRIES {
            lan.tick(t0 + k * i);
        }
        assert_eq!(arp_requests(&wire), DEFAULT_ARP_TRIES as usize);
        assert_eq!(lan.arp_unresolved, 0, "the last request has its interval too");
        lan.tick(t0 + DEFAULT_ARP_TRIES * i);
        assert_eq!(arp_requests(&wire), DEFAULT_ARP_TRIES as usize, "no more than the retries allow");
        assert_eq!((lan.arp_unresolved, lan.frames_dropped), (2, 2));
        assert!(lan.ip.arp_pending.is_empty());
        assert!(lan.busy_reasons().iter().all(|r| !r.contains("ARP")));
    }

    #[test]
    fn an_answer_to_nobody_or_a_gratuitous_arp_is_not_learned() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let evil = [2, 0, 0, 0, 0, 0x66];
        // Gratuitous (target = sender), a reply to another station, a question for another.
        wire.deliver(arp_frame(1, evil, [10, 99, 0, 1], [10, 99, 0, 1], [0xff; 6]));
        wire.deliver(arp_frame(2, evil, [10, 99, 0, 1], [10, 99, 0, 9], [0xff; 6]));
        wire.deliver(arp_frame(1, evil, [10, 99, 0, 1], [10, 99, 0, 9], [0xff; 6]));
        // A station claiming the system's own address, asking for the system.
        wire.deliver(arp_frame(1, evil, [10, 99, 0, 2], [10, 99, 0, 2], [0xff; 6]));
        lan.tick(1);
        assert!(lan.ip.arp.is_empty(), "{:?}", lan.ip.arp);
        assert_eq!(lan.arp_not_learned, 4);
        // A held datagram is not released by a poisoned answer either.
        ip_send(&mut lan, [10, 99, 0, 1], 2);
        wire.deliver(arp_frame(2, evil, [10, 99, 0, 1], [10, 99, 0, 9], DEFAULT_MAC.value()));
        lan.tick(2 + WIRE_POLL.value());
        assert_eq!(lan.ip.arp_pending.len(), 1);
        // The real answer, to the system, is learned.
        let host = [2, 0, 0x0a, 0x63, 0, 1];
        wire.deliver(arp_frame(2, host, [10, 99, 0, 1], [10, 99, 0, 2], DEFAULT_MAC.value()));
        lan.tick(2 + 2 * WIRE_POLL.value());
        assert_eq!(lan.ip.arp.get(&[10, 99, 0, 1]).map(|e| e.mac), Some(host));
        assert!(lan.ip.arp_pending.is_empty());
    }

    #[test]
    fn the_arp_cache_is_bounded_and_forgets_the_oldest() {
        let (mut lan, _) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let n = ARP_CACHE_MAX.value();
        for k in 0..n {
            lan.arp_learn([10, 1, (k >> 8) as u8, k as u8], [2, 0, 0, 0, 0, 1], IpFraming::EthernetII, 100 + k as u64);
        }
        assert_eq!(lan.ip.arp.len(), n);
        lan.arp_learn([10, 2, 0, 1], [2, 0, 0, 0, 0, 2], IpFraming::EthernetII, 100 + n as u64);
        assert_eq!(lan.ip.arp.len(), n);
        assert!(!lan.ip.arp.contains_key(&[10, 1, 0, 0]), "the one learned longest ago is forgotten");
        assert!(lan.ip.arp.contains_key(&[10, 1, 0, 1]) && lan.ip.arp.contains_key(&[10, 2, 0, 1]));
        // Relearning an entry that is there forgets nothing.
        lan.arp_learn([10, 1, 0, 1], [2, 0, 0, 0, 0, 3], IpFraming::EthernetII, 200 + n as u64);
        assert_eq!(lan.ip.arp.len(), n);
    }

    #[test]
    fn an_arp_entry_idle_past_its_timeout_is_deleted_when_0103_says_so_and_a_lookup_reloads_it() {
        let (b, port, _, wire) = ip_line_up();
        // STRTCP's timers: 0x3c * 150 ticks of 100 ms -- 15 minutes idle -- and deleted then.
        let idle = 0x3c * ARP_IDLE_UNIT.value() as u64 * ARP_TIMER_TICK.value();
        assert_eq!(idle, 15 * 60 * REFERENCE_RATE.value());
        let mut lan = port.borrow_mut();
        assert_eq!(lan.ip.arp_timers, ArpTimers { idle: 9000, delete: true, interval: 2, retries: 6 });
        let t0 = b.step;
        lan.arp_learn([10, 99, 0, 1], [2, 0, 0, 0, 0, 1], IpFraming::EthernetII, t0);
        // Used just before it runs out: the lookup reloads its idle timer.
        let t1 = t0 + idle - 1;
        ip_send(&mut lan, [10, 99, 0, 1], t1);
        lan.tick(t0 + idle);
        assert!(lan.ip.arp.contains_key(&[10, 99, 0, 1]), "reloaded by the lookup");
        assert_eq!(arp_requests(&wire), 0);
        // Idle a whole timeout after that: deleted, nothing asked, and the next datagram asks.
        assert_eq!(lan.ip.arp.values().map(|e| lan.arp_expiry(e)).min(), Some(t1 + idle), "a poll of the port's own");
        lan.tick(t1 + idle);
        assert!(lan.ip.arp.is_empty(), "deleted");
        assert_eq!(arp_requests(&wire), 0, "deleted, not asked for");
        ip_send(&mut lan, [10, 99, 0, 1], t1 + idle + 1);
        assert_eq!(arp_requests(&wire), 2, "asked for again: Ethernet II and SNAP, both SAPs open");
        assert_eq!(lan.ip.arp_pending.len(), 1);
    }

    #[test]
    fn an_arp_entry_idle_past_its_timeout_is_asked_for_again_by_default_and_kept_while_it_answers() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        // The LLC layer's defaults: 6000 ticks (10 minutes) idle, then asked again 1 s apart.
        let idle = ARP_IDLE_DEFAULT.value() as u64 * ARP_TIMER_TICK.value();
        let host = [2, 0, 0, 0, 0, 1];
        lan.arp_learn([10, 99, 0, 1], host, IpFraming::EthernetII, 0);
        lan.tick(idle - 1);
        assert_eq!(arp_requests(&wire), 0);
        lan.tick(idle);
        assert_eq!(arp_requests(&wire), 2, "asked for again, each way");
        // Still good meanwhile: a datagram goes straight to it.
        ip_send(&mut lan, [10, 99, 0, 1], idle + 1);
        assert_eq!(arp_requests(&wire), 2);
        assert!(lan.ip.arp_pending.is_empty());
        // It answers: the entry is reloaded, nothing more is asked.
        wire.deliver(arp_frame(2, host, [10, 99, 0, 1], [10, 99, 0, 2], DEFAULT_MAC.value()));
        let answered = idle + 1 + WIRE_POLL_ACTIVE.value();
        lan.tick(answered);
        assert_eq!(lan.ip.arp.get(&[10, 99, 0, 1]).map(|e| (e.learned, e.refresh)), Some((answered, None)));
        lan.tick(answered + 20 * DEFAULT_ARP_INTERVAL);
        assert_eq!(arp_requests(&wire), 2);
        // Idle again, and nobody answers: 11 requests, then deleted.
        let t = answered + idle;
        for k in 0..=DEFAULT_ARP_TRIES {
            lan.tick(t + k * DEFAULT_ARP_INTERVAL);
        }
        assert_eq!(arp_requests(&wire), 2 + 2 * DEFAULT_ARP_TRIES as usize);
        assert!(lan.ip.arp.is_empty(), "given up: deleted");
        assert!(lan.notes.lines().any(|l| l.starts_with(FAILED) && l.contains("11 requests unanswered, deleted")));
    }

    #[test]
    fn a_gratuitous_arp_from_a_station_the_cache_holds_updates_its_entry() {
        let (mut lan, wire) = port_with_wire();
        assist_on(&mut lan, [10, 99, 0, 2]);
        let (old, new) = ([2, 0, 0, 0, 0, 1], [2, 0, 0, 0, 0, 0x11]);
        lan.arp_learn([10, 99, 0, 1], old, IpFraming::EthernetII, 0);
        // 10.99.0.1 announces a new adapter, in SNAP; 10.99.0.5, which the cache does not hold,
        // announces itself; 10.99.0.1 answers someone else from yet another MAC.
        let garp = arp_frame(1, new, [10, 99, 0, 1], [10, 99, 0, 1], [0xff; 6]);
        wire.deliver(IpFraming::Snap.frame([0xff; 6], new, 0x0806, &garp[14..]));
        wire.deliver(arp_frame(1, [2, 0, 0, 0, 0, 5], [10, 99, 0, 5], [10, 99, 0, 5], [0xff; 6]));
        wire.deliver(arp_frame(2, [2, 0, 0, 0, 0, 0x66], [10, 99, 0, 1], [10, 99, 0, 9], [0xff; 6]));
        lan.tick(1);
        let e = lan.ip.arp.get(&[10, 99, 0, 1]).copied().unwrap();
        assert_eq!((e.mac, e.framing, e.learned), (new, IpFraming::Snap, 1), "the entry follows its announcement, in its framing");
        assert!(!lan.ip.arp.contains_key(&[10, 99, 0, 5]), "a gratuitous ARP adds no entry");
        assert_eq!(lan.arp_not_learned, 2);
        assert!(lan.notes.lines().any(|l| l.contains("ARP entry 10.99.0.1 updated by its gratuitous ARP")));
        // The datagrams for it go to the new MAC, SNAP-framed.
        ip_send(&mut lan, [10, 99, 0, 1], 2);
        let sent = wire.sent.borrow();
        let last = sent.last().unwrap();
        assert_eq!(&last[0..6], &new);
        assert_eq!(&last[14..17], &[0xaa, 0xaa, 0x03], "SNAP");
    }
}
